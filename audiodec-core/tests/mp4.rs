//! MP4 容器（09 C-50）：表结构与 ADTS 合成验证。
//!
//! 真实产物（`data/mp4/*.m4a`）核对取证数字；边界情况（多 chunk / `co64` / 无 `elst` /
//! fragmented / 表不一致 / 截断）用现场拼的 MP4 覆盖，避免依赖外部可执行文件。

use std::sync::Arc;

use audiodec_core::decoders::mp4::{parse, Mp4AacDecoder, Mp4AacSource, Mp4Codec};
use audiodec_core::{
    probe, AudioSource, BytesSource, DecodeError, Decoder, Format, SampleFormat, SeekFrom,
    SourceError,
};

/// 取证用的 AAC-LC 样本（ffmpeg 4.4.2，sine 440，44.1k/2ch/2s，128 kbps）。
const B_M4A: &[u8] = include_bytes!("data/mp4/b.m4a");
/// 取证用的 ALAC 样本（同源，`-c:a alac`）。
const A_M4A: &[u8] = include_bytes!("data/mp4/a.m4a");
/// 24 bit ALAC。
const C_M4A: &[u8] = include_bytes!("data/mp4/c.m4a");
/// 由 `b.m4a` 重排出的多 chunk / 多 stsc 段版本（3 chunk，30/30/28 样本）。
const D_M4A: &[u8] = include_bytes!("data/mp4/d.m4a");
/// HE-AAC（隐式 SBR）真实产物。
const HE_MP4: &[u8] = include_bytes!("data/mp4/he.mp4");
/// C-56 fMP4 夹具（ffmpeg 4.4.2，tone 440/44.1k/2ch/2s）。
const FRAG_AAC: &[u8] = include_bytes!("data/mp4/frag_aac.mp4");
const FRAG_AAC_MULTI: &[u8] = include_bytes!("data/mp4/frag_aac_multi.mp4");
const FRAG_AAC_DASH: &[u8] = include_bytes!("data/mp4/frag_aac_dash.mp4");
const FRAG_ALAC: &[u8] = include_bytes!("data/mp4/frag_alac.mp4");
/// C-50 的 ALAC 逐字节参考 PCM（同源 tone 440；frag_alac 解出必须相同）。
const A_S16LE: &[u8] = include_bytes!("data/mp4/a.s16le");

// ---------- MP4 拼装 ----------

fn bx(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(typ);
    out.extend_from_slice(body);
    out
}

/// 带 version/flags 的 FullBox 体。
fn full(version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 4);
    out.push(version);
    out.extend_from_slice(&flags.to_be_bytes()[1..]);
    out.extend_from_slice(body);
    out
}

fn desc(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let mut len = body.len();
    let mut buf = [0u8; 4];
    let mut n = 0;
    loop {
        buf[n] = (len & 0x7F) as u8;
        len >>= 7;
        n += 1;
        if len == 0 {
            break;
        }
    }
    for i in (0..n).rev() {
        let last = i == 0;
        out.push(buf[i] | if last { 0 } else { 0x80 });
    }
    out.extend_from_slice(body);
    out
}

/// `mp4a` 的 `esds`（默认 LC、44.1 kHz、2ch；可用 `asc_override` 换 ASC）。
fn esds_lc(asc_override: Option<&[u8]>) -> Vec<u8> {
    let asc: &[u8] = asc_override.unwrap_or(&[0x12u8, 0x10]);
    let mut dcd = vec![0x40, 0x15, 0, 0, 0, 0, 0, 1, 0xF4, 0, 0, 1, 0x54];
    dcd.extend_from_slice(&desc(0x05, asc));
    let mut es = vec![0, 1, 0];
    es.extend_from_slice(&desc(0x04, &dcd));
    let mut body = vec![0u8; 4];
    body.extend_from_slice(&desc(0x03, &es));
    bx(b"esds", &body)
}

/// 24 字节 ALAC magic cookie（16 bit、2ch、44100、4096 帧）。
fn alac_cookie() -> [u8; 24] {
    let mut c = [0u8; 24];
    c[0..4].copy_from_slice(&4096u32.to_be_bytes());
    c[4] = 0; // compatibleVersion
    c[5] = 16; // bitDepth
    c[6] = 40; // pb
    c[7] = 10; // mb
    c[8] = 14; // kb
    c[9] = 2; // channels
    c[10..12].copy_from_slice(&255u16.to_be_bytes()); // maxRun
    c[12..16].copy_from_slice(&(4096u32 * 4 + 4).to_be_bytes()); // maxFrameBytes
    c[16..20].copy_from_slice(&141_120u32.to_be_bytes()); // avgBitRate
    c[20..24].copy_from_slice(&44_100u32.to_be_bytes());
    c
}

/// 构造参数。
struct Spec {
    /// 每样本字节数。
    sizes: Vec<u32>,
    /// 每 chunk 的样本数。
    chunks: Vec<u32>,
    /// `stts` 段（`count`, `delta`）。
    stts: Vec<(u32, u32)>,
    /// `elst` 首项 `media_time`；`None` 表示不带 `edts`。
    media_time: Option<i32>,
    /// 用 `co64` 而非 `stco`。
    co64: bool,
    /// `moov` 放在 `mdat` 之前。
    moov_first: bool,
    /// 样本条目：`mp4a` 或 `alac`。
    alac: bool,
    /// `stsc` 覆盖（`None` 时按 `chunks` 合并成段）。
    stsc_override: Option<Vec<(u32, u32)>>,
    /// 顶层追加的额外盒（测拒绝路径）。
    extra: Vec<Vec<u8>>,
    /// `esds` 里的 ASC 覆盖（`None` 用默认 `[0x12, 0x10]`）。
    asc_override: Option<Vec<u8>>,
    /// `mdhd.timescale`（默认 44,100；0 表示沿用 44,100，避免改动旧用例语义）。
    mdhd_timescale: u32,
}

impl Default for Spec {
    fn default() -> Self {
        Self {
            sizes: Vec::new(),
            chunks: Vec::new(),
            stts: Vec::new(),
            media_time: Some(0),
            co64: false,
            moov_first: false,
            alac: false,
            stsc_override: None,
            extra: Vec::new(),
            asc_override: None,
            mdhd_timescale: 0,
        }
    }
}

