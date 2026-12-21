//! WAV 正向与负向用例（01 第八编：正常 / 边界 / 损坏 三类）。
//!
//! 素材全部在内存里构造，单文件远小于 1MB，不占用 bench-assets。

use std::sync::Arc;

use audiodec_core::{BytesSource, DecodeError, Decoder, PcmFormat, SampleFormat, WavDecoder};

fn fmt_pcm(tag: u16, ch: u16, rate: u32, bits: u16, align: u16) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&tag.to_le_bytes());
    v.extend_from_slice(&ch.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    let byte_rate = rate * u32::from(ch) * u32::from(bits / 8);
    v.extend_from_slice(&byte_rate.to_le_bytes());
    v.extend_from_slice(&align.to_le_bytes());
    v.extend_from_slice(&bits.to_le_bytes());
    v
}

fn fmt_ext(
    tag: u16,
    ch: u16,
    rate: u32,
    bits: u16,
    align: u16,
    valid: u16,
    guid: [u8; 16],
) -> Vec<u8> {
    let mut v = fmt_pcm(tag, ch, rate, bits, align);
    v.extend_from_slice(&22u16.to_le_bytes());
    v.extend_from_slice(&valid.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(&guid);
    v
}

fn guid_pcm() -> [u8; 16] {
    [
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B,
        0x71,
    ]
}

fn guid_float() -> [u8; 16] {
    let mut g = guid_pcm();
    g[0] = 0x03;
    g
}

fn build(riff_tag: &[u8; 4], wave_tag: &[u8; 4], chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(wave_tag);
    for (id, payload) in chunks {
        body.extend_from_slice(*id);
        body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        body.extend_from_slice(payload);
        // 奇数长度 chunk 后必须补 pad（07 2.2）。
        if payload.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(riff_tag);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn wav(fmt: Vec<u8>, data: Vec<u8>) -> Vec<u8> {
    build(b"RIFF", b"WAVE", &[(b"fmt ", fmt), (b"data", data)])
}

fn open(bytes: Vec<u8>) -> Result<WavDecoder, DecodeError> {
    let mut d = WavDecoder::new();
    d.open(Box::new(BytesSource::new(Arc::from(bytes))))?;
    Ok(d)
}

fn open_err(bytes: Vec<u8>) -> DecodeError {
    match open(bytes) {
        Ok(_) => panic!("expected error"),
        Err(err) => err,
    }
}

#[test]
fn pcm8_mono_frames_and_values() {
    let mut d = open(wav(fmt_pcm(1, 1, 8000, 8, 1), vec![0x80, 0xC0, 0x40, 0x00])).expect("open");

    assert_eq!(d.get_total_frames(), Some(4));
    assert_eq!(
        d.get_pcm_format(),
        PcmFormat {
            sample_rate: 8000,
            channels: 1,
            bits_per_sample: 8,
            valid_bits: 8,
            sample_format: SampleFormat::Int,
            channel_mask: None,
        }
    );

    let mut buf = [0i16; 4];
    assert_eq!(d.read_i16(&mut buf).expect("read"), 4);
    assert_eq!(buf, [0, 0x4000, -0x4000, -32768]);
    // 0 长度读不是 EOF 判定之外的错误，但这里先验证 EOF。
    assert_eq!(d.read_i16(&mut buf).expect("eof"), 0);
    assert_eq!(d.get_position(), 4);
}

#[test]
fn pcm16_stereo_partial_frames() {
    let data = vec![
        0x01, 0x00, 0x02, 0x00, // frame0 (1, 2)
        0x03, 0x00, 0x04, 0x00, // frame1
        0x05, 0x00, 0x06, 0x00, // frame2
    ];
    let mut d = open(wav(fmt_pcm(1, 2, 44100, 16, 4), data)).expect("open");
    assert_eq!(d.get_total_frames(), Some(3));

    let mut buf = [0i16; 4];
    assert_eq!(d.read_i16(&mut buf).expect("read"), 4);
    assert_eq!(buf, [1, 2, 3, 4]);

    let mut one = [0i16; 2];
    assert_eq!(d.read_i16(&mut one).expect("read"), 2);
    assert_eq!(one, [5, 6]);
    assert_eq!(d.read_i16(&mut one).expect("eof"), 0);
}

#[test]
fn buffer_smaller_than_frame_is_invalid_arg_and_untouched() {
    let data = vec![1, 0, 2, 0, 3, 0, 4, 0];
    let mut d = open(wav(fmt_pcm(1, 2, 48000, 16, 4), data)).expect("open");

    let mut buf = [0x7777i16; 1];
    let err = d.read_i16(&mut buf).expect_err("must reject");
    assert_eq!(err, DecodeError::InvalidArg);
    assert_eq!(buf, [0x7777]);
    assert_eq!(d.get_position(), 0);

    let mut empty: [i16; 0] = [];
    assert_eq!(
        d.read_i16(&mut empty).expect_err("empty"),
        DecodeError::InvalidArg
    );
}

#[test]
fn three_paths_are_consistent() {
    let data = vec![0x00, 0x40, 0x00, 0xC0, 0x34, 0x12, 0xCC, 0xED];
    let mut a = open(wav(fmt_pcm(1, 2, 44100, 16, 4), data.clone())).expect("open");
    let mut b = open(wav(fmt_pcm(1, 2, 44100, 16, 4), data.clone())).expect("open");
    let mut c = open(wav(fmt_pcm(1, 2, 44100, 16, 4), data)).expect("open");

    let mut v16 = [0i16; 4];
    let mut v32 = [0i32; 4];
    let mut vf = [0f32; 4];
    assert_eq!(a.read_i16(&mut v16).expect("i16"), 4);
    assert_eq!(b.read_i32(&mut v32).expect("i32"), 4);
    assert_eq!(c.read_f32(&mut vf).expect("f32"), 4);

    for i in 0..4 {
        // 02 5.4 的交叉一致性：i32 右移 16 位必须等于 i16。
        assert_eq!(v32[i] >> 16, i32::from(v16[i]));
        assert!((vf[i] * 32768.0 - f32::from(v16[i])).abs() < 1.0);
    }
}

#[test]
fn pcm24_three_bytes() {
    // 0x7FFFFF, -0x800000, 0
    let data = vec![0xFF, 0xFF, 0x7F, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00];
    let mut d = open(wav(fmt_pcm(1, 1, 48000, 24, 3), data)).expect("open");
    let mut v16 = [0i16; 3];
    assert_eq!(d.read_i16(&mut v16).expect("read"), 3);
    assert_eq!(v16, [32767, -32768, 0]);

    let mut d = open(wav(
        fmt_pcm(1, 1, 48000, 24, 3),
        vec![0xFF, 0xFF, 0x7F, 0x00, 0x00, 0x80],
    ))
    .expect("open");
    let mut v32 = [0i32; 2];
    assert_eq!(d.read_i32(&mut v32).expect("read"), 2);
    assert_eq!(v32, [0x7FFFFF00, -0x8000_0000]);
}

#[test]
fn float32_and_float64() {
    let mut data = Vec::new();
    for x in [-1.0f32, -0.5, 0.0, 0.5] {
        data.extend_from_slice(&x.to_le_bytes());
    }
    let mut d = open(wav(fmt_pcm(3, 1, 48000, 32, 4), data)).expect("open");
    let mut v = [0f32; 4];
    assert_eq!(d.read_f32(&mut v).expect("read"), 4);
    assert_eq!(v, [-1.0, -0.5, 0.0, 0.5]);
    assert_eq!(d.get_pcm_format().sample_format, SampleFormat::Float);

    let mut data = Vec::new();
    for x in [-1.0f64, 0.25] {
        data.extend_from_slice(&x.to_le_bytes());
    }
    let mut d = open(wav(fmt_pcm(3, 2, 48000, 64, 16), data)).expect("open");
    // 2 个 f64 = 1 帧立体声 = 2 个交织元素。
    let mut v = [0f32; 2];
    assert_eq!(d.read_f32(&mut v).expect("read"), 2);
    assert_eq!(v, [-1.0, 0.25]);
}

#[test]
fn float_out_of_range_saturates() {
    let mut data = Vec::new();
    data.extend_from_slice(&2.0f32.to_le_bytes());
    data.extend_from_slice(&(-2.0f32).to_le_bytes());
    let mut d = open(wav(fmt_pcm(3, 1, 48000, 32, 4), data)).expect("open");
    let mut v = [0i16; 2];
    assert_eq!(d.read_i16(&mut v).expect("read"), 2);
    assert_eq!(v, [32767, -32768]);
}

#[test]
fn extensible_pcm_and_float() {
    // 24-in-32：MSB 对齐，右移不应发生（fallback F-001）。
    let mut data = Vec::new();
    data.extend_from_slice(&0x4000_0000i32.to_le_bytes());
    data.extend_from_slice(&i32::MIN.to_le_bytes());
    let mut d = open(wav(fmt_ext(0xFFFE, 2, 96000, 32, 8, 24, guid_pcm()), data)).expect("open");
    let fmt = d.get_pcm_format();
    assert_eq!(fmt.bits_per_sample, 32);
    assert_eq!(fmt.valid_bits, 24);
    assert_eq!(fmt.channel_mask, Some(0));

    let mut v = [0f32; 2];
    assert_eq!(d.read_f32(&mut v).expect("read"), 2);
    assert!((v[0] - 0.5).abs() < 1e-6);
    assert_eq!(v[1], -1.0);

    let mut data = Vec::new();
    data.extend_from_slice(&1.0f32.to_le_bytes());
    let mut d = open(wav(
        fmt_ext(0xFFFE, 1, 48000, 32, 4, 32, guid_float()),
        data,
    ))
    .expect("open");
    assert_eq!(d.get_pcm_format().sample_format, SampleFormat::Float);
    let mut v = [0f32; 1];
    assert_eq!(d.read_f32(&mut v).expect("read"), 1);
    assert_eq!(v, [1.0]);
}

#[test]
fn skips_junk_and_list_chunks() {
    let junk = vec![0xAAu8; 5]; // 奇数长度，验证 pad 跳过
    let list = b"INFOISFT".to_vec();
    let bytes = build(
        b"RIFF",
        b"WAVE",
        &[
            (b"JUNK", junk),
            (b"fmt ", fmt_pcm(1, 1, 8000, 16, 2)),
            (b"data", vec![0x10, 0x00]),
            (b"LIST", list),
        ],
    );
    let mut d = open(bytes).expect("open");
    let mut v = [0i16; 1];
    assert_eq!(d.read_i16(&mut v).expect("read"), 1);
    assert_eq!(v, [0x10]);
}

#[test]
fn data_before_fmt_on_seekable_source() {
    let bytes = build(
        b"RIFF",
        b"WAVE",
        &[(b"data", vec![7, 0]), (b"fmt ", fmt_pcm(1, 1, 8000, 16, 2))],
    );
    let mut d = open(bytes).expect("open");
    let mut v = [0i16; 1];
    assert_eq!(d.read_i16(&mut v).expect("read"), 1);
    assert_eq!(v, [7]);
}

#[test]
fn seek_clamps_and_resets_position() {
    let data: Vec<u8> = (0..10u8)
        .flat_map(|i| (i16::from(i)).to_le_bytes())
        .collect();
    let mut d = open(wav(fmt_pcm(1, 1, 8000, 16, 2), data)).expect("open");
    assert_eq!(d.get_total_frames(), Some(10));

    assert_eq!(d.seek(4).expect("seek"), 4);
    let mut v = [0i16; 2];
    assert_eq!(d.read_i16(&mut v).expect("read"), 2);
    assert_eq!(v, [4, 5]);

    // 超过末尾钳到末尾，不报错。
    assert_eq!(d.seek(9999).expect("seek"), 10);
    assert_eq!(d.read_i16(&mut v).expect("eof"), 0);

    // 回到开头，seek 后旧缓冲不得残留（T3）。
    assert_eq!(d.seek(0).expect("seek"), 0);
    assert_eq!(d.read_i16(&mut v).expect("read"), 2);
    assert_eq!(v, [0, 1]);
}

#[test]
fn rejects_out_of_scope_and_corrupt() {
    let data = vec![0u8; 4];

    // RF64 / BW64 自 C-45 起可解；这里没有 fmt，按缺 fmt 判 InvalidData。
    // （RIFX 的块头是大端，不能拿 LE 构造器造，覆盖在 tests/wav_rifx.rs。）
    for tag in [b"RF64", b"BW64"] {
        let bytes = build(tag, b"WAVE", &[(b"data", data.clone())]);
        assert_eq!(open_err(bytes), DecodeError::InvalidData);
    }

    // RIFF 但不是 WAVE。
    let bytes = build(b"RIFF", b"AVI ", &[(b"fmt ", fmt_pcm(1, 1, 8000, 16, 2))]);
    assert_eq!(open_err(bytes), DecodeError::InvalidData);

    // ADPCM 自 C-53 起支持 MS/IMA 4-bit；缺少 wSamplesPerBlock 的残缺 fmt 仍是坏数据。
    let bytes = wav(fmt_pcm(2, 1, 8000, 4, 2), data.clone());
    assert_eq!(open_err(bytes), DecodeError::InvalidData);
    // 其余压缩 tag（如 GSM 6.10）仍在能力外。
    let bytes = wav(fmt_pcm(0x0031, 1, 8000, 8, 1), data.clone());
    assert_eq!(open_err(bytes), DecodeError::Unsupported);

    // MP3-in-WAV。
    let bytes = wav(fmt_pcm(0x0055, 1, 8000, 8, 1), data.clone());
    assert_eq!(open_err(bytes), DecodeError::Unsupported);

    // 非法位深。
    let bytes = wav(fmt_pcm(1, 1, 8000, 12, 2), data.clone());
    assert_eq!(open_err(bytes), DecodeError::Unsupported);

    // 声道数 0 与 9 都超范围。
    let bytes = wav(fmt_pcm(1, 0, 8000, 16, 2), data.clone());
    assert_eq!(open_err(bytes), DecodeError::Unsupported);
    let bytes = wav(fmt_pcm(1, 9, 8000, 16, 18), data.clone());
    assert_eq!(open_err(bytes), DecodeError::Unsupported);

    // block_align 与 channels×bytes 不一致。
    let bytes = wav(fmt_pcm(1, 2, 8000, 16, 6), data.clone());
    assert_eq!(open_err(bytes), DecodeError::InvalidData);

    // 采样率 0。
    let bytes = wav(fmt_pcm(1, 1, 0, 16, 2), data.clone());
    assert_eq!(open_err(bytes), DecodeError::InvalidData);

    // 缺 fmt。
    let bytes = build(b"RIFF", b"WAVE", &[(b"data", data.clone())]);
    assert_eq!(open_err(bytes), DecodeError::InvalidData);

    // 缺 data。
    let bytes = build(b"RIFF", b"WAVE", &[(b"fmt ", fmt_pcm(1, 1, 8000, 16, 2))]);
    assert_eq!(open_err(bytes), DecodeError::InvalidData);

    // chunk size 超出剩余字节（T17）：非 data 块仍严判。
    let mut bytes = wav(fmt_pcm(1, 1, 8000, 16, 2), data.clone());
    bytes[16..20].copy_from_slice(&0xFFFF_FF00u32.to_le_bytes()); // fmt 块 size
    assert_eq!(open_err(bytes), DecodeError::InvalidData);

    // `data` 块声明长度超出剩余字节：按文件尾钳制而不再拒绝（09 C-36，2026-12-17 裁定）。
    let mut bytes = wav(fmt_pcm(1, 1, 8000, 16, 2), data);
    let n = bytes.len();
    bytes[n - 8..n - 4].copy_from_slice(&0xFFFF_FF00u32.to_le_bytes());
    let d = open(bytes).expect("data 超长应按文件尾钳制");
    assert_eq!(d.get_total_frames(), Some(2));
}

#[test]
fn truncated_header_is_invalid_data() {
    let mut bytes = wav(fmt_pcm(1, 1, 8000, 16, 2), vec![0, 0, 0, 0]);
    bytes.truncate(20);
    assert_eq!(open_err(bytes), DecodeError::InvalidData);
}

#[test]
fn state_machine_and_close() {
    let mut d = WavDecoder::new();
    assert_eq!(d.get_state(), audiodec_core::DecoderState::Closed);
    assert_eq!(d.get_pcm_format(), PcmFormat::EMPTY);
    let mut v = [0i16; 1];
    assert_eq!(
        d.read_i16(&mut v).expect_err("closed"),
        DecodeError::NotOpen
    );

    let bytes = wav(fmt_pcm(1, 1, 8000, 16, 2), vec![1, 0]);
    d.open(Box::new(BytesSource::new(Arc::from(bytes))))
        .expect("open");
    assert_eq!(d.get_state(), audiodec_core::DecoderState::Opened);
    assert_eq!(d.close().expect("close"), ());
    assert_eq!(d.get_state(), audiodec_core::DecoderState::Closed);
    // close 幂等。
    assert_eq!(d.close().expect("close again"), ());

    // 打开失败后必须回到 Closed 且格式清空。
    let mut d = WavDecoder::new();
    d.open(Box::new(BytesSource::new(Arc::from(vec![0u8; 16]))))
        .expect_err("must reject");
    assert_eq!(d.get_state(), audiodec_core::DecoderState::Closed);
    assert_eq!(d.get_pcm_format(), PcmFormat::EMPTY);
}
