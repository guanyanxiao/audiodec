//! ADTS 容器层（09 C-30 第 6 项）：帧同步、头解析、异常帧语义。
//!
//! 样本矩阵由 ffmpeg 4.4.2 从同一段 s16 PCM 编出，参数与文件名一致；
//! 畸形样本在正常样本上做定点破坏，期望行为即 C-30 第 6 项第 1–4 条。

use audiodec_core::decoders::aac::adts::{parse_header, AdtsFrames, AdtsHeader};
use audiodec_core::DecodeError;

const S_44K_192K: &[u8] = include_bytes!("data/aac/aac_44100_2_192k.aac");
const S_44K_128K: &[u8] = include_bytes!("data/aac/aac_44100_2_128k.aac");
const S_48K_256K: &[u8] = include_bytes!("data/aac/aac_48000_2_256k.aac");
const S_22K_64K: &[u8] = include_bytes!("data/aac/aac_22050_1_64k.aac");
const S_16K_32K: &[u8] = include_bytes!("data/aac/aac_16000_1_32k.aac");
const B_TRUNC: &[u8] = include_bytes!("data/aac/aac_bad_trunc.aac");
const B_MID_TRUNC: &[u8] = include_bytes!("data/aac/aac_bad_mid_trunc.aac");
const B_MID_ZERO: &[u8] = include_bytes!("data/aac/aac_bad_mid_zero.aac");
const B_GENLONG: &[u8] = include_bytes!("data/aac/aac_bad_genlong.aac");
const B_NOHDR: &[u8] = include_bytes!("data/aac/aac_bad_nohdr.aac");

/// 逐帧收集，返回 (帧数, 帧长之和, 头)。
fn scan(buf: &[u8]) -> (usize, usize, AdtsHeader) {
    let mut n = 0usize;
    let mut sum = 0usize;
    let mut first = AdtsHeader::zero();
    for (_, hdr) in AdtsFrames::new(buf).expect("起点合法") {
        if n == 0 {
            first = hdr;
        }
        n += 1;
        sum += hdr.frame_len;
    }
    (n, sum, first)
}

#[test]
fn header_fields_from_real_sample() {
    let hdr = parse_header(S_44K_192K).expect("44.1k/2ch/192k 首帧头");
    assert!(!hdr.mpeg2);
    assert!(hdr.protection_absent);
    assert_eq!(hdr.object_type, 2, "profile = LC");
    assert_eq!(hdr.sampling_index, 4);
    assert_eq!(hdr.sample_rate, 44100);
    assert_eq!(hdr.channel_config, 2);
    assert_eq!(hdr.frame_len, 517);
    assert_eq!(hdr.header_len(), 7);
    assert_eq!(hdr.payload_len(), 510);
    assert_eq!(hdr.raw_blocks, 0);
    assert_eq!(hdr.samples(), 1024);
}

#[test]
fn sample_matrix_parses_exactly() {
    struct Case {
        buf: &'static [u8],
        frames: usize,
        bytes: usize,
        rate: u32,
        channels: u8,
        first_len: usize,
    }
    let cases = [
        Case {
            buf: S_44K_192K,
            frames: 45,
            bytes: 15112,
            rate: 44100,
            channels: 2,
            first_len: 517,
        },
        Case {
            buf: S_44K_128K,
            frames: 45,
            bytes: 14112,
            rate: 44100,
            channels: 2,
            first_len: 341,
        },
        Case {
            buf: S_48K_256K,
            frames: 48,
            bytes: 17699,
            rate: 48000,
            channels: 2,
            first_len: 603,
        },
        Case {
            buf: S_22K_64K,
            frames: 23,
            bytes: 7470,
            rate: 22050,
            channels: 1,
            first_len: 360,
        },
        Case {
            buf: S_16K_32K,
            frames: 17,
            bytes: 4450,
            rate: 16000,
            channels: 1,
            first_len: 243,
        },
    ];
    for Case {
        buf,
        frames,
        bytes,
        rate,
        channels,
        first_len,
    } in cases
    {
        let (n, sum, first) = scan(buf);
        assert_eq!(n, frames, "帧数");
        assert_eq!(sum, bytes, "各帧长度之和必须等于文件字节数（无隐含填充）");
        assert_eq!(first.sample_rate, rate);
        assert_eq!(first.channel_config, channels);
        assert_eq!(first.frame_len, first_len);
    }
}

#[test]
fn frames_are_contiguous() {
    let mut expected = 0usize;
    for (at, hdr) in AdtsFrames::new(S_44K_192K).expect("起点合法") {
        assert_eq!(at, expected, "帧必须紧邻，不留间隙");
        expected += hdr.frame_len;
    }
    assert_eq!(expected, S_44K_192K.len());
}

#[test]
fn frame_truncated_inside_payload_stops_without_zero_fill() {
    // 第二帧只留 20 字节：已解出的第一帧照常，之后直接结束（C-30 第 6 项第 3 条）。
    let (n, sum, _) = scan(B_TRUNC);
    assert_eq!(n, 1);
    assert_eq!(sum, 517);
}

#[test]
fn truncation_mid_stream_keeps_earlier_frames() {
    let (n, _, _) = scan(B_MID_TRUNC);
    assert_eq!(n, 19);
}

#[test]
fn corrupted_payload_with_intact_boundaries_is_not_a_frame_error() {
    // 第 10 帧载荷清零：边界完好，容器层不得因此丢帧。
    let (n, sum, _) = scan(B_MID_ZERO);
    assert_eq!(n, 45);
    assert_eq!(sum, B_MID_ZERO.len());
}

#[test]
fn wrong_length_field_drops_one_frame_then_resyncs() {
    // 首帧长度 +16：丢该帧，按下一同步字重对齐，其余 44 帧照常（C-30 第 6 项第 2 条）。
    let (n, _, _) = scan(B_GENLONG);
    assert_eq!(n, 44);
}

#[test]
fn missing_first_sync_is_unsupported() {
    // 首帧头被删：起点没有同步字，open 阶段必须拒绝，不得先行扫描（C-30 第 6 项第 4 条）。
    assert_eq!(
        AdtsFrames::new(B_NOHDR).err(),
        Some(DecodeError::Unsupported)
    );
}

#[test]
fn rejects_bad_sync_layer_and_sampling_index() {
    // 同步字首字节不是 0xFF
    assert_eq!(
        parse_header(&[0xFE, 0xF1, 0x50, 0x80, 0x40, 0xBF, 0xFC]).err(),
        Some(DecodeError::InvalidData)
    );
    // layer 位非 00
    assert_eq!(
        parse_header(&[0xFF, 0xF3, 0x50, 0x80, 0x40, 0xBF, 0xFC]).err(),
        Some(DecodeError::InvalidData)
    );
    // 采样率索引 13（保留）
    assert_eq!(
        parse_header(&[0xFF, 0xF1, 0x74, 0x80, 0x40, 0xBF, 0xFC]).err(),
        Some(DecodeError::Unsupported)
    );
    // 帧长 0 < 头长 7
    assert_eq!(
        parse_header(&[0xFF, 0xF1, 0x50, 0x80, 0x00, 0x00, 0x00]).err(),
        Some(DecodeError::InvalidData)
    );
    // 不足 7 字节
    assert_eq!(
        parse_header(&[0xFF, 0xF1, 0x50]).err(),
        Some(DecodeError::InvalidData)
    );
}
