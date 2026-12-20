//! WAV 的 RF64/BW64（超 4GB 容器）用例（09 C-45）。
//!
//! RF64 的判据与 RIFF 相同：同内容 RIFF 与 RF64 解出同一串 PCM；
//! 另外三条是 RF64 独有的坑：`data` 长度写成 0xFFFFFFFF 时须取 `ds64`、
//! `ds64` 缺失时按文件尾钳制（C-36）、`ds64` 形状不合法必须拒绝。

use std::sync::Arc;

use audiodec_core::{probe, BytesSource, DecodeError, Decoder, Format, WavDecoder};

fn fmt_pcm(ch: u16, rate: u32, bits: u16) -> Vec<u8> {
    let mut v = Vec::new();
    let align = ch * (bits / 8);
    let byte_rate = rate * u32::from(align);
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&ch.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&byte_rate.to_le_bytes());
    v.extend_from_slice(&align.to_le_bytes());
    v.extend_from_slice(&bits.to_le_bytes());
    v
}

fn chunk(id: &[u8; 4], payload: &[u8], size_field: Option<u32>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(id);
    let size = size_field.unwrap_or(payload.len() as u32);
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
    out
}

/// `ds64` 负载：riffSize(8) dataSize(8) sampleCount(8) tableLen(4)。
fn ds64_payload(riff_size: u64, data_size: u64, table_len: u32) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&riff_size.to_le_bytes());
    v.extend_from_slice(&data_size.to_le_bytes());
    v.extend_from_slice(&0u64.to_le_bytes());
    v.extend_from_slice(&table_len.to_le_bytes());
    v
}

/// 造 RF64 文件；`magic` 取 `RF64` 或 `BW64`。
fn rf64(magic: &[u8; 4], ds64: Option<Vec<u8>>, fmt: Vec<u8>, data: Vec<u8>) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(b"WAVE");
    if let Some(d) = ds64 {
        body.extend_from_slice(&chunk(b"ds64", &d, None));
    }
    body.extend_from_slice(&chunk(b"fmt ", &fmt, None));
    body.extend_from_slice(&chunk(b"data", &data, Some(u32::MAX)));
    let mut out = Vec::new();
    out.extend_from_slice(magic);
    out.extend_from_slice(&u32::MAX.to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn open(bytes: Vec<u8>) -> Result<WavDecoder, DecodeError> {
    let mut d = WavDecoder::new();
    d.open(Box::new(BytesSource::new(Arc::from(bytes))))?;
    Ok(d)
}

fn samples(values: &[i16]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn pcm16_bytes(values: &[i16]) -> Vec<u8> {
    let mut d = open(rf64(
        b"RF64",
        Some(ds64_payload(0, (values.len() * 2) as u64, 0)),
        fmt_pcm(2, 8000, 16),
        samples(values),
    ))
    .expect("open");
    let mut buf = vec![0i16; values.len()];
    let n = d.read_i16(&mut buf).expect("read");
    assert_eq!(n, values.len());
    buf.iter().flat_map(|v| v.to_le_bytes()).collect()
}

#[test]
fn rf64_pcm16_matches_riff_pcm() {
    let values: [i16; 8] = [0, 1, -1, 32767, -32768, 1234, -4321, 999];
    assert_eq!(pcm16_bytes(&values), samples(&values));
}

#[test]
fn bw64_is_accepted_as_wav() {
    let mut d = open(rf64(
        b"BW64",
        Some(ds64_payload(0, 4, 0)),
        fmt_pcm(1, 8000, 16),
        samples(&[7, -7]),
    ))
    .expect("open");
    let mut buf = [0i16; 2];
    assert_eq!(d.read_i16(&mut buf).expect("read"), 2);
    assert_eq!(buf, [7, -7]);
}

#[test]
fn probe_recognizes_rf64_and_bw64() {
    for magic in [b"RF64", b"BW64"] {
        let bytes = rf64(
            magic,
            Some(ds64_payload(0, 4, 0)),
            fmt_pcm(1, 8000, 16),
            samples(&[1, 2]),
        );
        let mut src = BytesSource::new(Arc::from(bytes));
        assert_eq!(probe(&mut src).expect("probe"), Format::Wav);
    }
}

#[test]
fn ds64_absent_falls_back_to_file_tail() {
    // 无 ds64 且 data 长度写 0xFFFFFFFF：按 C-36 钳制到文件尾，不得当成 4GB。
    let bytes = rf64(b"RF64", None, fmt_pcm(1, 8000, 16), samples(&[3, -3, 5]));
    let mut d = open(bytes).expect("open");
    let mut buf = [0i16; 4];
    assert_eq!(d.read_i16(&mut buf).expect("read"), 3);
    assert_eq!(buf.get(..3), Some(&[3, -3, 5][..]));
}

#[test]
fn ds64_beyond_file_is_clamped() {
    // ds64 声称 5GB（模拟真超 4GB 录音被截断），实际只有 4 字节：仍按文件尾钳制。
    let bytes = rf64(
        b"RF64",
        Some(ds64_payload(5 << 30, 5 << 30, 0)),
        fmt_pcm(1, 8000, 16),
        samples(&[11, -11]),
    );
    let mut d = open(bytes).expect("open");
    let mut buf = [0i16; 4];
    assert_eq!(d.read_i16(&mut buf).expect("read"), 2);
    assert_eq!(buf.get(..2), Some(&[11, -11][..]));
}

#[test]
fn malformed_ds64_rejected() {
    // 块太短（<28 字节）。
    let short = rf64(
        b"RF64",
        Some(ds64_payload(0, 4, 0)[..24].to_vec()),
        fmt_pcm(1, 8000, 16),
        samples(&[1, 2]),
    );
    assert_eq!(open(short).err(), Some(DecodeError::InvalidData));

    // 表项数超上限。
    let many = rf64(
        b"RF64",
        Some(ds64_payload(0, 4, 64)),
        fmt_pcm(1, 8000, 16),
        samples(&[1, 2]),
    );
    assert_eq!(open(many).err(), Some(DecodeError::LimitExceeded));

    // ds64 出现在非 RF64 文件里：不合规范，拒绝。
    let mut body = Vec::new();
    body.extend_from_slice(b"WAVE");
    body.extend_from_slice(&chunk(b"ds64", &ds64_payload(0, 4, 0), None));
    body.extend_from_slice(&chunk(b"fmt ", &fmt_pcm(1, 8000, 16), None));
    body.extend_from_slice(&chunk(b"data", &samples(&[1, 2]), None));
    let mut riff = Vec::new();
    riff.extend_from_slice(b"RIFF");
    riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
    riff.extend_from_slice(&body);
    assert_eq!(open(riff).err(), Some(DecodeError::InvalidData));
}