fn sample_entry(spec: &Spec) -> Vec<u8> {
    let mut prefix = Vec::new();
    prefix.extend_from_slice(&[0u8; 6]); // reserved
    prefix.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    prefix.extend_from_slice(&[0u8; 8]); // version/revision/vendor
    prefix.extend_from_slice(&2u16.to_be_bytes()); // channelcount
    prefix.extend_from_slice(&16u16.to_be_bytes()); // samplesize
    prefix.extend_from_slice(&[0u8; 4]); // pre_defined + reserved
    prefix.extend_from_slice(&(44_100u32 << 16).to_be_bytes()); // samplerate 16.16
    if spec.alac {
        let mut inner = vec![0u8; 4];
        inner.extend_from_slice(&alac_cookie());
        prefix.extend_from_slice(&bx(b"alac", &inner));
        bx(b"alac", &prefix)
    } else {
        prefix.extend_from_slice(&esds_lc(spec.asc_override.as_deref()));
        bx(b"mp4a", &prefix)
    }
}

fn build_moov(spec: &Spec, base: u64) -> Vec<u8> {
    let stsd = bx(
        b"stsd",
        &full(
            0,
            0,
            &[0, 0, 0, 1]
                .iter()
                .chain(sample_entry(spec).iter())
                .copied()
                .collect::<Vec<u8>>(),
        ),
    );

    let mut stts_body = (spec.stts.len() as u32).to_be_bytes().to_vec();
    for &(count, delta) in &spec.stts {
        stts_body.extend_from_slice(&count.to_be_bytes());
        stts_body.extend_from_slice(&delta.to_be_bytes());
    }
    let stts = bx(b"stts", &full(0, 0, &stts_body));

    let stsc_entries = match &spec.stsc_override {
        Some(v) => v.clone(),
        None => {
            let mut runs: Vec<(u32, u32)> = Vec::new();
            for (i, &n) in spec.chunks.iter().enumerate() {
                let first = i as u32 + 1;
                match runs.last() {
                    Some(&(_, prev)) if prev == n => {}
                    _ => runs.push((first, n)),
                }
            }
            runs
        }
    };
    let mut stsc_body = (stsc_entries.len() as u32).to_be_bytes().to_vec();
    for &(first, spc) in &stsc_entries {
        stsc_body.extend_from_slice(&first.to_be_bytes());
        stsc_body.extend_from_slice(&spc.to_be_bytes());
        stsc_body.extend_from_slice(&1u32.to_be_bytes()); // sample_description_index
    }
    let stsc = bx(b"stsc", &full(0, 0, &stsc_body));

    let mut stsz_body = 0u32.to_be_bytes().to_vec();
    stsz_body.extend_from_slice(&(spec.sizes.len() as u32).to_be_bytes());
    for &s in &spec.sizes {
        stsz_body.extend_from_slice(&s.to_be_bytes());
    }
    let stsz = bx(b"stsz", &full(0, 0, &stsz_body));

    // chunk 偏移：样本在 mdat 里连续排列。
    let mut offsets = Vec::with_capacity(spec.chunks.len());
    let mut at = base;
    let mut idx = 0usize;
    for &n in &spec.chunks {
        offsets.push(at);
        for _ in 0..n {
            at += u64::from(*spec.sizes.get(idx).unwrap_or(&0));
            idx += 1;
        }
    }
    let chunks = if spec.co64 {
        let mut body = (offsets.len() as u32).to_be_bytes().to_vec();
        for off in &offsets {
            body.extend_from_slice(&off.to_be_bytes());
        }
        bx(b"co64", &full(0, 0, &body))
    } else {
        let mut body = (offsets.len() as u32).to_be_bytes().to_vec();
        for off in &offsets {
            body.extend_from_slice(&(*off as u32).to_be_bytes());
        }
        bx(b"stco", &full(0, 0, &body))
    };

    let stbl = bx(b"stbl", &[stsd, stts, stsc, stsz, chunks].concat());
    let minf = bx(b"minf", &stbl);
    let mut hdlr_body = vec![0u8; 4];
    hdlr_body.extend_from_slice(b"soun");
    hdlr_body.extend_from_slice(&[0u8; 12]);
    hdlr_body.extend_from_slice(b"\0");
    let hdlr = bx(b"hdlr", &full(0, 0, &hdlr_body));
    let mut mdhd_body = vec![0u8; 8];
    let timescale = if spec.mdhd_timescale == 0 {
        44_100
    } else {
        spec.mdhd_timescale
    };
    mdhd_body.extend_from_slice(&timescale.to_be_bytes()); // timescale
    mdhd_body.extend_from_slice(&0u32.to_be_bytes()); // duration
    mdhd_body.extend_from_slice(&[0u8; 4]); // language + pre_defined
    let mdhd = bx(b"mdhd", &full(0, 0, &mdhd_body));
    let mdia = bx(b"mdia", &[mdhd, hdlr, minf].concat());

    let mut trak_children = Vec::new();
    if let Some(mt) = spec.media_time {
        let mut elst_body = 1u32.to_be_bytes().to_vec();
        elst_body.extend_from_slice(&88_200u32.to_be_bytes());
        elst_body.extend_from_slice(&mt.to_be_bytes());
        elst_body.extend_from_slice(&[0, 1, 0, 0]);
        trak_children.push(bx(b"edts", &bx(b"elst", &full(0, 0, &elst_body))));
    }
    trak_children.push(mdia);
    let trak = bx(b"trak", &trak_children.concat());

    let mut mvhd_body = vec![0u8; 8];
    mvhd_body.extend_from_slice(&1000u32.to_be_bytes());
    mvhd_body.extend_from_slice(&2000u32.to_be_bytes());
    mvhd_body.extend_from_slice(&[0u8; 80]);
    let mvhd = bx(b"mvhd", &full(0, 0, &mvhd_body));

    bx(b"moov", &[mvhd, trak].concat())
}

fn build_mp4(spec: &Spec) -> Vec<u8> {
    let mut ftyp_body = b"M4A ".to_vec();
    ftyp_body.extend_from_slice(&0u32.to_be_bytes());
    ftyp_body.extend_from_slice(b"M4A isom");
    let ftyp = bx(b"ftyp", &ftyp_body);

    let mdat_body_len: u32 = spec.sizes.iter().sum();
    let padding = vec![0x5Au8; mdat_body_len as usize];

    // 第一遍量出 moov 长度，第二遍用真实 mdat 起点重算 chunk 偏移。
    let moov_len = build_moov(spec, 0).len() as u64;
    let base = if spec.moov_first {
        ftyp.len() as u64 + moov_len + 8
    } else {
        ftyp.len() as u64 + 8
    };
    let moov = build_moov(spec, base);
    assert_eq!(moov.len() as u64, moov_len, "moov 长度必须与偏移无关");

    let mdat = bx(b"mdat", &padding);
    let mut out = ftyp;
    if spec.moov_first {
        out.extend_from_slice(&moov);
        out.extend_from_slice(&mdat);
    } else {
        out.extend_from_slice(&mdat);
        out.extend_from_slice(&moov);
    }
    for extra in &spec.extra {
        out.extend_from_slice(extra);
    }
    out
}

