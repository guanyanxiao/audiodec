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

// ---- S3 前半：位读取与 ics_info ----

use audiodec_core::decoders::aac::adts::AdtsFrames as Frames;
use audiodec_core::decoders::aac::bits::BitReader;
use audiodec_core::decoders::aac::ics::{parse_head, ElementId};

#[test]
fn bit_reader_is_msb_first() {
    let data = [0xF1, 0x50]; // 1111 0001 0101 0000
    let mut br = BitReader::new(&data);
    assert_eq!(br.read(4).unwrap(), 0b1111);
    assert_eq!(br.read(4).unwrap(), 0b0001);
    assert_eq!(br.read(4).unwrap(), 0b0101);
    assert_eq!(br.read(4).unwrap(), 0b0000);
    assert_eq!(br.bits_left(), 0);
    assert_eq!(br.read(1), Err(DecodeError::InvalidData));
}

#[test]
fn bit_reader_handles_full_byte_and_word_reads() {
    // 字节对齐时一次读 8 / 16 位必须正确（掩码不能按 u8 计算）
    let data = [0xAB, 0xCD, 0xEF];
    let mut br = BitReader::new(&data);
    assert_eq!(br.read(8).unwrap(), 0xAB);
    assert_eq!(br.read(16).unwrap(), 0xCDEF);
    assert_eq!(br.bits_left(), 0);
}

#[test]
fn bit_reader_crosses_byte_boundary() {
    let data = [0b1010_1100, 0b0011_0101];
    let mut br = BitReader::new(&data);
    assert_eq!(br.read(3).unwrap(), 0b101);
    assert_eq!(br.read(7).unwrap(), 0b0110_000);
    assert_eq!(br.read(6).unwrap(), 0b110101);
    assert_eq!(br.bits_read(), 16);
}

/// 逐帧解第一个元素头，返回 (总帧数, 各元素类型计数, 最大 max_sfb)。
fn scan_heads(buf: &[u8]) -> (usize, [usize; 8], u8) {
    let mut total = 0usize;
    let mut kinds = [0usize; 8];
    let mut max_sfb = 0u8;
    for (at, hdr) in Frames::new(buf).expect("起点合法") {
        let payload = &buf[at + hdr.header_len()..at + hdr.frame_len];
        let head = parse_head(payload).expect("首个元素头必须可解");
        kinds[head.id as usize] += 1;
        if let Some(ics) = head.ics {
            max_sfb = max_sfb.max(ics.max_sfb);
        }
        total += 1;
    }
    (total, kinds, max_sfb)
}

#[test]
fn every_frame_head_parses() {
    // 元素 ID 顺序：SCE CPE CCE LFE DSE PCE FIL END
    for (name, buf, expect_id, frames) in [
        ("44.1k/2ch/192k", S_44K_192K, ElementId::Cpe, 45usize),
        ("44.1k/2ch/128k", S_44K_128K, ElementId::Cpe, 45),
        ("48k/2ch/256k", S_48K_256K, ElementId::Cpe, 48),
        ("22.05k/1ch/64k", S_22K_64K, ElementId::Sce, 23),
        ("16k/1ch/32k", S_16K_32K, ElementId::Sce, 17),
    ] {
        let (total, kinds, max_sfb) = scan_heads(buf);
        assert_eq!(total, frames, "{name} 帧数");
        assert!(
            kinds[expect_id as usize]
                + kinds[ElementId::Fil as usize]
                + kinds[ElementId::End as usize]
                == total,
            "{name} 只应有 {:?}/FIL/END，实际 {kinds:?}",
            expect_id
        );
        assert!(kinds[ElementId::Fil as usize] <= 2, "{name} FIL 过多");
        // 44.1k 长窗 sfb 上限 49、八短窗上限 12；给到 51 的上界只用于抓明显越界
        assert!(max_sfb <= 51, "{name} max_sfb = {max_sfb} 越界");
    }
}

#[test]
fn ms_mask_reserved_value_is_rejected() {
    // 05 T45：CPE + common_window + ics_info(max_sfb=5) + ms_mask_present = 11b
    assert_eq!(
        parse_head(&[0x21, 0x01, 0x58]).err(),
        Some(DecodeError::Unsupported)
    );
    // 同一构造把 ms_mask_present 改成 01b：必须正常解出
    let head = parse_head(&[0x21, 0x01, 0x48]).expect("ms_mask_present = 1");
    assert!(head.common_window);
    assert_eq!(head.ms_mask_present, 1);
    assert_eq!(head.ics.expect("ics").max_sfb, 5);
}

#[test]
fn first_frame_is_encoder_fill_element() {
    // ffmpeg 在第一帧塞了带 "Lavc" 串的 FIL，正好用来验证切帧与位序对齐
    let buf = S_44K_192K;
    let (at, hdr) = Frames::new(buf).unwrap().next().unwrap();
    let payload = &buf[at + hdr.header_len()..at + hdr.frame_len];
    let head = parse_head(payload).expect("首个元素头");
    assert_eq!(head.id, ElementId::Fil);
    assert_eq!(head.ics, None);
    assert!(
        payload.windows(4).any(|w| w == b"Lavc"),
        "FIL 里应带编码器串"
    );
}

#[test]
fn first_audio_frame_is_long_window_with_common_window() {
    let buf = S_44K_192K;
    let (at, hdr) = Frames::new(buf).unwrap().nth(1).unwrap();
    let payload = &buf[at + hdr.header_len()..at + hdr.frame_len];
    let head = parse_head(payload).expect("首个元素头");
    assert_eq!(head.id, ElementId::Cpe);
    let ics = head.ics.expect("CPE 必须带 ics_info");
    assert!(head.common_window, "stereo 元素应带 common_window");
    assert!(head.ms_mask_present <= 3);
    // 窗序列由编码器逐帧决定，这里只校验数值域：长窗 max_sfb ≤ 51、八短窗 ≤ 15
    let upper = if ics.is_short() { 15 } else { 51 };
    assert!(
        ics.max_sfb > 0 && ics.max_sfb <= upper,
        "max_sfb = {}",
        ics.max_sfb
    );
}
