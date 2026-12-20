//! 变异输入不 panic 冒烟（04 第八编：fuzz 门禁的本地快速版）。
//!
//! 正式 1 CPU 小时的 libFuzzer 运行由 `fuzz/` 下的 cargo-fuzz 目标承担（CI 夜间任务）；
//! 这里用固定种子的确定性变异，保证本机与 CI 上都能在亚秒级跑完、且失败可复现。

use std::sync::Arc;

use audiodec_core::{
    probe, AacDecoder, BytesSource, DecodeError, Decoder, OggFlacDecoder, WavDecoder,
};

fn next(state: &mut u64) -> u64 {
    // xorshift64*：无依赖、可复现。
    let mut x = *state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

fn base_wav() -> Vec<u8> {
    // 16-bit 立体声 4 帧。
    let pcm: [i16; 8] = [1, -1, 2, -2, 3, -3, 4, -4];
    let data: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut fmt: Vec<u8> = Vec::new();
    fmt.extend_from_slice(&1u16.to_le_bytes());
    fmt.extend_from_slice(&2u16.to_le_bytes());
    fmt.extend_from_slice(&44100u32.to_le_bytes());
    fmt.extend_from_slice(&176_400u32.to_le_bytes());
    fmt.extend_from_slice(&4u16.to_le_bytes());
    fmt.extend_from_slice(&16u16.to_le_bytes());

    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(b"WAVE");
    for (id, payload) in [(b"fmt ", fmt), (b"data", data)] {
        body.extend_from_slice(id);
        body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        body.extend_from_slice(&payload);
        if payload.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut file: Vec<u8> = Vec::new();
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&(body.len() as u32).to_le_bytes());
    file.extend_from_slice(&body);
    file
}

/// RIFX：大端 16-bit 立体声 4 帧（09 C-44）。
fn base_rifx() -> Vec<u8> {
    let pcm: [i16; 8] = [1, -1, 2, -2, 3, -3, 4, -4];
    let data: Vec<u8> = pcm.iter().flat_map(|s| s.to_be_bytes()).collect();
    let be16 = |v: u16| v.to_be_bytes();
    let be32 = |v: u32| v.to_be_bytes();
    let mut fmt: Vec<u8> = Vec::new();
    fmt.extend_from_slice(&be16(1));
    fmt.extend_from_slice(&be16(2));
    fmt.extend_from_slice(&be32(44100));
    fmt.extend_from_slice(&be32(176_400));
    fmt.extend_from_slice(&be16(4));
    fmt.extend_from_slice(&be16(16));

    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(b"WAVE");
    for (id, payload) in [(b"fmt ", fmt), (b"data", data)] {
        body.extend_from_slice(id);
        body.extend_from_slice(&be32(payload.len() as u32));
        body.extend_from_slice(&payload);
        if payload.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut file: Vec<u8> = Vec::new();
    file.extend_from_slice(b"RIFX");
    file.extend_from_slice(&be32(body.len() as u32));
    file.extend_from_slice(&body);
    file
}

/// RF64：`ds64` + `data` 长度字段写 0xFFFFFFFF（09 C-45）。
fn base_rf64() -> Vec<u8> {
    let pcm: [i16; 8] = [1, -1, 2, -2, 3, -3, 4, -4];
    let data: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut ds64: Vec<u8> = Vec::new();
    ds64.extend_from_slice(&0u64.to_le_bytes()); // riffSize
    ds64.extend_from_slice(&(data.len() as u64).to_le_bytes()); // dataSize
    ds64.extend_from_slice(&4u64.to_le_bytes()); // sampleCount
    ds64.extend_from_slice(&0u32.to_le_bytes()); // tableLen

    let mut fmt: Vec<u8> = Vec::new();
    fmt.extend_from_slice(&1u16.to_le_bytes());
    fmt.extend_from_slice(&2u16.to_le_bytes());
    fmt.extend_from_slice(&44100u32.to_le_bytes());
    fmt.extend_from_slice(&176_400u32.to_le_bytes());
    fmt.extend_from_slice(&4u16.to_le_bytes());
    fmt.extend_from_slice(&16u16.to_le_bytes());

    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(b"WAVE");
    for (id, payload, size) in [
        (b"ds64", ds64, None),
        (b"fmt ", fmt, None),
        (b"data", data, Some(u32::MAX)),
    ] {
        body.extend_from_slice(id);
        let n = size.unwrap_or(payload.len() as u32);
        body.extend_from_slice(&n.to_le_bytes());
        body.extend_from_slice(&payload);
        if payload.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut file: Vec<u8> = Vec::new();
    file.extend_from_slice(b"RF64");
    file.extend_from_slice(&u32::MAX.to_le_bytes());
    file.extend_from_slice(&body);
    file
}

/// G.711 A-law：256 个码值顺序摆放（09 C-43）。
fn base_alaw() -> Vec<u8> {
    let data: Vec<u8> = (0..=255u8).collect();
    let mut fmt: Vec<u8> = Vec::new();
    fmt.extend_from_slice(&6u16.to_le_bytes());
    fmt.extend_from_slice(&1u16.to_le_bytes());
    fmt.extend_from_slice(&8000u32.to_le_bytes());
    fmt.extend_from_slice(&8000u32.to_le_bytes());
    fmt.extend_from_slice(&1u16.to_le_bytes());
    fmt.extend_from_slice(&8u16.to_le_bytes());

    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(b"WAVE");
    for (id, payload) in [(b"fmt ", fmt), (b"data", data)] {
        body.extend_from_slice(id);
        body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        body.extend_from_slice(&payload);
        if payload.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut file: Vec<u8> = Vec::new();
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&(body.len() as u32).to_le_bytes());
    file.extend_from_slice(&body);
    file
}

/// 只允许"明确的拒绝"，绝不允许 INTERNAL（04 第六编）。
fn assert_classified(err: DecodeError, ctx: &str) {
    assert_ne!(
        err,
        DecodeError::Internal,
        "{ctx}: 变异输入不允许触发 INTERNAL"
    );
}

/// 对一条基线做确定性变异；`tag` 只用于失败信息（便于复现是哪条基线）。
fn mutate(base: &[u8], rounds: u32, seed: u64, tag: &str) {
    let mut rng: u64 = seed;

    for round in 0..rounds {
        let mut data = base.to_vec();
        let edits = 1 + (next(&mut rng) % 4) as usize;
        for _ in 0..edits {
            let pick = next(&mut rng) % 4;
            match pick {
                0 => {
                    // 单字节翻转
                    let idx = (next(&mut rng) as usize) % data.len();
                    data[idx] ^= (next(&mut rng) as u8) | 1;
                }
                1 => {
                    // 截断
                    let keep = (next(&mut rng) as usize) % data.len();
                    data.truncate(keep);
                    if data.is_empty() {
                        data.push(0);
                    }
                }
                2 => {
                    // 追加垃圾
                    let extra = 1 + (next(&mut rng) % 32) as usize;
                    for _ in 0..extra {
                        data.push(next(&mut rng) as u8);
                    }
                }
                _ => {
                    // 覆写某个 4 字节字段（模拟 size/id 字段被改）
                    if data.len() >= 8 {
                        let idx = (next(&mut rng) as usize) % (data.len() - 4);
                        let v = (next(&mut rng) as u32).to_le_bytes();
                        data[idx..idx + 4].copy_from_slice(&v);
                    }
                }
            }
        }

        let mut probe_src = BytesSource::new(Arc::from(data.clone()));
        if let Err(err) = probe(&mut probe_src) {
            assert_classified(err, &format!("{tag} round {round} probe"));
            continue;
        }

        let mut dec = WavDecoder::new();
        match dec.open(Box::new(BytesSource::new(Arc::from(data.clone())))) {
            Ok(()) => {
                let mut buf16 = [0i16; 16];
                let mut buf32 = [0i32; 16];
                let mut buff = [0f32; 16];
                for _ in 0..64 {
                    match dec.read_i16(&mut buf16) {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(err) => {
                            assert_classified(err, &format!("{tag} round {round} read_i16"));
                            break;
                        }
                    }
                }
                let _ = dec.read_i32(&mut buf32);
                let _ = dec.read_f32(&mut buff);
                let _ = dec.seek(0);
                let _ = dec.seek(u64::MAX / 2);
                let _ = dec.close();
                assert_eq!(dec.close(), Ok(()), "close 必须幂等");
            }
            Err(err) => assert_classified(err, &format!("{tag} round {round} open")),
        }
    }
}

#[test]
fn mutated_wav_never_panics() {
    mutate(&base_wav(), 20_000, 0x1234_5678_9ABC_DEF0, "wav");
}

/// 新增容器（RIFX / RF64 / G.711）各自的变异回归，种子独立、失败可复现。
#[test]
fn mutated_new_containers_never_panics() {
    mutate(&base_rifx(), 8_000, 0x0F1E_2D3C_4B5A_6978, "rifx");
    mutate(&base_rf64(), 8_000, 0x1122_3344_5566_7788, "rf64");
    mutate(&base_alaw(), 8_000, 0x99AA_BBCC_DDEE_FF00, "alaw");
}

#[test]
fn random_garbage_never_panics() {
    let mut rng: u64 = 0x0BAD_C0DE_DEAD_BEEF;
    for round in 0..5_000u32 {
        let len = 1 + (next(&mut rng) % 256) as usize;
        let mut data = Vec::with_capacity(len);
        for _ in 0..len {
            data.push(next(&mut rng) as u8);
        }
        let mut src = BytesSource::new(Arc::from(data.clone()));
        if let Err(err) = probe(&mut src) {
            assert_classified(err, &format!("garbage {round} probe"));
        }
        let mut dec = WavDecoder::new();
        if let Err(err) = dec.open(Box::new(BytesSource::new(Arc::from(data)))) {
            assert_classified(err, &format!("garbage {round} open"));
        }
    }
}

/// 最小位写入器（MSB 先出），只服务于 LATM 基线的构造。
struct Bits {
    out: Vec<u8>,
    bit: usize,
}

impl Bits {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            bit: 0,
        }
    }

    fn put(&mut self, value: u32, len: u8) {
        for shift in (0..len).rev() {
            let bit = ((value >> shift) & 1) as u8;
            let offset = self.bit & 7;
            if offset == 0 {
                self.out.push(0);
            }
            if let Some(last) = self.out.last_mut() {
                *last |= bit << (7 - offset);
            }
            self.bit += 1;
        }
    }

    fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.put(u32::from(x), 8);
        }
    }
}