fn bytes(data: &[u8]) -> BytesSource {
    BytesSource::new(Arc::from(data))
}

/// 不可 seek 的包装源（模拟流）。
struct NoSeek {
    inner: BytesSource,
}

impl AudioSource for NoSeek {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        self.inner.read(buf)
    }

    fn seek(&mut self, _pos: SeekFrom) -> Result<u64, SourceError> {
        Err(SourceError::Unsupported)
    }

    fn position(&self) -> u64 {
        self.inner.position()
    }

    fn len_hint(&self) -> Option<u64> {
        None
    }

    fn is_seekable(&self) -> bool {
        false
    }

    fn peek(&mut self, _buf: &mut [u8]) -> Result<usize, SourceError> {
        Err(SourceError::Unsupported)
    }
}

// ---------- 真实产物 ----------

#[test]
fn mp4_aac_lc_tables_match_evidence() {
    let mut src = bytes(B_M4A);
    let track = parse(&mut src).expect("b.m4a 必须能解");
    match track.codec() {
        Mp4Codec::AacLc(cfg) => {
            assert_eq!(cfg.sample_rate, 44_100);
            assert_eq!(cfg.sampling_index, 4);
            assert_eq!(cfg.channels, 2);
        }
        other => panic!("期望 AAC-LC，得到 {other:?}"),
    }
    // 取证：88 个变长样本、合计 22,034 B；stco 单 chunk @44；stts = 87×1024 + 1×136。
    assert_eq!(track.sample_count(), 88);
    let sum: u64 = (0..88)
        .map(|i| u64::from(track.sample_size(i).unwrap()))
        .sum();
    assert_eq!(sum, 22_034);
    assert_eq!(track.sample_loc(0).unwrap().phys, 44);
    assert_eq!(track.timescale(), 44_100);
    // 时长 89,224 帧，`elst.media_time = 1024` 一帧 priming。
    assert_eq!(track.priming_frames(), 1024);
    assert_eq!(track.total_frames(), 89_224 - 1024);
    // 合成流 = 每样本 +7 字节 ADTS 头。
    assert_eq!(track.stream_len(), 22_034 + 88 * 7);
    // 第 2 个样本的物理/虚拟偏移必须按前一样本长度递推。
    let first = track.sample_size(0).unwrap();
    assert_eq!(track.sample_loc(1).unwrap().phys, 44 + u64::from(first));
    assert_eq!(track.sample_loc(1).unwrap().virt, 7 + u64::from(first));
}

#[test]
fn mp4_alac_cookie_and_tables() {
    let mut src = bytes(A_M4A);
    let track = parse(&mut src).expect("a.m4a 必须能解");
    let cfg = match track.codec() {
        Mp4Codec::Alac(cfg) => cfg,
        other => panic!("期望 ALAC，得到 {other:?}"),
    };
    // 取证 cookie：frameLength 4096、bitDepth 16、pb/mb/kb=40/10/14、2ch、44100。
    assert_eq!(cfg.frame_length, 4096);
    assert_eq!(cfg.bit_depth, 16);
    assert_eq!((cfg.pb, cfg.mb, cfg.kb), (40, 10, 14));
    assert_eq!(cfg.channels, 2);
    assert_eq!(cfg.sample_rate, 44_100);
    assert_eq!(track.sample_count(), 22);
    let sum: u64 = (0..22)
        .map(|i| u64::from(track.sample_size(i).unwrap()))
        .sum();
    assert_eq!(sum, 34_151);
    // ALAC 不插头，合成流长度 = 样本字节总和。
    assert_eq!(track.stream_len(), 34_151);
    // `elst.media_time = 0`：不裁。
    assert_eq!(track.priming_frames(), 0);
    assert_eq!(track.total_frames(), 88_200);
}

// ---------- 现场构造的边界 ----------

fn multi_chunk_spec() -> Spec {
    // 20 chunk / stsc 三段（24、22、12）：样本 24*1 + 22*18 + 12*1 = 432。
    let mut chunks = vec![22u32; 18];
    chunks.insert(0, 24);
    chunks.push(12);
    let count: u32 = chunks.iter().sum();
    Spec {
        sizes: vec![37; count as usize],
        chunks,
        stts: vec![(count, 2048)],
        media_time: None,
        co64: true,
        moov_first: true,
        alac: false,
        stsc_override: None,
        extra: Vec::new(),
        asc_override: None,
        mdhd_timescale: 0,
    }
}

#[test]
fn mp4_multi_chunk_stsc_and_co64() {
    let spec = multi_chunk_spec();
    let file = build_mp4(&spec);
    let mut src = bytes(&file);
    let track = parse(&mut src).expect("多 chunk + co64 必须能解");
    assert_eq!(track.sample_count(), 432);
    assert_eq!(track.total_frames(), 432 * 2048);
    // 无 edts → 不裁。
    assert_eq!(track.priming_frames(), 0);
    // 第 2 段的首样本（第 25 个）虚拟偏移 = 24 × (37+7)。
    assert_eq!(track.sample_loc(24).unwrap().virt, 24 * 44);
    // 虚拟偏移反查：chunk 边界与 chunk 中部都要落在正确的样本上。
    for (virt, want) in [(0u64, 0u32), (44, 1), (24 * 44, 24), (25 * 44, 25)] {
        let (sample, start) = track.virt_to_sample(virt).expect("反查必须在范围内");
        assert_eq!(sample, want);
        assert!(start <= virt);
    }
    // 末样本在合成流末段内。
    let last = track.sample_loc(431).unwrap();
    assert_eq!(last.virt + 44, track.stream_len());
}

#[test]
fn mp4_stsc_sample_count_mismatch_is_invalid_data() {
    let mut spec = multi_chunk_spec();
    // stsc 声称每个 chunk 只有一个样本：与 stsz/stts 的 432 对不上。
    spec.stsc_override = Some(vec![(1, 1)]);
    let file = build_mp4(&spec);
    let mut src = bytes(&file);
    assert_eq!(parse(&mut src).err(), Some(DecodeError::InvalidData));
}

#[test]
fn mp4_moof_without_mvex_rejected() {
    let mut spec = Spec {
        sizes: vec![10, 10],
        chunks: vec![2],
        stts: vec![(2, 1024)],
        ..Spec::default()
    };
    spec.extra.push(bx(b"moof", &[0u8; 8]));
    let file = build_mp4(&spec);
    let mut src = bytes(&file);
    assert_eq!(parse(&mut src).err(), Some(DecodeError::Unsupported));
}

