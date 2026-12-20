//! WAV 的 RIFX（大端 WAVE）用例（09 C-44）。
//!
//! 判据不是"能打开"，而是**同内容 RIFF 与 RIFX 解出同一串 PCM**：
//! `run_rifx.sh` 另用 ffmpeg 解 RIFX 作外部参照，三份一致才算过。

use std::sync::Arc;

use audiodec_core::{probe, BytesSource, DecodeError, Decoder, Format, SampleFormat, WavDecoder};

/// 大端构造：`be = true` 时块头与 fmt 字段按大端写。
fn fmt_pcm(tag: u16, ch: u16, rate: u32, bits: u16, align: u16, be: bool) -> Vec<u8> {
    let mut v = Vec::new();
    let byte_rate = rate * u32::from(ch) * u32::from(bits / 8);
    let put16 = |v: &mut Vec<u8>, x: u16| {
        if be {
            v.extend_from_slice(&x.to_be_bytes());
        } else {
            v.extend_from_slice(&x.to_le_bytes());
        }
    };
    let put32 = |v: &mut Vec<u8>, x: u32| {
        if be {
            v.extend_from_slice(&x.to_be_bytes());
        } else {
            v.extend_from_slice(&x.to_le_bytes());
        }
    };
    put16(&mut v, tag);
    put16(&mut v, ch);
    put32(&mut v, rate);
    put32(&mut v, byte_rate);
    put16(&mut v, align);
    put16(&mut v, bits);
    v
}

fn wav(tag: &[u8; 4], fmt: Vec<u8>, data: Vec<u8>, be: bool) -> Vec<u8> {
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(b"WAVE");
    for (id, payload) in [(b"fmt ", &fmt), (b"data", &data)] {
        body.extend_from_slice(id);
        if be {
            body.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        } else {
            body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        }
        body.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(tag);
    if be {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    } else {
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    }
    out.extend_from_slice(&body);
    out
}

fn open(bytes: Vec<u8>) -> Result<WavDecoder, DecodeError> {
    let mut d = WavDecoder::new();
    d.open(Box::new(BytesSource::new(Arc::from(bytes))))?;
    Ok(d)
}

/// 同一组样本值的 LE / BE 字节布局。
fn samples_le(values: &[i16]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn samples_be(values: &[i16]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

#[test]
fn rifx_pcm16_matches_riff_pcm() {
    let values: [i16; 8] = [0, 1, -1, 32767, -32768, 1234, -4321, 999];
    let riff = wav(
        b"RIFF",
        fmt_pcm(1, 2, 44100, 16, 4, false),
        samples_le(&values),
        false,
    );
    let rifx = wav(
        b"RIFX",
        fmt_pcm(1, 2, 44100, 16, 4, true),
        samples_be(&values),
        true,
    );

    let mut a = open(riff).expect("riff");
    let mut b = open(rifx).expect("rifx");
    assert_eq!(a.get_pcm_format(), b.get_pcm_format());
    assert_eq!(b.get_pcm_format().sample_rate, 44100);
    assert_eq!(b.get_total_frames(), Some(4));

    let mut ba = [0i16; 8];
    let mut bb = [0i16; 8];
    assert_eq!(a.read_i16(&mut ba).expect("read a"), 8);
    assert_eq!(b.read_i16(&mut bb).expect("read b"), 8);
    assert_eq!(ba, bb);
    assert_eq!(bb, values);
}

#[test]
fn rifx_8bit_and_seek() {
    // 8-bit 是无符号偏移量，没有字节序问题。
    let data = vec![0x80u8, 0x00, 0xFF, 0x40];
    let mut d =
        open(wav(b"RIFX", fmt_pcm(1, 1, 8000, 8, 1, true), data, true)).expect("rifx 8 bit");
    assert_eq!(d.get_total_frames(), Some(4));

    let mut buf = [0i16; 4];
    assert_eq!(d.read_i16(&mut buf).expect("read"), 4);
    // 0x40 是 8-bit 无符号量，去掉 128 中心后落到负半轴（-64 → -16384）。
    assert_eq!(buf, [0, -32768, 32512, -16384]);

    assert_eq!(d.seek(2).expect("seek"), 2);
    let mut two = [0i16; 2];
    assert_eq!(d.read_i16(&mut two).expect("read"), 2);
    assert_eq!(two, [32512, -16384]);
}

#[test]
fn rifx_float32_stereo() {
    // 32-bit 浮点在大端下同样换字节序，值不变。
    let vals: [f32; 4] = [0.5, -0.25, 1.0, -1.0];
    let data: Vec<u8> = vals
        .iter()
        .flat_map(|v| v.to_bits().to_be_bytes())
        .collect();
    let mut d =
        open(wav(b"RIFX", fmt_pcm(3, 2, 48000, 32, 8, true), data, true)).expect("rifx f32");
    assert_eq!(d.get_pcm_format().sample_format, SampleFormat::Float);
    let mut buf = [0f32; 4];
    assert_eq!(d.read_f32(&mut buf).expect("read"), 4);
    assert_eq!(buf, vals);
}

#[test]
fn probe_recognizes_rifx_as_wav() {
    let bytes = wav(
        b"RIFX",
        fmt_pcm(1, 1, 8000, 16, 2, true),
        samples_be(&[1, 2]),
        true,
    );
    let mut src = BytesSource::new(Arc::from(bytes));
    assert_eq!(probe(&mut src).expect("probe"), Format::Wav);
}

#[test]
fn rifx_extensible_and_bad_size_rejected() {
    // EXTENSIBLE 在 RIFX 下没有可对拍的真实样本，明确拒绝而不是猜（C-44）。
    let mut fmt = fmt_pcm(0xFFFE, 1, 8000, 16, 2, true);
    fmt.extend_from_slice(&22u16.to_be_bytes());
    fmt.extend_from_slice(&16u16.to_be_bytes());
    fmt.extend_from_slice(&0u32.to_be_bytes());
    fmt.extend_from_slice(&[
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B,
        0x71,
    ]);
    let e = match open(wav(b"RIFX", fmt, vec![0u8; 4], true)) {
        Ok(_) => panic!("RIFX EXTENSIBLE 必须拒绝"),
        Err(e) => e,
    };
    assert_eq!(e, DecodeError::Unsupported);

    // 非 data 块的 size 按大端解析且不得超实际剩余（T17）；`data` 超长走 C-36 钳制。
    let mut bytes = wav(
        b"RIFX",
        fmt_pcm(1, 1, 8000, 16, 2, true),
        samples_be(&[1, 2]),
        true,
    );
    bytes[16..20].copy_from_slice(&0x0000_7FFFu32.to_be_bytes());
    let e = match open(bytes) {
        Ok(_) => panic!("fmt 块 size 超出文件必须拒绝"),
        Err(e) => e,
    };
    assert_eq!(e, DecodeError::InvalidData);
}