/// 一个 LOAS 帧：`with_config` 决定是否重发 `StreamMuxConfig`（单节目单层 CBR，LC 44.1k 立体声）。
fn loas_frame(with_config: bool, payload: &[u8]) -> Vec<u8> {
    let mut w = Bits::new();
    if with_config {
        w.put(0, 1); // useSameStreamMux
        w.put(0, 1); // audioMuxVersion
        w.put(1, 1); // allStreamsSameTimeFraming
        w.put(0, 6); // numSubFrames
        w.put(0, 4); // numProgram
        w.put(0, 3); // numLayer
        w.put(2, 5); // AOT = LC
        w.put(4, 4); // sampling_index = 44.1 kHz
        w.put(2, 4); // channel_config = 2
        w.put(0, 1); // frameLengthFlag
        w.put(0, 1); // dependsOnCoreCoder
        w.put(0, 1); // extensionFlag
        w.put(0, 3); // frameLengthType = 0
        w.put(0xFF, 8); // latmBufferFullness
        w.put(0, 1); // otherDataPresent
        w.put(0, 1); // crcCheckPresent
    } else {
        w.put(1, 1);
    }
    let mut left = payload.len();
    while left >= 255 {
        w.put(255, 8);
        left -= 255;
    }
    w.put(left as u32, 8);
    w.bytes(payload);
    let body = w.out;
    let mut frame = vec![
        0x56,
        0xE0 | ((body.len() >> 8) as u8 & 0x1F),
        (body.len() & 0xFF) as u8,
    ];
    frame.extend_from_slice(&body);
    frame
}