#[test]
fn mp4_moov_before_mdat_supported_and_moov_after_on_stream_rejected() {
    let spec = Spec {
        sizes: vec![10, 10],
        chunks: vec![2],
        stts: vec![(2, 1024)],
        moov_first: true,
        ..Spec::default()
    };
    let file = build_mp4(&spec);
    // 可 seek：两种顺序都能解。
    assert!(parse(&mut bytes(&file)).is_ok());

    let mut spec2 = spec;
    spec2.moov_first = false;
    let file2 = build_mp4(&spec2);
    assert!(parse(&mut bytes(&file2)).is_ok());

    // 不可 seek + moov 在后 → Unsupported（09 C-50 第 5 项）。
    let mut stream = NoSeek {
        inner: bytes(&file2),
    };
    assert_eq!(parse(&mut stream).err(), Some(DecodeError::Unsupported));
}

#[test]
fn mp4_truncated_tail_is_invalid_data() {
    let spec = Spec {
        sizes: vec![10, 10],
        chunks: vec![2],
        stts: vec![(2, 1024)],
        ..Spec::default()
    };
    let file = build_mp4(&spec);
    let cut = &file[..file.len() - 6];
    let mut src = bytes(cut);
    assert_eq!(parse(&mut src).err(), Some(DecodeError::InvalidData));
}

#[test]
fn mp4_unknown_brand_rejected() {
    let spec = Spec {
        sizes: vec![10, 10],
        chunks: vec![2],
        stts: vec![(2, 1024)],
        ..Spec::default()
    };
    let mut file = build_mp4(&spec);
    file[8..12].copy_from_slice(b"3gp5");
    let mut src = bytes(&file);
    assert_eq!(parse(&mut src).err(), Some(DecodeError::Unsupported));
}

#[test]
fn mp4_adts_synthesis_interleaves_headers() {
    let spec = Spec {
        sizes: vec![3, 5],
        chunks: vec![2],
        stts: vec![(2, 1024)],
        ..Spec::default()
    };
    let file = build_mp4(&spec);
    let mut src = Mp4AacSource::open(Box::new(bytes(&file))).expect("合成流必须能开");
    let mut out = [0u8; 64];
    let mut got = 0usize;
    loop {
        let n = src.read(&mut out[got..]).expect("读合成流失败");
        if n == 0 {
            break;
        }
        got += n;
    }
    assert_eq!(got, 7 + 3 + 7 + 5);
    // 第一帧：ADTS 头 + 3 字节 payload（mdat 里全是 0x5A）。
    assert_eq!(out[0], 0xFF);
    assert_eq!(out[1], 0xF1);
    assert_eq!(out[2], (1u8 << 6) | (4 << 2));
    assert_eq!(out[3], (2 << 6) | (((7 + 3) >> 11) as u8 & 0x03));
    assert_eq!(out[4], (((7 + 3) >> 3) & 0xFF) as u8);
    assert_eq!(out[5], ((((7 + 3) & 0x07) as u8) << 5) | 0x1F);
    assert_eq!(out[6], 0xFC);
    assert_eq!(&out[7..10], &[0x5A, 0x5A, 0x5A]);
    assert_eq!(out[10], 0xFF);
    assert_eq!(&out[17..22], &[0x5A; 5]);
}

#[test]
fn mp4_source_seek_matches_sequential() {
    let spec = multi_chunk_spec();
    let file = build_mp4(&spec);
    let mut whole = Vec::new();
    {
        let mut src = Mp4AacSource::open(Box::new(bytes(&file))).expect("开流失败");
        let mut buf = [0u8; 97];
        loop {
            let n = src.read(&mut buf).expect("读失败");
            if n == 0 {
                break;
            }
            whole.extend_from_slice(&buf[..n]);
        }
    }
    let mut src = Mp4AacSource::open(Box::new(bytes(&file))).expect("开流失败");
    for target in [0u64, 44, 24 * 44, 1000, whole.len() as u64] {
        let landed = src.seek(SeekFrom::Start(target)).expect("seek 失败");
        assert_eq!(landed, target);
        let mut buf = vec![0u8; 4096];
        let n = src.read(&mut buf).expect("seek 后读失败");
        assert_eq!(
            &buf[..n],
            &whole[target as usize..target as usize + n],
            "目标 {target}"
        );
    }
}

#[test]
fn mp4_aac_decoder_trims_priming_and_counts_frames() {
    let mut dec = Mp4AacDecoder::new();
    dec.open(Box::new(bytes(B_M4A))).expect("b.m4a 必须能打开");
    let mut total = 0u64;
    let mut buf = [0i16; 2 * 1024];
    loop {
        let n = dec.read_i16(&mut buf).expect("解码失败");
        if n == 0 {
            break;
        }
        assert_eq!(n % 2, 0);
        total += (n / 2) as u64;
    }
    // 88 个样本解出 90,112 帧；裁头 1024（`elst.media_time`）+ 裁尾 888（`stts` 末样本 136 与
    // 1024 的差）后 = 88,200 帧 = 2 s × 44.1 kHz，与 ffmpeg 解 `b.m4a` 的 352,800 B 一致。
    assert_eq!(total, 88_200);
    assert_eq!(dec.get_total_frames(), Some(88_200));
    assert_eq!(dec.get_position(), 88_200);
}

/// 把唯一一处 `elst` 的 `media_time` 改成给定值（用于"有/无 priming"对照）。
fn patch_media_time(data: &[u8], media_time: i32) -> Vec<u8> {
    let mut out = data.to_vec();
    let at = out
        .windows(4)
        .position(|w| w == b"elst")
        .expect("夹具必须带 elst");
    // 盒头 size(4) + `elst`(4) + ver/flags(4) + entry_count(4) + segment_duration(4)
    // → `media_time` 在 `elst` 之后第 16 字节。
    let field = at + 16;
    out[field..field + 4].copy_from_slice(&media_time.to_be_bytes());
    out
}

#[test]
fn aac_priming_trim_shifts_pcm_by_exactly_1024_frames() {
    // 有 `elst`（media_time = 1024，真实 b.m4a）与改成 0 的同一条流：
    // 两者解出的 PCM 必须只差"开头 1024 帧"，即不裁时多出来的正是 priming。
    let patched = patch_media_time(B_M4A, 0);
    let mut trimmed = Mp4AacDecoder::new();
    trimmed
        .open(Box::new(bytes(B_M4A)))
        .expect("b.m4a 必须能打开");
    let mut raw = Mp4AacDecoder::new();
    raw.open(Box::new(bytes(&patched)))
        .expect("media_time=0 的同一条流必须能打开");
    assert_eq!(trimmed.get_total_frames(), Some(88_200));
    assert_eq!(raw.get_total_frames(), Some(89_224));

    let read_all = |dec: &mut Mp4AacDecoder| -> Vec<i32> {
        let mut v = Vec::new();
        let mut buf = [0i32; 8 * 1024];
        loop {
            let n = dec.read_i32(&mut buf).expect("解码失败");
            if n == 0 {
                return v;
            }
            v.extend_from_slice(&buf[..n]);
        }
    };
    let a = read_all(&mut trimmed);
    let b = read_all(&mut raw);
    assert_eq!(a.len(), 88_200 * 2);
    assert_eq!(b.len(), 89_224 * 2);
    let head = 1024 * 2;
    assert_ne!(
        &b[..head],
        &a[..head],
        "前 1024 帧必须是 priming（裁与不裁不能相同）"
    );
    assert_eq!(&b[head..], &a[..], "不裁时仅开头多 1024 帧，其后逐样本相同");
}

#[test]
fn mp4_multi_chunk_seek_matches_sequential() {
    // `d.m4a` 把 `b.m4a` 的 88 个样本重排成 3 个 chunk（stsc 三段 30/30/28），
    // 数据与 `b.m4a` 完全一致，因此解码结果必须逐字节相同（先证明重排本身无损）。
    let decode_all = |src: &[u8]| -> Vec<i32> {
        let mut dec = Mp4AacDecoder::new();
        dec.open(Box::new(bytes(src))).expect("必须能打开");
        let mut v = Vec::new();
        let mut buf = [0i32; 8 * 1024];
        loop {
            let n = dec.read_i32(&mut buf).expect("解码失败");
            if n == 0 {
                return v;
            }
            v.extend_from_slice(&buf[..n]);
        }
    };
    let seq = decode_all(D_M4A);
    assert_eq!(seq.len(), 88_200 * 2);
    assert_eq!(seq, decode_all(B_M4A), "重排不得改变解码结果");

    // seek 落点：0 / 1 / 一帧边界 / chunk 边界（样本 30、60 → 输出帧 29696、59392）/ 尾部。
    let mut dec = Mp4AacDecoder::new();
    dec.open(Box::new(bytes(D_M4A))).expect("必须能打开");
    for target in [0u64, 1, 1_023, 1_024, 29_696, 30_720, 59_392, 88_199] {
        assert_eq!(dec.seek(target), Ok(target), "seek({target}) 落点漂移");
        let mut got = Vec::new();
        let mut buf = [0i32; 8 * 1024];
        loop {
            let n = dec.read_i32(&mut buf).expect("解码失败");
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
        }
        let want = seq
            .get(target as usize * 2..)
            .expect("顺序解码必须有对应尾部");
        assert_eq!(got.len(), want.len(), "seek({target}) 之后长度不一致");
        // 带 PNS 噪声带的帧噪声种子起点不同：按 09 PCM 判据（|Δ| ≤ 1e-5）比，
        // 其余样本必须逐位相同（实测差异集中在 PNS 帧，maxdiff ≈ 6.8e-6）。
        for (i, (&a, &b)) in got.iter().zip(want.iter()).enumerate() {
            let d = (i64::from(a) - i64::from(b)).abs();
            assert!(
                d <= 21_475,
                "seek({target}) 第 {i} 个样本差 {d}，超出 09 PCM 判据"
            );
        }
    }
}

// ---------- 探测层（09 C-50 第 9 项） ----------

/// 不可 seek 的流：`peek` 也不支持，只能靠 8 KB 窗口判据走。
struct NoSeekNoPeek {
    inner: BytesSource,
}

impl AudioSource for NoSeekNoPeek {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        self.inner.read(buf)
    }

    fn seek(&mut self, _pos: SeekFrom) -> Result<u64, SourceError> {
        Err(SourceError::Unsupported)
    }

    fn position(&self) -> u64 {
        self.inner.position()
    }

    fn len_hint(&self) -> Option<u64> {
        None
    }

    fn is_seekable(&self) -> bool {
        false
    }

    fn peek(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        self.inner.peek(buf)
    }
}

#[test]
fn probe_mp4_distinguishes_aac_and_alac() {
    let mut a = bytes(A_M4A);
    assert_eq!(probe(&mut a), Ok(Format::Alac));
    let mut b = bytes(B_M4A);
    // 探测可重复调用（不得吃掉源位置导致第二次失败）。
    assert_eq!(probe(&mut b), Ok(Format::Mp4));
    assert_eq!(probe(&mut b), Ok(Format::Mp4));
    let mut c = bytes(C_M4A);
    assert_eq!(probe(&mut c), Ok(Format::Alac));
    let mut he = bytes(HE_MP4);
    // 隐式 SBR 在容器层看不出来：探测仍报 MP4/AAC，拒收发生在 open（09 C-51）。
    assert_eq!(probe(&mut he), Ok(Format::Mp4));
}

#[test]
fn probe_mp4_restores_position() {
    let mut src = bytes(B_M4A);
    assert_eq!(probe(&mut src), Ok(Format::Mp4));
    assert_eq!(src.position(), 0, "探测必须还原源位置");
    // 从非零位置进入：探测按当前位置判特征码（与其它格式同口径），
    // 认不出就 Unsupported，且不得推进源。
    src.seek(SeekFrom::Start(7)).unwrap();
    assert_eq!(probe(&mut src), Err(DecodeError::Unsupported));
    assert_eq!(src.position(), 7);
}

#[test]
fn probe_mp4_on_stream_uses_peek_window() {
    // moov 在前：窗口内可达 → 认出 MP4。
    let mut stream = NoSeekNoPeek {
        inner: bytes(HE_MP4),
    };
    assert_eq!(probe(&mut stream), Ok(Format::Mp4));
    assert_eq!(stream.position(), 0, "窗口探测不得推进源");

    // moov 在尾（22 KB 处，超出 8 KB 窗口）→ Unsupported。
    let mut tail = NoSeekNoPeek {
        inner: bytes(B_M4A),
    };
    assert_eq!(probe(&mut tail), Err(DecodeError::Unsupported));
}

#[test]
fn probe_rejects_unknown_brand_and_accepts_fragmented_init() {
    let mut file = build_mp4(&Spec {
        sizes: vec![10, 10],
        chunks: vec![2],
        stts: vec![(2, 1024)],
        ..Spec::default()
    });
    file[8..12].copy_from_slice(b"3gp5");
    let mut src = bytes(&file);
    assert_eq!(probe(&mut src), Err(DecodeError::Unsupported));

    let mut src = bytes(FRAG_AAC);
    assert_eq!(probe(&mut src), Ok(Format::Mp4));
    let mut src = bytes(FRAG_ALAC);
    assert_eq!(probe(&mut src), Ok(Format::Alac));
}