/// LATM 基线：首帧带配置，后两帧复用配置（09 C-48）。
fn base_latm() -> Vec<u8> {
    let payload = [0x11u8; 96];
    let mut out = loas_frame(true, &payload);
    out.extend_from_slice(&loas_frame(false, &payload));
    out.extend_from_slice(&loas_frame(false, &payload));
    out
}

/// 与 [`mutate`] 同一套变异，但驱动"任意容器解码器"（AAC 的 ADTS/LATM、Ogg-FLAC）。
fn mutate_container<D: Decoder>(
    base: &[u8],
    rounds: u32,
    seed: u64,
    tag: &str,
    mut make: impl FnMut() -> D,
) {
    let mut rng: u64 = seed;
    for round in 0..rounds {
        let mut data = base.to_vec();
        let edits = 1 + (next(&mut rng) % 4) as usize;
        for _ in 0..edits {
            match next(&mut rng) % 4 {
                0 => {
                    let idx = (next(&mut rng) as usize) % data.len();
                    data[idx] ^= (next(&mut rng) as u8) | 1;
                }
                1 => {
                    let keep = (next(&mut rng) as usize) % data.len();
                    data.truncate(keep);
                    if data.is_empty() {
                        data.push(0);
                    }
                }
                2 => {
                    let extra = 1 + (next(&mut rng) % 32) as usize;
                    for _ in 0..extra {
                        data.push(next(&mut rng) as u8);
                    }
                }
                _ => {
                    let len = data.len();
                    if len >= 2 {
                        let at = (next(&mut rng) as usize) % (len - 1);
                        data.swap(at, at + 1);
                    }
                }
            }
        }
        let mut src = BytesSource::new(Arc::from(data.clone()));
        if let Err(err) = probe(&mut src) {
            assert_classified(err, &format!("{tag} round {round} probe"));
            continue;
        }
        let mut dec = make();
        match dec.open(Box::new(BytesSource::new(Arc::from(data)))) {
            Ok(()) => {
                let mut buf16 = [0i16; 32];
                let mut buff = [0f32; 32];
                for _ in 0..64 {
                    match dec.read_i16(&mut buf16) {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(err) => {
                            assert_classified(err, &format!("{tag} round {round} read"));
                            break;
                        }
                    }
                }
                let _ = dec.read_f32(&mut buff);
                let _ = dec.seek(0);
                let _ = dec.close();
            }
            Err(err) => assert_classified(err, &format!("{tag} round {round} open")),
        }
    }
}

/// AAC 两条容器路径的变异回归（ADTS / LATM）。
fn mutate_aac(base: &[u8], rounds: u32, seed: u64, tag: &str) {
    mutate_container(base, rounds, seed, tag, AacDecoder::new);
}

/// Ogg-FLAC 基线取自仓库里的探针种子：Ogg 页层 + FLAC 映射一起变异（09 C-49）。
fn base_ogg_flac() -> Vec<u8> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../fuzz/seeds/probe/07_ogg_flac.oga"
    );
    std::fs::read(path).expect("探针种子必须存在：fuzz/seeds/probe/07_ogg_flac.oga")
}

#[test]
fn mutated_ogg_flac_never_panics() {
    mutate_container(
        &base_ogg_flac(),
        8_000,
        0x0C6F_1A44_0000_0001,
        "ogg-flac",
        OggFlacDecoder::new,
    );
}

#[test]
fn mutated_latm_never_panics() {
    mutate_aac(&base_latm(), 8_000, 0x5EED_1A7B_0000_0001, "latm");
}