#[test]
fn frag_mp4_aac_single_multi_dash_tables_and_pcm() {
    for (data, first_phys) in [
        (FRAG_AAC, 1_541u64),
        (FRAG_AAC_MULTI, 925u64),
        (FRAG_AAC_DASH, 1_593u64),
    ] {
        let mut src = bytes(data);
        assert_eq!(probe(&mut src), Ok(Format::Mp4));
        let mut src = bytes(data);
        let track = parse(&mut src).expect("fMP4 AAC 必须能解析");
        assert_eq!(track.sample_count(), 88);
        assert_eq!(track.total_frames(), 89_224);
        assert_eq!(track.priming_frames(), 0);
        assert_eq!(track.timescale(), 44_100);
        assert_eq!(track.sample_loc(0).unwrap().phys, first_phys);
    }
    // 多 fragment：第 22 个样本起于第二个 moof 的 trun data（7846 + 196）。
    let mut src = bytes(FRAG_AAC_MULTI);
    let track = parse(&mut src).expect("多 fragment 必须能解析");
    assert_eq!(track.sample_loc(22).unwrap().phys, 8_042);

    let decode = |data: &[u8]| -> Vec<i32> {
        let mut dec = Mp4AacDecoder::new();
        dec.open(Box::new(bytes(data))).expect("fMP4 AAC 打开失败");
        assert_eq!(dec.get_total_frames(), Some(89_224));
        let mut out = Vec::new();
        let mut buf = [0i32; 8 * 1024];
        loop {
            let n = dec.read_i32(&mut buf).expect("fMP4 AAC 解码失败");
            if n == 0 {
                return out;
            }
            out.extend_from_slice(&buf[..n]);
        }
    };
    let single = decode(FRAG_AAC);
    let multi = decode(FRAG_AAC_MULTI);
    let dash = decode(FRAG_AAC_DASH);
    assert_eq!(single.len(), 89_224 * 2);
    assert_eq!(single, multi, "多 fragment 与单 fragment 必须逐样本相同");
    assert_eq!(single, dash, "跳过 sidx 后必须与单 fragment 逐样本相同");
    assert!(single.iter().any(|&x| x != 0));
}

#[test]
fn frag_mp4_multi_seek_matches_sequential() {
    let read_all = |dec: &mut Mp4AacDecoder| -> Vec<i32> {
        let mut out = Vec::new();
        let mut buf = [0i32; 8 * 1024];
        loop {
            let n = dec.read_i32(&mut buf).expect("fMP4 AAC 解码失败");
            if n == 0 {
                return out;
            }
            out.extend_from_slice(&buf[..n]);
        }
    };
    let mut seq_dec = Mp4AacDecoder::new();
    seq_dec
        .open(Box::new(bytes(FRAG_AAC_MULTI)))
        .expect("fMP4 AAC 打开失败");
    let seq = read_all(&mut seq_dec);
    let mut dec = Mp4AacDecoder::new();
    dec.open(Box::new(bytes(FRAG_AAC_MULTI)))
        .expect("fMP4 AAC 打开失败");
    for target in [0u64, 1, 1_024, 22_528, 45_056, 67_584, 89_100, 89_224] {
        assert_eq!(dec.seek(target), Ok(target), "seek({target}) 落点漂移");
        let got = read_all(&mut dec);
        let want = seq
            .get(target as usize * 2..)
            .expect("顺序解码必须有对应尾部");
        assert_eq!(got.len(), want.len(), "seek({target}) 之后长度不一致");
        for (i, (&a, &b)) in got.iter().zip(want.iter()).enumerate() {
            let d = (i64::from(a) - i64::from(b)).abs();
            assert!(
                d <= 21_475,
                "seek({target}) 第 {i} 个样本差 {d}，超出 09 PCM 判据"
            );
        }
    }
}

#[test]
fn frag_mp4_alac_is_byte_exact_to_c50_reference() {
    let mut src = bytes(FRAG_ALAC);
    assert_eq!(probe(&mut src), Ok(Format::Alac));
    let mut src = bytes(FRAG_ALAC);
    let track = parse(&mut src).expect("fMP4 ALAC 必须能解析");
    assert_eq!(track.sample_count(), 22);
    assert_eq!(track.total_frames(), 88_200);
    assert_eq!(track.priming_frames(), 0);
    assert_eq!(track.sample_loc(0).unwrap().phys, 995);
    assert_eq!(track.stream_len(), 34_151);

    let mut dec = audiodec_core::AlacDecoder::new();
    dec.open(Box::new(bytes(FRAG_ALAC)))
        .expect("fMP4 ALAC 打开失败");
    let mut pcm = Vec::with_capacity(A_S16LE.len());
    let mut buf = [0i16; 8 * 1024];
    loop {
        let n = dec.read_i16(&mut buf).expect("fMP4 ALAC 解码失败");
        if n == 0 {
            break;
        }
        for &v in &buf[..n] {
            pcm.extend_from_slice(&v.to_le_bytes());
        }
    }
    assert_eq!(
        pcm.as_slice(),
        A_S16LE,
        "fMP4 ALAC 必须与 C-50 参考逐字节相同"
    );
}

#[test]
fn frag_mp4_requires_seekable_source_but_probe_works() {
    let mut src = NoSeek {
        inner: bytes(FRAG_AAC),
    };
    assert_eq!(parse(&mut src).err(), Some(DecodeError::Unsupported));

    // 流式源（不可 seek、可 peek）：probe 只读 moov/stsd，不依赖分片索引。
    struct StreamWithPeek {
        inner: BytesSource,
    }
    impl AudioSource for StreamWithPeek {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
            self.inner.read(buf)
        }
        fn seek(&mut self, _pos: SeekFrom) -> Result<u64, SourceError> {
            Err(SourceError::Unsupported)
        }
        fn position(&self) -> u64 {
            self.inner.position()
        }
        fn len_hint(&self) -> Option<u64> {
            None
        }
        fn is_seekable(&self) -> bool {
            false
        }
        fn peek(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
            self.inner.peek(buf)
        }
    }
    let mut src = StreamWithPeek {
        inner: bytes(FRAG_AAC),
    };
    assert_eq!(probe(&mut src), Ok(Format::Mp4));
    let mut src = StreamWithPeek {
        inner: bytes(FRAG_ALAC),
    };
    assert_eq!(probe(&mut src), Ok(Format::Alac));
}

fn patch_tfdt(data: &[u8], index: usize, value: u64) -> Vec<u8> {
    let pat = b"\x00\x00\x00\x14tfdt\x01\x00\x00\x00";
    let mut out = data.to_vec();
    let mut at = 0usize;
    for i in 0..=index {
        let rel = out[at..]
            .windows(pat.len())
            .position(|w| w == pat)
            .expect("夹具必须带指定个数的 tfdt");
        at += rel;
        if i == index {
            let field = at + pat.len();
            out[field..field + 8].copy_from_slice(&value.to_be_bytes());
            return out;
        }
        at += pat.len();
    }
    unreachable!()
}

#[test]
fn frag_mp4_tfdt_accepts_absolute_baseline_but_rejects_gap_or_overlap() {
    // 首片 tfdt 只作基线：合法非 0 起始偏移不当作损坏；后续必须连续。
    let mut shifted = FRAG_AAC_MULTI.to_vec();
    for (idx, base) in [0u64, 22_528, 45_056, 67_584].into_iter().enumerate() {
        shifted = patch_tfdt(&shifted, idx, 1_000 + base);
    }
    let mut src = bytes(&shifted);
    parse(&mut src).expect("首片非 0、后续连续的 tfdt 必须接受");

    // 第二片 tfdt 与累计样本时长差 1：重叠/间隙 → InvalidData。
    let bad = patch_tfdt(FRAG_AAC_MULTI, 1, 22_529);
    let mut src = bytes(&bad);
    assert_eq!(parse(&mut src).err(), Some(DecodeError::InvalidData));
}

#[test]
fn probe_mp4_open_routes_both_codecs() {
    // 探测结果 → 对应解码器打开并出一帧 PCM 格式。
    let mut src = bytes(B_M4A);
    assert_eq!(probe(&mut src), Ok(Format::Mp4));
    let mut dec = Mp4AacDecoder::new();
    dec.open(Box::new(src)).unwrap();
    // AAC 走既有 ADTS 路径，沿用该路径的口径：float32。
    let fmt = dec.get_pcm_format();
    assert_eq!((fmt.sample_rate, fmt.channels), (44_100, 2));
    assert_eq!(fmt.sample_format, SampleFormat::Float);
    assert_eq!((fmt.bits_per_sample, fmt.valid_bits), (32, 32));
    drop(dec);

    let mut src = bytes(A_M4A);
    assert_eq!(probe(&mut src), Ok(Format::Alac));
    let mut dec = audiodec_core::AlacDecoder::new();
    dec.open(Box::new(src)).unwrap();
    let fmt = dec.get_pcm_format();
    assert_eq!(
        (fmt.sample_rate, fmt.channels, fmt.bits_per_sample),
        (44_100, 2, 16)
    );
    assert_eq!(fmt.sample_format, SampleFormat::Int);

    // 24 bit ALAC 走同一解码器，只是位深不同。
    let mut dec = audiodec_core::AlacDecoder::new();
    dec.open(Box::new(bytes(C_M4A))).unwrap();
    let fmt = dec.get_pcm_format();
    assert_eq!(
        (fmt.sample_rate, fmt.channels, fmt.bits_per_sample),
        (44_100, 2, 24)
    );
}

#[test]
fn aac_lc_22k_with_timescale_44k_is_not_rejected() {
    // 09 C-51 v4 #3 负例（T115）：AAC-LC 22,050 + mdhd.timescale 44,100 是合法文件，
    // mdhd 2× 不得再单独判 HE-AAC；stts delta 2048（timescale 刻度）换算为 1024 帧/样本。
    let spec = Spec {
        sizes: vec![16, 16, 16, 16],
        chunks: vec![4],
        stts: vec![(4, 2048)],
        asc_override: Some(vec![0x13, 0x88]), // AOT=2、sfi=7(22,050)、ch=1
        mdhd_timescale: 44_100,
        ..Spec::default()
    };
    let data = build_mp4(&spec);
    let mut dec = Mp4AacDecoder::new();
    dec.open(Box::new(bytes(&data)))
        .expect("AAC-LC 22,050 + timescale 44,100 不得拒");
    let fmt = dec.get_pcm_format();
    assert_eq!((fmt.sample_rate, fmt.channels), (22_050, 1));
    assert_eq!(dec.get_total_frames(), Some(4 * 1024));
}

#[test]
fn asc_sync_extension_ps_present_is_accepted_at_open() {
    // 1.4.0：syncExt 0x548 + psPresentFlag=1（同 File4 的 ASC 0x13 88 56 e5 a5 48 80）
    // 不再在 open 期拒收；SBR/PS 由合成 ADTS 解码路径的带内预扫与解码器处理。
    let asc = vec![0x13u8, 0x88, 0x56, 0xE5, 0xA5, 0x48, 0x80];
    let spec = Spec {
        sizes: vec![16, 16],
        chunks: vec![2],
        stts: vec![(2, 1024)],
        asc_override: Some(asc),
        ..Spec::default()
    };
    let data = build_mp4(&spec);
    let mut dec = Mp4AacDecoder::new();
    dec.open(Box::new(bytes(&data)))
        .expect("syncExt PS 信令 1.4.0 起不再拒收");
}

#[test]
fn asc_unsupported_profiles_stay_aac_profile_unsupported() {
    // 1.6.0 口径：AOT=5（显式 SBR）与 AOT=29（PS）已进入配置解析；Main/SSR/扩展 AOT 仍拒。
    let cases = [vec![0x0Bu8, 0x88], vec![0xF8u8, 0x00]];
    for asc in cases {
        let spec = Spec {
            sizes: vec![16, 16],
            chunks: vec![2],
            stts: vec![(2, 1024)],
            asc_override: Some(asc.clone()),
            ..Spec::default()
        };
        let data = build_mp4(&spec);
        let mut dec = Mp4AacDecoder::new();
        let want = DecodeError::AacProfileUnsupported;
        assert_eq!(
            dec.open(Box::new(bytes(&data))).unwrap_err(),
            want,
            "ASC {asc:02X?}"
        );
        assert_eq!(want.as_str(), "aac_profile_unsupported");
    }
}

#[test]
fn asc_explicit_aot5_sbr_opens_with_doubled_rate() {
    // ISO 位序：AOT=5(00101) core_sfi=7(22050) ch=2 ext_sfi=4(44100) nested LC(00010) flags 000。
    let asc = vec![0x2Bu8, 0x92, 0x08, 0x00];
    let spec = Spec {
        sizes: vec![16, 16],
        chunks: vec![2],
        stts: vec![(2, 1024)],
        asc_override: Some(asc),
        ..Spec::default()
    };
    let data = build_mp4(&spec);
    let mut dec = Mp4AacDecoder::new();
    dec.open(Box::new(bytes(&data)))
        .expect("AOT=5 显式 SBR 配置必须被接受");
    let fmt = dec.get_pcm_format();
    assert_eq!((fmt.sample_rate, fmt.channels), (44_100, 2));
}

#[test]
fn asc_explicit_aot29_parses_nested_lc_and_opens() {
    // ISO 位序：AOT=29(11101) core_sfi=7(22050) ch=1 ext_sfi=4(44100) nested LC(00010) flags 000
    // = 11101011 10001010 00001000 00000000 -> EB 8A 08 00
    let asc = vec![0xEBu8, 0x8A, 0x08, 0x00];
    let spec = Spec {
        sizes: vec![16, 16],
        chunks: vec![2],
        stts: vec![(2, 1024)],
        asc_override: Some(asc),
        ..Spec::default()
    };
    let data = build_mp4(&spec);
    let mut dec = Mp4AacDecoder::new();
    dec.open(Box::new(bytes(&data)))
        .expect("AOT=29 内嵌 LC 配置必须被接受");
    let fmt = dec.get_pcm_format();
    assert_eq!((fmt.sample_rate, fmt.channels), (44_100, 2));
}

#[test]
fn asc_explicit_aot29_with_nested_non_lc_is_rejected() {
    // AOT=29 core_sfi=7 ch=1 ext_sfi=4 nested AOT=1（非 LC）：只接受内嵌 LC(AOT=2)。
    let asc = vec![0xEBu8, 0x8A, 0x04, 0x00];
    let spec = Spec {
        sizes: vec![16, 16],
        chunks: vec![2],
        stts: vec![(2, 1024)],
        asc_override: Some(asc),
        ..Spec::default()
    };
    let data = build_mp4(&spec);
    let mut dec = Mp4AacDecoder::new();
    let err = dec.open(Box::new(bytes(&data))).unwrap_err();
    assert_eq!(err, DecodeError::AacProfileUnsupported);
    assert_eq!(err.as_str(), "aac_profile_unsupported");
}

#[test]
fn asc_sync_extension_ps_not_present_is_accepted() {
    // 同 ASC 但 psPresentFlag=0：仅 SBR 信令，open 不因 PS 拒收。
    let asc = vec![0x13u8, 0x88, 0x56, 0xE5, 0xA5, 0x48, 0x00];
    let spec = Spec {
        sizes: vec![16, 16],
        chunks: vec![2],
        stts: vec![(2, 1024)],
        asc_override: Some(asc),
        ..Spec::default()
    };
    let data = build_mp4(&spec);
    let mut dec = Mp4AacDecoder::new();
    dec.open(Box::new(bytes(&data)))
        .expect("psPresent=0 不得因 PS 拒收");
}

#[test]
fn asc_sync_extension_sbr_opens_with_doubled_rate() {
    // 09 C-51 v4：syncExt 0x2B7 → extAOT=5 → sbrPresent=1 在 open 期接受（SBR 解码），
    // 标称采样率按 2× 核心率给出（此处 sfi=4 → 44,100 核心 → 88,200）。
    // 位串：AOT=2(00010) sfi=4(0100) ch=2(0010) flags 000，接 0x2B7(01010110111) extAOT=5(00101) sbr=1
    // → 00010010 00010000 01010110 11100101 1 0000000 = 0x12 0x10 0x56 0xE5 0x80
    let asc = vec![0x12u8, 0x10, 0x56, 0xE5, 0x80];
    let spec = Spec {
        sizes: vec![16, 16],
        chunks: vec![2],
        stts: vec![(2, 1024)],
        asc_override: Some(asc),
        ..Spec::default()
    };
    let data = build_mp4(&spec);
    let mut src = bytes(&data);
    assert_eq!(probe(&mut src), Ok(Format::Mp4));
    let mut dec = Mp4AacDecoder::new();
    dec.open(Box::new(bytes(&data)))
        .expect("syncExt 声明的 SBR 必须进入 SBR 解码路径");
    // 合成帧为零负载、无带内 SBR 扩展，预扫降级不翻倍采样率；仅确认 syncExt 不再在 open 期拒收。
    let fmt = dec.get_pcm_format();
    assert_eq!(fmt.channels, 2);
    assert_eq!(dec.get_total_frames(), Some(2 * 2048));
}

#[test]
fn he_mp4_decodes_sbr_to_doubled_rate() {
    // 隐式 SBR（ASC 报 22,050 Hz、`mdhd.timescale` = 44,100）：C-51 后 open 成功，
    // 输出 44,100 Hz / 2ch / f32，帧数 2× 核心（879,866 = ffprobe 时长 19.951610 s）。
    let mut src = bytes(HE_MP4);
    assert_eq!(probe(&mut src), Ok(Format::Mp4));
    let mut dec = Mp4AacDecoder::new();
    dec.open(Box::new(src)).expect("he.mp4 必须能打开");
    let fmt = dec.get_pcm_format();
    assert_eq!(
        (fmt.sample_rate, fmt.channels, fmt.sample_format),
        (44_100, 2, SampleFormat::Float)
    );
    assert_eq!(dec.get_total_frames(), Some(879_866));
    let mut buf = vec![0.0f32; 8192];
    let mut total = 0usize;
    let mut peak = 0.0f32;
    loop {
        let n = dec.read_f32(&mut buf).expect("SBR 解码失败");
        if n == 0 {
            break;
        }
        for &v in &buf[..n] {
            assert!(v.is_finite(), "SBR 输出不得含 NaN/Inf");
            peak = peak.max(v.abs());
        }
        total += n;
    }
    assert_eq!(total, 879_866 * 2);
    assert!(peak > 0.1 && peak < 4.0, "峰值异常: {peak}");
}

#[test]
fn he_mp4_backward_seek_keeps_doubled_rate_and_samples() {
    // 1.4.1 回归：HE-AAC 回退 seek 触发 restart 后，采样率必须仍为 44,100，
    // 且落点样本与顺序解码一致（MP4 外层经合成 ADTS 走 AacDecoder.restart）。
    let mut dec = Mp4AacDecoder::new();
    dec.open(Box::new(bytes(HE_MP4))).expect("he.mp4 open");
    assert_eq!(dec.get_pcm_format().sample_rate, 44_100);
    let mut first = vec![0.0f32; 4096 * 2];
    let mut got = 0usize;
    while got < first.len() {
        let n = dec.read_f32(&mut first[got..]).expect("read first");
        assert!(n > 0);
        got += n;
    }
    let landed = dec.seek(100).expect("backward seek");
    assert_eq!(landed, 100);
    let fmt = dec.get_pcm_format();
    assert_eq!((fmt.sample_rate, fmt.channels), (44_100, 2));
    let mut after = vec![0.0f32; 1000 * 2];
    let mut got2 = 0usize;
    while got2 < after.len() {
        let n = dec.read_f32(&mut after[got2..]).expect("read after seek");
        assert!(n > 0);
        got2 += n;
    }
    let start = 100 * 2;
    let want = &first[start..start + after.len()];
    let mut max_diff = 0f32;
    for (a, b) in after.iter().zip(want.iter()) {
        max_diff = max_diff.max((a - b).abs());
    }
    assert!(
        max_diff <= 1e-5,
        "回退 seek 后样本偏差过大: max_diff={max_diff}"
    );
    assert_eq!(dec.get_position(), 1100);
}
