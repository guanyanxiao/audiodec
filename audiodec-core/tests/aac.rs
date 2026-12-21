//! ADTS 容器层（09 C-30 第 6 项）：帧同步、头解析、异常帧语义。
//!
//! 样本矩阵由 ffmpeg 4.4.2 从同一段 s16 PCM 编出，参数与文件名一致；
//! 畸形样本在正常样本上做定点破坏，期望行为即 C-30 第 6 项第 1–4 条。

use audiodec_core::decoders::aac::adts::{parse_header, AdtsFrames, AdtsHeader};
use audiodec_core::{probe, AudioSource, BytesSource, DecodeError, Format};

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
fn lead_in_garbage_is_skipped_and_reported() {
    // 首帧头被删（只剩 payload）：跳过 510 字节前导垃圾，从第 2 帧起解（C-30 第 6 项第 4 条，
    // 2026-12-17 裁定 B）。跳过量必须可查，不许静默跳过。
    let frames = AdtsFrames::new(B_NOHDR).expect("前导垃圾应可跳过");
    assert_eq!(
        frames.lead_in_skipped(),
        510,
        "首帧头的 7 字节也要算进跳过量之前"
    );
    let mut n = 0usize;
    let mut sum = 0usize;
    for (_, hdr) in frames {
        n += 1;
        sum += hdr.frame_len;
    }
    assert_eq!(n, 44, "首帧丢失后应剩 44 帧");
    assert_eq!(sum, B_NOHDR.len() - 510);
}

#[test]
fn lead_in_zeroed_header_is_accepted_with_two_frame_check() {
    // 「首帧头 7 字节清零、后面 44 帧完好」：参考 7.1 由 libavformat 探测层拒绝，
    // 本仓按裁定 B 接受并解 44 帧（差异登记见 05 T87/T88）。
    let mut broken = S_44K_192K.to_vec();
    broken[..7].fill(0);
    let frames = AdtsFrames::new(&broken).expect("清零头应可跳过");
    assert_eq!(frames.lead_in_skipped(), 517);
    assert_eq!(frames.count(), 44);
}

#[test]
fn lead_in_junk_before_intact_stream_is_skipped() {
    // 前面塞 64 字节私有标记（参考 7.1 实测同样解出全部 45 帧）。
    let mut junk = vec![0x5A; 64];
    junk.extend_from_slice(S_44K_192K);
    let mut frames = AdtsFrames::new(&junk).expect("前导标记应可跳过");
    assert_eq!(frames.lead_in_skipped(), 64);
    let (at, _) = frames.next().expect("第一帧");
    assert_eq!(at, 64, "帧起点必须落在跳过量之后");
    assert_eq!(frames.count() + 1, 45);
}

#[test]
fn lead_in_scan_limit_is_64k() {
    const LEAD: usize = 64 * 1024;
    // 阈值内（64 KiB - 1）仍可跳过并完整解码。
    let mut just = vec![0u8; LEAD - 1];
    just.extend_from_slice(S_44K_192K);
    let frames = AdtsFrames::new(&just).expect("64 KiB - 1 前导应可跳过");
    assert_eq!(frames.lead_in_skipped(), LEAD - 1);
    assert_eq!(frames.count(), 45);

    // 恰好在 64 KiB 外：不越界扫描，判 NotAac（09 C-30 第 10 项 / C-55 裁定 6）。
    let mut over = vec![0u8; LEAD];
    over.extend_from_slice(S_44K_192K);
    assert_eq!(AdtsFrames::new(&over).err(), Some(DecodeError::NotAac));
    let mut dec = AacDecoder::new();
    assert_eq!(
        dec.open(Box::new(BytesSource::new(std::sync::Arc::from(over))))
            .err(),
        Some(DecodeError::NotAac)
    );
}

#[test]
fn garbage_without_sync_is_not_aac() {
    // 整条流没有任何同步字：这是「不是 AAC」，不是「窗口不够」（错误类型必须可区分）。
    let junk = vec![0x5Au8; 4096];
    assert_eq!(AdtsFrames::new(&junk).err(), Some(DecodeError::NotAac));
    assert_eq!(AdtsFrames::new(&[]).err(), Some(DecodeError::NotAac));
}

#[test]
fn sync_without_self_consistent_head_is_header_not_found() {
    // 有同步字、但按其帧长跳不到下一帧头也不在流尾：判「窗口内没找到合法头」，
    // 这是可恢复错误，上层可提示用户文件可能损坏。
    let mut buf = vec![0u8; 32];
    buf.extend_from_slice(&S_44K_192K[..517]); // 完整首帧，但被前置垃圾顶到 32 之后
    buf.truncate(32 + 200); // 首帧被截断，跳不到第二帧头
    assert_eq!(
        AdtsFrames::new(&buf).err(),
        Some(DecodeError::HeaderNotFound)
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
use audiodec_core::decoders::aac::frame::{self, FrameDecoder};
use audiodec_core::decoders::aac::huffman::{decode_sf_symbol, decode_spectral, sf_codeword};
use audiodec_core::decoders::aac::ics::{
    parse_block, parse_element, parse_head, ElementHead, ElementId,
};
use audiodec_core::decoders::aac::ics::{
    parse_section_data, BandCodebooks, IcsInfo, WindowSequence, MAX_GROUPS,
};
use audiodec_core::decoders::aac::imdct::imdct;
use audiodec_core::decoders::aac::pns::{substitute, PnsState};
use audiodec_core::decoders::aac::scf::{parse_scalefactors, ScaleFactors};
use audiodec_core::decoders::aac::scf::{INTENSITY_HCB, INTENSITY_HCB2, NOISE_HCB};
use audiodec_core::decoders::aac::sfb;
use audiodec_core::decoders::aac::stereo::{apply_intensity, apply_ms};
use audiodec_core::decoders::aac::tns::{
    apply, reflection_coef, TnsFilter, TnsInfo, MAX_TNS_FILTERS,
};
use audiodec_core::decoders::aac::window;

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
    // 跨字节：0 + 1100 + 00
    assert_eq!(br.read(7).unwrap(), 0b0011_0000);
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
        let head = parse_head(payload, hdr.sampling_index).expect("首个元素头必须可解");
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
        parse_head(&[0x21, 0x01, 0x58], 4).err(),
        Some(DecodeError::Unsupported)
    );
    // 把 ms_mask_present 改成 01b：ms_mask 通过，但其后没有 global_gain/section_data，
    // 必须报错（不允许"头对了就当整帧解完"）
    assert_eq!(
        parse_head(&[0x21, 0x01, 0x48], 4).err(),
        Some(DecodeError::InvalidData)
    );
}

#[test]
fn first_frame_is_encoder_fill_element() {
    // ffmpeg 在第一帧塞了带 "Lavc" 串的 FIL，正好用来验证切帧与位序对齐
    let buf = S_44K_192K;
    let (at, hdr) = Frames::new(buf).unwrap().next().unwrap();
    let payload = &buf[at + hdr.header_len()..at + hdr.frame_len];
    let head = parse_head(payload, hdr.sampling_index).expect("首个元素头");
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
    let head = parse_head(payload, hdr.sampling_index).expect("首个元素头");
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

// ---- 比例因子带表与 section_data ----

#[test]
fn sfb_tables_are_well_formed() {
    for index in 0..13u8 {
        for short in [false, true] {
            let table = sfb::offsets(index, short).expect("13 个索引都必须有表");
            let last = if short { 128 } else { 1024 };
            assert_eq!(
                table.first().copied(),
                Some(0),
                "index {index} short {short} 起点"
            );
            assert_eq!(
                table.last().copied(),
                Some(last),
                "index {index} short {short} 终点"
            );
            for pair in table.windows(2) {
                assert!(
                    pair[1] > pair[0],
                    "index {index} short {short} 必须严格递增"
                );
            }
        }
    }
    // 44.1k/48k：长窗 49 带、短窗 14 带
    assert_eq!(sfb::num_swb(4, false), Some(49));
    assert_eq!(sfb::num_swb(4, true), Some(14));
    assert_eq!(sfb::offsets(13, false), None, "越界索引必须返回 None");
}

#[test]
fn section_data_rejects_zero_length() {
    let num_swb = sfb::num_swb(4, false).expect("44.1k 长窗表");
    // 一段 (cb=1, len=5)：0001 00101 → 0x12 0x80，正好覆盖 max_sfb=5
    let mut ok = BitReader::new(&[0x12, 0x80]);
    assert!(sections(&mut ok, 5, num_swb, 1, false).is_ok());
    // 同样字节但要求覆盖 6 带：第二段 len 为 0，必须判错（05 T39）
    let mut bad = BitReader::new(&[0x12, 0x80]);
    assert_eq!(
        sections(&mut bad, 6, num_swb, 1, false).err(),
        Some(DecodeError::InvalidData)
    );
    // 段长超出 max_sfb 必须判错（09 C-32 分歧 D1：FDK 宽松接受，本仓取严格侧）：0001 00110 (len=6) → 0x13 0x00
    let mut over = BitReader::new(&[0x13, 0x00]);
    assert_eq!(
        sections(&mut over, 5, num_swb, 1, false).err(),
        Some(DecodeError::InvalidData)
    );
    // 码本 12 是保留值（05 T39 同源）：1100 → 0xC0
    let mut reserved = BitReader::new(&[0xC0, 0x00]);
    assert_eq!(
        sections(&mut reserved, 5, num_swb, 1, false).err(),
        Some(DecodeError::InvalidData)
    );
    // max_sfb 超过该采样率的带数
    assert_eq!(
        sections(&mut BitReader::new(&[0x12, 0x80]), 50, num_swb, 1, false).err(),
        Some(DecodeError::InvalidData)
    );
}

fn sections(
    br: &mut BitReader<'_>,
    max_sfb: u8,
    num_swb: usize,
    groups: usize,
    short: bool,
) -> Result<(), DecodeError> {
    parse_section_data(br, max_sfb, num_swb, groups, short).map(|_| ())
}

#[test]
fn section_data_covers_every_band_once() {
    // max_sfb=6：两段 (cb=5,len=4) + (cb=14,len=2)，段长是 5 位
    // 0101 00100 1110 00010 → 0x52 0x70 0x80
    let mut br = BitReader::new(&[0x52, 0x70, 0x80]);
    let cb = parse_section_data(&mut br, 6, 49, 1, false).expect("合法分段");
    assert_eq!(&cb[0][..6], &[5, 5, 5, 5, 14, 14]);
}

#[test]
fn section_length_escape_accumulates() {
    // 长窗：max_sfb=40，一段 (cb=1, len=31+9) 用 escape 表示
    // 0001 11111 01001 → 0x1F 0xA4
    let mut br = BitReader::new(&[0x1F, 0xA4]);
    let cb = parse_section_data(&mut br, 40, 49, 1, false).expect("escape 段长");
    assert!(cb[0][..40].iter().all(|&v| v == 1));
}

#[test]
fn short_window_parses_sections_per_group() {
    // 两组、max_sfb=2、段长 3 位：组0 (cb=7,len=2)、组1 (cb=9,len=2)
    // 0111 010 1001 010 → 0x75 0x28
    let mut br = BitReader::new(&[0x75, 0x28]);
    let cb = parse_section_data(&mut br, 2, 14, 2, true).expect("两组各一段");
    assert_eq!(&cb[0][..2], &[7, 7]);
    assert_eq!(&cb[1][..2], &[9, 9]);
}

#[test]
fn real_frames_have_valid_sections() {
    for (name, buf) in [
        ("44.1k/2ch/192k", S_44K_192K),
        ("44.1k/2ch/128k", S_44K_128K),
        ("48k/2ch/256k", S_48K_256K),
        ("22.05k/1ch/64k", S_22K_64K),
        ("16k/1ch/32k", S_16K_32K),
    ] {
        let mut bands_total = 0usize;
        for (at, hdr) in Frames::new(buf).expect("起点合法") {
            let payload = &buf[at + hdr.header_len()..at + hdr.frame_len];
            let head = parse_head(payload, hdr.sampling_index).expect("元素头");
            let ics = match head.ics {
                Some(ics) => ics,
                None => continue, // FIL/END
            };
            let cb = head.sections.expect("必须解出 section_data");
            let max = usize::from(ics.max_sfb);
            let groups = ics.window_groups();
            // 05 T39 的直接体现：每段非空、每组合计正好 max_sfb，不会留下未写入的带
            for group in cb.iter().take(groups) {
                for value in group.iter().take(max) {
                    assert!(*value != 12, "{name} 码本 12 是保留值");
                }
            }
            bands_total += max * groups;
        }
        assert!(bands_total > 0, "{name} 应至少解出一个带");
    }
}

#[test]
fn fill_element_zero_escape_count_is_rejected() {
    // fuzz 实测（2026-12-17）：fill_element 的 8 位扩展计数取 0 时，
    // `count += esc - 1` 会下溢 panic；规范上 0 也不成立，必须显式判错。
    let mut bits = BitWriter::new();
    bits.write(6, 3); // ID_FIL
    bits.write(15, 4); // 计数 15 → 走扩展
    bits.write(0, 8); // 扩展计数 0（非法）
    let buf = bits.finish();
    let mut br = BitReader::new(&buf);
    assert_eq!(
        parse_element(&mut br, 4).err(),
        Some(DecodeError::InvalidData)
    );
}

#[test]
fn reserved_codebook_12_is_rejected_not_silently_skipped() {
    // 09 C-34：规范里 12 是保留码本，出现即码流错；不许像强度立体声那样"当空带写 0"。
    let ics = IcsInfo {
        window_sequence: WindowSequence::OnlyLong,
        window_shape: false,
        max_sfb: 1,
        scale_factor_grouping: 0,
    };
    let mut cb: BandCodebooks = [[0u8; sfb::MAX_SFB_LONG]; MAX_GROUPS];
    cb[0][0] = 12;
    let scf = ScaleFactors {
        sfo: [[0i16; sfb::MAX_SFB_LONG]; MAX_GROUPS],
    };
    let bytes = [0u8; 16];
    let mut br = BitReader::new(&bytes);
    assert_eq!(
        audiodec_core::decoders::aac::spec::decode_spectrum(&mut br, &ics, &cb, &scf, 4, None)
            .err(),
        Some(DecodeError::InvalidData)
    );
}

#[test]
fn scalefactor_codebook_roundtrip() {
    // 121 个码字逐一自编码再自解码，确保表与解码器互不矛盾
    for symbol in 0..=120u8 {
        let (code, len) = sf_codeword(symbol).expect("每个符号都应有码字");
        let mut bits = BitWriter::new();
        bits.write(code, len);
        let buf = bits.finish();
        let mut br = BitReader::new(&buf);
        assert_eq!(decode_sf_symbol(&mut br), Ok(symbol), "符号 {symbol}");
        assert_eq!(br.bits_read(), usize::from(len), "符号 {symbol} 码长");
    }
}

#[test]
fn scalefactor_zero_delta_keeps_gain_minus_100() {
    // global_gain=100，唯一一带 delta=0（符号 60）→ 增益 100，sfo=0
    let (code, len) = sf_codeword(60).expect("符号 60");
    let mut bits = BitWriter::new();
    bits.write(code, len);
    let buf = bits.finish();
    let ics = IcsInfo {
        window_sequence: WindowSequence::OnlyLong,
        window_shape: false,
        max_sfb: 1,
        scale_factor_grouping: 0,
    };
    let mut cb: BandCodebooks = [[0u8; sfb::MAX_SFB_LONG]; MAX_GROUPS];
    cb[0][0] = 11;
    let mut br = BitReader::new(&buf);
    let scf = parse_scalefactors(&mut br, &ics, &cb, 100).expect("合法比例因子");
    assert_eq!(scf.sfo[0][0], 0);
}

#[test]
fn scalefactor_out_of_range_rejected() {
    // global_gain=255 再加最小正 delta 也会越界（05 T42）
    let (code, len) = sf_codeword(120).expect("符号 120");
    let mut bits = BitWriter::new();
    bits.write(code, len);
    let buf = bits.finish();
    let ics = IcsInfo {
        window_sequence: WindowSequence::OnlyLong,
        window_shape: false,
        max_sfb: 1,
        scale_factor_grouping: 0,
    };
    let mut cb: BandCodebooks = [[0u8; sfb::MAX_SFB_LONG]; MAX_GROUPS];
    cb[0][0] = 11;
    let mut br = BitReader::new(&buf);
    assert_eq!(
        parse_scalefactors(&mut br, &ics, &cb, 255).err(),
        Some(DecodeError::InvalidData)
    );
}

#[test]
fn real_frames_scalefactors_in_range() {
    for (name, buf) in [
        ("44.1k/2ch/192k", S_44K_192K),
        ("44.1k/2ch/128k", S_44K_128K),
        ("48k/2ch/256k", S_48K_256K),
        ("22.05k/1ch/64k", S_22K_64K),
        ("16k/1ch/32k", S_16K_32K),
    ] {
        let mut bands = 0usize;
        for (at, hdr) in Frames::new(buf).expect("起点合法") {
            let payload = &buf[at + hdr.header_len()..at + hdr.frame_len];
            let head = parse_head(payload, hdr.sampling_index).expect("元素头");
            let ics = match head.ics {
                Some(ics) => ics,
                None => continue,
            };
            let scf = head.scf.expect("必须解出比例因子");
            let max = usize::from(ics.max_sfb);
            for group in scf.sfo.iter().take(ics.window_groups()) {
                for value in group.iter().take(max) {
                    // 普通带 sfo = 增益-100 ∈ [-100,155]；噪声/强度带另有裁剪区间
                    assert!((-255..=155).contains(value), "{name} 比例因子 {value} 越界");
                }
            }
            bands += max * ics.window_groups();
        }
        assert!(bands > 0, "{name} 应至少解出一个带");
    }
}

fn real_samples() -> [(&'static str, &'static [u8]); 5] {
    [
        ("44.1k/2ch/192k", S_44K_192K),
        ("44.1k/2ch/128k", S_44K_128K),
        ("48k/2ch/256k", S_48K_256K),
        ("22.05k/1ch/64k", S_22K_64K),
        ("16k/1ch/32k", S_16K_32K),
    ]
}

fn all_elements(buf: &[u8]) -> Vec<(ElementHead, u8)> {
    let mut out = Vec::new();
    for (at, hdr) in Frames::new(buf).expect("起点合法") {
        let payload = &buf[at + hdr.header_len()..at + hdr.frame_len];
        // 整块必须能解到 END：任何元素少读一位都会在这里暴露（05 T72）
        for el in parse_block(payload, hdr.sampling_index).expect("整块可解") {
            out.push((el, hdr.sampling_index));
        }
    }
    out
}

#[test]
fn real_frames_pns_band_energy_matches_gain() {
    // 噪声带按定义要"整带能量 = 增益²"（05 T69 同一条增益口径）；
    // 只验证这条不变量，噪声样值本身不跨实现对拍。
    let mut checked = 0usize;
    for (name, buf) in real_samples() {
        for (el, si) in all_elements(buf) {
            let Some(ics) = el.ics else { continue };
            let Some(cb) = el.sections.as_ref() else {
                continue;
            };
            let Some(scf) = el.scf.as_ref() else { continue };
            let mut spec = el.spec.expect("谱线");
            substitute(&mut spec, &ics, cb, scf, si, &mut PnsState::new()).expect("PNS");
            let short = ics.is_short();
            let offsets = sfb::offsets(si, short).expect("swb 表");
            let (group_lengths, groups) = ics.group_lengths();
            let band_base = if short { 128 } else { 1024 };
            let mut window = 0usize;
            for (g, &windows) in group_lengths.iter().enumerate().take(groups) {
                for sfb_idx in 0..usize::from(ics.max_sfb) {
                    if cb[g][sfb_idx] != NOISE_HCB {
                        continue;
                    }
                    let start = usize::from(offsets[sfb_idx]);
                    let end = usize::from(offsets[sfb_idx + 1]);
                    assert!(end <= band_base);
                    let gain = 2f32.powf(f32::from(scf.sfo[g][sfb_idx]) / 4.0);
                    for w in 0..windows {
                        let base = if short { (window + w) * 128 } else { 0 };
                        let band = &spec[base + start..base + end];
                        let energy: f32 = band.iter().map(|v| v * v).sum();
                        let want = gain * gain;
                        let rel = (energy - want).abs() / want.max(f32::MIN_POSITIVE);
                        assert!(rel < 2e-5, "{name} 噪声带能量 {energy} 与增益² {want} 不符");
                        checked += 1;
                    }
                }
                window += windows;
            }
        }
    }
    assert!(checked > 0, "样本里应至少出现一个噪声带");
}

#[test]
fn real_frames_intensity_stereo_copies_mid_band() {
    // 05 T86：强度带（码本 14/15）右声道 = 左声道 × 符号 × 2^(-(位置)/4)，
    // 与普通带的 2^(位置/4) 反向；M/S 生效时符号再翻一次。
    let mut bands = 0usize;
    for (name, buf) in real_samples() {
        for (el, si) in all_elements(buf) {
            let Some(ics) = el.ics else {
                continue;
            };
            let Some(right_ch) = el.second.as_ref() else {
                continue;
            };
            let left = el.spec.expect("ch0 谱线");
            let mut out_r = right_ch.spec;
            apply_intensity(
                &left,
                &mut out_r,
                &ics,
                &right_ch.sections,
                &right_ch.scf,
                el.ms_mask_present,
                el.ms_used,
                si,
            )
            .expect("强度立体声");
            let offsets = sfb::offsets(si, ics.is_short()).expect("swb 表");
            let (group_lengths, groups) = ics.group_lengths();
            let band_base = if ics.is_short() { 128 } else { 1024 };
            let max_sfb = usize::from(ics.max_sfb);
            let window = 0usize;
            for (g, &windows) in group_lengths.iter().enumerate().take(groups) {
                for sfb_idx in 0..max_sfb {
                    let book = right_ch.sections[g][sfb_idx];
                    if book != INTENSITY_HCB && book != INTENSITY_HCB2 {
                        continue;
                    }
                    let bit = g * max_sfb + sfb_idx;
                    let mut want = if book == INTENSITY_HCB2 { -1.0f32 } else { 1.0 };
                    let used = match el.ms_mask_present {
                        0 => false,
                        1 => el.ms_used & (1u128 << bit) != 0,
                        _ => true,
                    };
                    if used {
                        want = -want;
                    }
                    let sfo = i32::from(right_ch.scf.sfo[g][sfb_idx]);
                    want *= (-((sfo + 100) as f32) / 4.0).exp2();
                    let start = usize::from(offsets[sfb_idx]);
                    let end = usize::from(offsets[sfb_idx + 1]);
                    assert!(end <= band_base);
                    for w in 0..windows {
                        let base = if ics.is_short() {
                            (window + w) * 128
                        } else {
                            0
                        };
                        for i in start..end {
                            let src = left[base + i];
                            let got = out_r[base + i];
                            let expect = src * want;
                            if src.abs() > 0.5 {
                                let rel = (got - expect).abs() / expect.abs().max(1e-9);
                                assert!(
                                    rel < 2e-6,
                                    "{name} 组 {g} 带 {sfb_idx} 系数 {i}：{got} vs {expect}"
                                );
                            } else {
                                assert_eq!(
                                    got.to_bits(),
                                    expect.to_bits(),
                                    "{name} 零幅系数不一致"
                                );
                            }
                        }
                    }
                    bands += 1;
                }
            }
        }
    }
    assert!(bands > 0, "样本矩阵里应至少出现一个强度立体声带");
}

#[test]
fn real_frames_ms_transform_is_self_consistent() {
    let mut masked = 0usize;
    for (name, buf) in real_samples() {
        for (el, si) in all_elements(buf) {
            let Some(ics) = el.ics else { continue };
            let Some(right_ch) = el.second.as_ref() else {
                continue;
            };
            let (Some(cb0), Some(cb1)) = (el.sections.as_ref(), Some(&right_ch.sections)) else {
                continue;
            };
            let (Some(_), Some(_)) = (el.scf.as_ref(), Some(&right_ch.scf)) else {
                continue;
            };
            let left = el.spec.expect("ch0 谱线");
            let right = right_ch.spec;
            let mut out_l = left;
            let mut out_r = right;
            apply_ms(
                &mut out_l,
                &mut out_r,
                &ics,
                cb0,
                cb1,
                el.ms_mask_present,
                el.ms_used,
                si,
            )
            .expect("MS");
            let offsets = sfb::offsets(si, ics.is_short()).expect("swb 表");
            let (group_lengths, groups) = ics.group_lengths();
            let band_base = if ics.is_short() { 128 } else { 1024 };
            let max_sfb = usize::from(ics.max_sfb);
            let mut window = 0usize;
            for (g, &windows) in group_lengths.iter().enumerate().take(groups) {
                for sfb_idx in 0..max_sfb {
                    let bit = g * max_sfb + sfb_idx;
                    let on = match el.ms_mask_present {
                        0 => false,
                        1 => el.ms_used & (1u128 << bit) != 0,
                        _ => true,
                    } && cb0[g][sfb_idx] < NOISE_HCB
                        && cb1[g][sfb_idx] < NOISE_HCB;
                    let start = usize::from(offsets[sfb_idx]);
                    let end = usize::from(offsets[sfb_idx + 1]);
                    assert!(end <= band_base);
                    for w in 0..windows {
                        let base = if ics.is_short() {
                            (window + w) * 128
                        } else {
                            0
                        };
                        for i in start..end {
                            let l = left[base + i];
                            let r = right[base + i];
                            let (want_l, want_r) = if on { (l + r, l - r) } else { (l, r) };
                            assert_eq!(
                                out_l[base + i].to_bits(),
                                want_l.to_bits(),
                                "{name} ch0 系数 {i} 与 M/S 期望不符"
                            );
                            assert_eq!(
                                out_r[base + i].to_bits(),
                                want_r.to_bits(),
                                "{name} ch1 系数 {i} 与 M/S 期望不符"
                            );
                            if on {
                                masked += 1;
                            }
                        }
                    }
                }
                window += windows;
            }
        }
    }
    assert!(masked > 0, "样本里应至少出现一个 M/S 带");
}

/// 测试用位写入器（MSB 先出），只服务于码字回环与构造用例。
struct BitWriter {
    bytes: Vec<u8>,
    bit: usize,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            bit: 0,
        }
    }

    fn write(&mut self, value: u32, len: u8) {
        for shift in (0..len).rev() {
            let bit = ((value >> shift) & 1) as u8;
            let offset = self.bit & 7;
            if offset == 0 {
                self.bytes.push(0);
            }
            if let Some(last) = self.bytes.last_mut() {
                *last |= bit << (7 - offset);
            }
            self.bit += 1;
        }
    }

    fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

#[test]
fn spectral_codebooks_roundtrip_and_kraft() {
    // 11 个码本、1241 个码字：逐个自编码→自解码，且每个码本 Kraft 和恰为 1
    for book in 1..=11u8 {
        let index = usize::from(book) - 1;
        let keys = audiodec_core::decoders::aac::hufftab_spec::BOOK_KEYS[index];
        let vals = audiodec_core::decoders::aac::hufftab_spec::BOOK_VALS[index];
        let dim = usize::from(audiodec_core::decoders::aac::hufftab_spec::DIM[index]);
        assert_eq!(vals.len(), keys.len() * dim, "码本 {book} 值表长度");

        let mut kraft = 0f64;
        for (pos, &key) in keys.iter().enumerate() {
            let len = (key >> 16) as u8;
            let code = key & 0xffff;
            kraft += 2f64.powi(-i32::from(len));

            let mut bits = BitWriter::new();
            bits.write(code, len);
            let buf = bits.finish();
            let mut br = BitReader::new(&buf);
            let mut out = [0i16; 4];
            if let Err(err) = decode_spectral(&mut br, book, &mut out) {
                panic!("码本 {book} 第 {pos} 项 key={key:#x} 解不出：{err:?}");
            }
            for i in 0..dim {
                assert_eq!(
                    out[i],
                    i16::from(vals[pos * dim + i]),
                    "码本 {book} 第 {pos} 项"
                );
            }
            assert_eq!(
                br.bits_read(),
                usize::from(len),
                "码本 {book} 第 {pos} 项码长"
            );
        }
        assert!((kraft - 1.0).abs() < 1e-12, "码本 {book} Kraft 和 {kraft}");
    }
}

#[test]
fn spectral_bad_book_and_short_buffer_rejected() {
    // 码本号越界 → InvalidArg
    let buf = [0u8; 4];
    let mut br = BitReader::new(&buf);
    let mut out = [0i16; 4];
    assert_eq!(
        decode_spectral(&mut br, 0, &mut out).err(),
        Some(DecodeError::InvalidArg)
    );
    assert_eq!(
        decode_spectral(&mut br, 12, &mut out).err(),
        Some(DecodeError::InvalidArg)
    );

    // 位不够 → InvalidData（不许读出越界值）
    let empty: [u8; 0] = [];
    let mut br = BitReader::new(&empty);
    assert_eq!(
        decode_spectral(&mut br, 1, &mut out).err(),
        Some(DecodeError::InvalidData)
    );
}

// ---- S4 前半：频谱数据解码 + 反量化 ----

#[test]
fn short_window_group_lengths_are_unequal() {
    // grouping = 0b1110000：窗 0-3 同组，其余各成一窗 → 4+1+1+1+1
    let ics = IcsInfo {
        window_sequence: WindowSequence::EightShort,
        window_shape: false,
        max_sfb: 0,
        scale_factor_grouping: 0b111_0000,
    };
    let (lengths, groups) = ics.group_lengths();
    assert_eq!(groups, 5);
    assert_eq!(&lengths[..5], &[4, 1, 1, 1, 1]);
    assert_eq!(lengths[..groups].iter().sum::<usize>(), 8);

    // 全合并与全不合并两端
    let merged = IcsInfo {
        scale_factor_grouping: 0b111_1111,
        ..ics
    };
    assert_eq!(merged.group_lengths(), ([8, 1, 1, 1, 1, 1, 1, 1], 1));
    let split = IcsInfo {
        scale_factor_grouping: 0,
        ..ics
    };
    assert_eq!(split.group_lengths().1, 8);
}

#[test]
fn real_frames_spectrum_is_finite_and_not_silent() {
    for (name, buf) in [
        ("44.1k/2ch/192k", S_44K_192K),
        ("44.1k/2ch/128k", S_44K_128K),
        ("48k/2ch/256k", S_48K_256K),
        ("22.05k/1ch/64k", S_22K_64K),
        ("16k/1ch/32k", S_16K_32K),
    ] {
        let mut loud_elements = 0usize;
        for (at, hdr) in Frames::new(buf).expect("起点合法") {
            let payload = &buf[at + hdr.header_len()..at + hdr.frame_len];
            let head = parse_head(payload, hdr.sampling_index).expect("元素头");
            if head.ics.is_none() {
                continue; // FIL/END
            }
            let spec = head.spec.expect("必须解出谱线");
            assert!(
                spec.iter().all(|v| v.is_finite()),
                "{name} @{at} 出现 NaN/Inf"
            );
            // 反量化后的谱线量级上限：单个分量最大 (2^21)^(4/3) × 2^25 附近，
            // 这里只守"没有荒唐的巨值"，用来抓位失同步
            assert!(
                spec.iter().all(|v| v.abs() < 1e18),
                "{name} @{at} 谱线量级异常"
            );
            if spec.iter().any(|v| *v != 0.0) {
                loud_elements += 1;
            }
        }
        assert!(loud_elements > 0, "{name} 每帧都全零，解码链路没通");
    }
}

// ---- S3 后半：TNS 应用 ----

#[test]
fn tns_reflection_coef_follows_spec_quantization() {
    // 规范把系数定义成**量化角的正弦**：3 位步长 π/14、4 位步长 π/30，
    // 正值除 `base-0.5`、负值除 `base+0.5`（都按 π/2 归一）。这里抽查四个象限（05 T76）。
    let near = |a: f32, b: f32| (a - b).abs() < 1e-6;
    assert!(near(reflection_coef(0, false, false), 0.0));
    assert!(near(reflection_coef(1, false, false), 0.433_883_74));
    assert!(near(reflection_coef(3, false, false), 0.974_927_9));
    assert!(near(reflection_coef(4, false, false), -0.984_807_7));
    assert!(near(reflection_coef(7, false, false), -0.342_020_15));
    assert!(near(reflection_coef(1, true, false), 0.207_911_69));
    assert!(near(reflection_coef(8, true, false), -0.995_734_2));
    // 压掉最高位后位宽变窄，符号位落在**传输的最高位**上
    assert!(near(reflection_coef(1, false, true), 0.433_883_74));
    assert!(near(reflection_coef(2, false, true), -0.642_787_6));
}

#[test]
fn tns_apply_filters_band_range_with_hand_computed_recursion() {
    // 长窗、16k：单滤波器覆盖 5 个带、阶数 1，滤波区间与递推都能手算。
    // 区间外必须一位不动，方向决定从哪一端开始（05 T77）。
    let si = 8u8;
    let num_swb = sfb::num_swb(si, false).expect("swb 数");
    let offsets = sfb::offsets(si, false).expect("swb 表");
    let ics = IcsInfo {
        window_sequence: WindowSequence::OnlyLong,
        window_shape: false,
        max_sfb: num_swb as u8,
        scale_factor_grouping: 0,
    };
    let k = reflection_coef(1, false, false);
    let mut filter = TnsFilter {
        length: 5,
        order: 1,
        coefs: [1; 12],
        ..TnsFilter::default()
    };
    let mut info = TnsInfo {
        filters: [[TnsFilter::default(); MAX_TNS_FILTERS]; 8],
        counts: [0; 8],
        coef_res: [false; 8],
    };
    info.counts[0] = 1;
    info.filters[0][0] = filter;

    // 规范 max_tns_sfb(16 kHz, 长窗) = 42：带数 43，最后一个带不参与 TNS
    let limit = 42usize;
    assert!(num_swb > limit, "本用例依赖上限低于带数");
    let start = offsets[num_swb - 5] as usize;
    let end = offsets[limit] as usize;
    let source: [f32; 1024] = core::array::from_fn(|i| (i as f32) * 0.5 - 7.0);

    for direction in [false, true] {
        filter.direction = direction;
        info.filters[0][0] = filter;
        let mut spec = source;
        apply(&info, &ics, si, &mut spec).expect("TNS 可应用");

        let mut want = source;
        let mut idx = if direction {
            end as isize - 1
        } else {
            start as isize
        };
        let inc = if direction { -1 } else { 1 };
        let mut prev = 0.0f32;
        for m in 0..(end - start) {
            let cur = idx as usize;
            let y = source[cur] - prev * k;
            want[cur] = y;
            prev = y;
            idx += inc;
            assert!(m < end - start);
        }
        for i in 0..1024 {
            assert_eq!(spec[i], want[i], "第 {i} 位不符（direction={direction}）");
        }
    }
}

#[test]
fn real_frames_tns_apply_keeps_out_of_range_samples() {
    // 真实帧上跑一遍：不得 panic、不得出 NaN/Inf，滤波器区间外的样点必须原样保留
    // （本仓没有可供第三方对照的 TNS 输出数据，这一条是自洽性下限）。
    let mut applied = 0usize;
    for (_, buf) in real_samples() {
        for (el, si) in all_elements(buf) {
            let Some(ics) = el.ics else { continue };
            let Some(tns) = el.tns else { continue };
            if !tns.counts.iter().any(|&c| c > 0) {
                continue;
            }
            let source = el.spec.expect("谱线");
            let mut spec = source;
            apply(&tns, &ics, si, &mut spec).expect("TNS 可应用");
            assert!(spec.iter().all(|v| v.is_finite()), "TNS 输出必须有限");
            applied += 1;

            let short = ics.is_short();
            let offsets = sfb::offsets(si, short).expect("swb 表");
            let num_swb = sfb::num_swb(si, short).expect("swb 数");
            let limit = num_swb.min(usize::from(ics.max_sfb));
            let windows = if short { 8 } else { 1 };
            let mut inside = vec![false; 1024];
            for w in 0..windows {
                let mut bottom = num_swb;
                for filter in tns.filters[w].iter().take(usize::from(tns.counts[w])) {
                    let filter = *filter;
                    let top = bottom;
                    bottom = top.saturating_sub(usize::from(filter.length));
                    if filter.order == 0 {
                        continue;
                    }
                    let s = w * 128 + offsets[bottom.min(limit)] as usize;
                    let e = w * 128 + offsets[top.min(limit)] as usize;
                    for slot in inside.iter_mut().take(e).skip(s) {
                        *slot = true;
                    }
                }
            }
            for (i, flag) in inside.iter().enumerate() {
                if !flag {
                    assert_eq!(spec[i], source[i], "区间外第 {i} 位被改动");
                }
            }
        }
    }
    assert!(applied > 0, "样本里应当至少有一帧带 TNS");
}

// ---- S4：IMDCT ----

fn imdct_direct<const M: usize>(input: &[f32; M], out: &mut [f32]) {
    // 定义式直接算（f64），用来验证快速算法
    for (n, slot) in out.iter_mut().enumerate() {
        let mut acc = 0.0f64;
        for (k, &x) in input.iter().enumerate() {
            let theta = (core::f64::consts::PI / M as f64)
                * (k as f64 + 0.5)
                * (n as f64 + 0.5 + M as f64 / 2.0);
            acc += f64::from(x) * theta.cos();
        }
        *slot = acc as f32;
    }
}

#[test]
fn imdct_long_matches_definition() {
    let mut state = 0x1234_5678u32;
    let input: [f32; 1024] = core::array::from_fn(|_| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((state >> 8) as f32 / 8_388_608.0) - 1.0
    });
    let mut fast = [0.0f32; 2048];
    imdct(&input, &mut fast).expect("长窗 IMDCT");
    let mut direct = [0.0f32; 2048];
    imdct_direct(&input, &mut direct);
    let mut worst = 0.0f32;
    for i in 0..2048 {
        worst = worst.max((fast[i] - direct[i]).abs());
    }
    assert!(worst < 2e-4, "长窗 IMDCT 与定义式的最大差 {worst}");
}

#[test]
fn imdct_short_matches_definition() {
    let mut state = 0x2468_ACE0u32;
    let input: [f32; 128] = core::array::from_fn(|_| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((state >> 8) as f32 / 8_388_608.0) - 1.0
    });
    let mut fast = [0.0f32; 256];
    imdct(&input, &mut fast).expect("短窗 IMDCT");
    let mut direct = [0.0f32; 256];
    imdct_direct(&input, &mut direct);
    let mut worst = 0.0f32;
    for i in 0..256 {
        worst = worst.max((fast[i] - direct[i]).abs());
    }
    assert!(worst < 2e-4, "短窗 IMDCT 与定义式的最大差 {worst}");
}

/// 正向 MDCT-IV（f64 定义式，仅测试用），带 sine 分析窗。`x` 长 `2M`，`out` 长 `M`。
fn mdct_direct<const M: usize>(x: &[f32], out: &mut [f32]) {
    for (k, slot) in out.iter_mut().enumerate().take(M) {
        let mut s = 0.0f64;
        for (n, &v) in x.iter().enumerate().take(2 * M) {
            let w = ((n as f64 + 0.5) * std::f64::consts::PI / (2.0 * M as f64)).sin();
            let c = (std::f64::consts::PI / M as f64
                * (n as f64 + 0.5 + M as f64 / 2.0)
                * (k as f64 + 0.5))
                .cos();
            s += v as f64 * w * c;
        }
        *slot = s as f32;
    }
}

/// TDAC：两帧正向 MDCT → IMDCT → 加窗 → 重叠相加，重叠段必须还原原信号。
#[test]
fn overlap_add_reconstructs_signal_through_tdac() {
    const M: usize = 1024;
    let mut seed = 0x2545_f491u32;
    let mut next = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((seed >> 8) as f32 / 8_388_608.0) - 1.0
    };
    let x: Vec<f32> = (0..3 * M).map(|_| next()).collect();

    let mut ov = window::Overlap::new();
    let mut rec = vec![0.0f32; 2 * M];
    for f in 0..2 {
        let src = &x[f * M..f * M + 2 * M];
        let mut spec = vec![0.0f32; M];
        mdct_direct::<M>(src, &mut spec);
        let mut td = vec![0.0f32; 2 * M];
        imdct(&spec, &mut td).expect("IMDCT");
        window::apply_long(
            WindowSequence::OnlyLong,
            window::Shape::Sine,
            window::Shape::Sine,
            &mut td,
        )
        .expect("加窗");
        let mut out = vec![0.0f32; M];
        ov.push_long(&td, &mut out).expect("重叠相加");
        rec[f * M..f * M + M].copy_from_slice(&out);
    }
    // IMDCT 定义式不含 2/M 归一化，这里按标准合成式补上；重叠段 [M, 2M) 才完全还原。
    let scale = 2.0 / M as f32;
    let worst = (M..2 * M)
        .map(|i| ((rec[i] * scale) - x[i]).abs())
        .fold(0.0f32, f32::max);
    // 实测最坏 2.7e-7（f32 舍入），留一个量级余量。
    assert!(worst < 1e-5, "TDAC 还原误差 {worst}");
}

/// 八短窗整组必须落在 `[448, 1472)`，且第 1 窗左半用上一帧窗形。
#[test]
fn window_short_places_eight_windows_at_offset() {
    let mut blocks = vec![0.0f32; 8 * 256];
    blocks[..256].fill(1.0);
    let mut buf = vec![1.0f32; 2048];
    window::apply_short(window::Shape::Sine, window::Shape::Sine, &blocks, &mut buf)
        .expect("八短窗加窗");
    let sine = |i: usize| ((i as f64 + 0.5) * std::f64::consts::PI / 256.0).sin() as f32;
    assert!(
        buf[..window::SHORT_OFFSET].iter().all(|&v| v == 0.0),
        "起始 448 点必须是零（整组右移 448）"
    );
    assert!(
        buf[window::SHORT_OFFSET + 256..].iter().all(|&v| v == 0.0),
        "第 1 窗之后必须是零"
    );
    let worst = (0..128)
        .map(|i| (buf[window::SHORT_OFFSET + i] - sine(i)).abs())
        .fold(0.0f32, f32::max);
    assert!(worst < 1e-6, "升起半窗应等于 sine 表，最大差 {worst}");
    let worst = (0..128)
        .map(|i| (buf[window::SHORT_OFFSET + 128 + i] - sine(127 - i)).abs())
        .fold(0.0f32, f32::max);
    assert!(worst < 1e-6, "落下半窗应等于正弦镜像，最大差 {worst}");
}

/// 整帧组装：真实立体声样本逐帧解出有限 PCM，且量级在合理范围。
#[test]
fn real_frames_assemble_to_finite_pcm() {
    let buf = S_44K_192K;
    let mut dec = FrameDecoder::new(4);
    let mut pcm = vec![0.0f32; 2 * frame::FRAME_SAMPLES];
    let mut frames = 0usize;
    let mut peak = 0.0f32;
    let mut energy = 0.0f64;
    for (at, hdr) in AdtsFrames::new(buf).expect("起点合法") {
        let start = at + hdr.header_len();
        let payload = &buf[start..start + hdr.payload_len()];
        let info = dec.decode_block(payload, &mut pcm).expect("整帧解码");
        assert_eq!(info.channels, 2, "该样本是立体声");
        assert_eq!(info.samples, frame::FRAME_SAMPLES);
        for &v in pcm.iter() {
            assert!(v.is_finite(), "第 {frames} 帧出现非有限值");
            peak = peak.max(v.abs());
            energy += f64::from(v) * f64::from(v);
        }
        frames += 1;
        if frames == 40 {
            break;
        }
    }
    assert!(frames >= 10, "至少解出 10 帧，实际 {frames}");
    assert!(peak > 1e-3, "峰值过小（疑似漏乘 2/M），实测 {peak}");
    // f32 PCM 以 ±1 为满量程；对参考实现实测峰值 0.0884（05 T85）
    assert!(peak < 0.5, "峰值过大（疑似归一化错），实测 {peak}");
    let rms = (energy / (frames * 2 * frame::FRAME_SAMPLES) as f64).sqrt();
    assert!(rms > 1e-3 && rms < 1.0, "RMS 不合理：{rms}");
}

// ---- L5 探测层接入（09 C-30 第 7 项：必须叠加「连续两帧头都合法」）----

fn adts_source(data: Vec<u8>) -> BytesSource {
    BytesSource::new(std::sync::Arc::from(data))
}

#[test]
fn probe_detects_adts_with_two_frames() {
    let mut src = adts_source(S_44K_192K.to_vec());
    assert_eq!(probe(&mut src).expect("识别 ADTS"), Format::Aac);
    assert_eq!(src.position(), 0, "探测不得推进游标");
}

#[test]
fn probe_accepts_every_real_sample() {
    for (name, data) in [
        ("44.1k/2ch/192k", S_44K_192K),
        ("44.1k/2ch/128k", S_44K_128K),
        ("48k/2ch/256k", S_48K_256K),
        ("22.05k/1ch/64k", S_22K_64K),
        ("16k/1ch/32k", S_16K_32K),
    ] {
        let mut src = adts_source(data.to_vec());
        assert_eq!(probe(&mut src).expect(name), Format::Aac, "{name}");
    }
}

#[test]
fn probe_rejects_single_frame() {
    // 只有一帧头 + 该帧字节：第二帧头不在流内，判据不足（不拿单帧头兜底）。
    let hdr = parse_header(S_44K_192K).expect("首帧头");
    let data = S_44K_192K[..hdr.frame_len].to_vec();
    assert_eq!(data.len(), hdr.frame_len, "切出整一帧");
    let mut src = adts_source(data);
    assert_eq!(probe(&mut src), Err(DecodeError::Unsupported));
}

#[test]
fn probe_rejects_header_when_second_frame_is_broken() {
    // 第二帧的同步字被破坏：首帧头合法也不认。
    let hdr = parse_header(S_44K_192K).expect("首帧头");
    let mut data = S_44K_192K.to_vec();
    data[hdr.frame_len] = 0x00;
    let mut src = adts_source(data);
    assert_eq!(probe(&mut src), Err(DecodeError::Unsupported));
}

#[test]
fn probe_rejects_bare_sync_word() {
    // 只有 0xFFF 同步字、字段撑不起合法头：不许当 AAC。
    let mut src = adts_source(vec![0xFF, 0xF1, 0x50, 0x80, 0x00, 0x00, 0x00, 0x00]);
    assert_eq!(probe(&mut src), Err(DecodeError::Unsupported));
}

#[test]
fn probe_id3_prefixed_adts_is_recognised() {
    // 09 C-52：ID3v2.3 标签（113 B，同 File1.aac）后接合法 ADTS → 跳过标签后两判据都跑，
    // MP3 判据落空、ADTS 两帧门槛命中 → Aac
    let mut data = vec![b'I', b'D', b'3', 3, 0, 0, 0x00, 0x00, 0x00, 0x67];
    data.extend_from_slice(&[0u8; 0x67]);
    data.extend_from_slice(S_44K_192K);
    let mut src = adts_source(data);
    assert_eq!(probe(&mut src).expect("识别 ID3+ADTS"), Format::Aac);
    assert_eq!(src.position(), 0, "探测不得推进游标");
}

#[test]
fn probe_id3_v23_experimental_flag_then_adts() {
    // 05 T116：v2.3 flags 0x10 是 experimental，不得多跳 10 字节吃掉 ADTS 帧头
    let mut data = vec![b'I', b'D', b'3', 3, 0, 0x10, 0x00, 0x00, 0x00, 0x0A];
    data.extend_from_slice(&[0u8; 10]);
    data.extend_from_slice(S_44K_192K);
    let mut src = adts_source(data);
    assert_eq!(probe(&mut src).expect("识别 ID3+ADTS"), Format::Aac);
}

#[test]
fn open_prescan_failure_degrades_without_failing_open() {
    // 09 C-51 v4：open 首帧预扫是 best-effort，首帧损坏时预扫失败 → 降级放行，
    // open 的失败面不变（错误留给首读），不得因预扫把 open 变成错误。
    let hdr = parse_header(S_44K_192K).expect("首帧头");
    let mut data = S_44K_192K.to_vec();
    for b in &mut data[hdr.header_len()..hdr.frame_len] {
        *b = 0xA5; // 破坏首帧 payload
    }
    let mut dec = AacDecoder::new();
    dec.open(Box::new(adts_source(data)))
        .expect("首帧损坏时 open 仍须成功（预扫降级）");
    assert_eq!(dec.get_pcm_format().sample_rate, 44_100);
}

#[test]
fn probe_does_not_advance_on_failure() {
    let mut src = adts_source(vec![0xFF, 0xF1, 0x50, 0x80, 0x00, 0x00, 0x00, 0x00]);
    assert!(probe(&mut src).is_err());
    assert_eq!(src.position(), 0, "失败后源位置必须与进入时一致");
}

// ---- L4 适配层：AacDecoder（统一入口）----

use audiodec_core::decoders::aac::frame::FRAME_SAMPLES;
use audiodec_core::{AacDecoder, Decoder, DecoderState, SampleFormat, StreamSource};

/// 直接压 ADTS 切帧 + 整帧解码（不经 AacDecoder），得到参考 PCM。
fn direct_pcm(data: &[u8]) -> Vec<f32> {
    let mut out = Vec::new();
    let mut dec: Option<FrameDecoder> = None;
    let mut pcm = vec![0.0f32; 2 * audiodec_core::decoders::aac::frame::FRAME_SAMPLES];
    for (at, hdr) in AdtsFrames::new(data).expect("起点合法") {
        let Some(payload) = data.get(at + hdr.header_len()..at + hdr.frame_len) else {
            break;
        };
        let d = dec.get_or_insert_with(|| FrameDecoder::new(hdr.sampling_index));
        let info = d.decode_block(payload, &mut pcm).expect("整帧解码");
        out.extend_from_slice(&pcm[..info.channels * info.samples]);
    }
    out
}

fn open_aac(data: &[u8]) -> AacDecoder {
    let mut dec = AacDecoder::new();
    dec.open(Box::new(BytesSource::new(std::sync::Arc::from(data))))
        .expect("open");
    dec
}

#[test]
fn adts_non_lc_profile_maps_to_aac_profile_unsupported() {
    // 09 C-51 v4 §五：ADTS profile=Main（object_type=1）→ aac_profile_unsupported。
    let mut data = S_44K_192K.to_vec();
    data[2] &= 0x3F; // 清掉 profile 两位 → Main
    let mut dec = AacDecoder::new();
    assert_eq!(
        dec.open(Box::new(adts_source(data))).unwrap_err(),
        DecodeError::AacProfileUnsupported
    );
    assert_eq!(
        DecodeError::AacProfileUnsupported.as_str(),
        "aac_profile_unsupported"
    );
}

#[test]
fn decoder_pcm_matches_direct_frame_path() {
    let expect = direct_pcm(S_44K_192K);
    let mut dec = open_aac(S_44K_192K);
    assert_eq!(dec.get_state(), DecoderState::Opened);
    let fmt = dec.get_pcm_format();
    assert_eq!(fmt.sample_rate, 44_100);
    assert_eq!(fmt.channels, 2);
    assert_eq!(fmt.sample_format, SampleFormat::Float);
    assert_eq!(dec.get_total_frames(), None, "ADTS 无索引");
    let mut got = vec![0.0f32; expect.len()];
    let mut filled = 0;
    while filled < got.len() {
        let n = dec.read_f32(&mut got[filled..]).expect("read");
        if n == 0 {
            break;
        }
        filled += n;
    }
    assert_eq!(filled, expect.len(), "采样数应与直接路径一致");
    assert_eq!(got, expect, "两条路径必须逐位相同");
    assert_eq!(dec.get_position(), (filled / 2) as u64);
    // EOF 之后继续读仍是 0
    let mut tail = [0.0f32; 8];
    assert_eq!(dec.read_f32(&mut tail).expect("eof"), 0);
}

#[test]
fn decoder_seek_within_and_across_frames() {
    let expect = direct_pcm(S_44K_192K);
    let total = (expect.len() / 2) as u64;
    let mut dec = open_aac(S_44K_192K);

    // 前向跨帧 seek：落到第 1500 个采样帧（第二帧内）
    assert_eq!(dec.seek(1500).expect("seek"), 1500);
    let mut got = vec![0.0f32; 2 * 1024];
    let n = dec.read_f32(&mut got).expect("read");
    assert_eq!(n, got.len());
    // 落点帧整帧都是 `prev_overlap + 本帧 IMDCT`：seek 会先把前置帧解掉补上重叠，
    // 所以落点帧就该与顺序解码逐位相同（不是"误差 ≤1 帧"）。
    assert_eq!(got, expect[1500 * 2..1500 * 2 + got.len()]);
    // 帧内回退：同一帧内移动不重解
    assert_eq!(dec.seek(1200).expect("seek back within frame"), 1200);
    let mut got = vec![0.0f32; 2];
    assert_eq!(dec.read_f32(&mut got).expect("read"), 2);
    assert_eq!(got, expect[1200 * 2..1200 * 2 + 2]);

    // 跨帧回退：需要从流起点重来
    assert_eq!(dec.seek(0).expect("rewind"), 0);
    let mut head = vec![0.0f32; 2 * 1024];
    assert_eq!(dec.read_f32(&mut head).expect("read"), head.len());
    assert_eq!(head, expect[..2 * 1024], "回退后首帧必须逐位相同");

    // 越过末尾：钳到末尾且不报错（02 4.4）
    let landed = dec.seek(total + 100).expect("seek past end");
    assert_eq!(landed, total);
    let mut buf = [0.0f32; 4];
    assert_eq!(dec.read_f32(&mut buf).expect("eof"), 0);
}

#[test]
fn decoder_forward_only_on_stream_source() {
    let mut rest = S_44K_192K.to_vec();
    let src = StreamSource::new(Box::new(move |buf: &mut [u8]| {
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        rest.drain(..n);
        Ok(n)
    }));
    let mut dec = AacDecoder::new();
    dec.open(Box::new(src)).expect("open stream");
    let mut buf = vec![0.0f32; 2 * 2048];
    assert!(dec.read_f32(&mut buf).expect("read") > 0);
    // 回退需要重开流：明确 Unsupported
    assert_eq!(dec.seek(0), Err(DecodeError::Unsupported));
    // 前向仍可用
    assert!(dec.seek(4096).expect("forward seek") >= 4096);
}

#[test]
fn decoder_rejects_multi_block_frame() {
    // raw_blocks != 0：一帧多块，本层不解，明确拒绝
    let mut data = S_44K_192K.to_vec();
    data[6] |= 0x01;
    let mut dec = AacDecoder::new();
    assert_eq!(
        dec.open(Box::new(BytesSource::new(std::sync::Arc::from(&data[..])))),
        Err(DecodeError::Unsupported)
    );
}

#[test]
fn decoder_stops_at_truncated_tail() {
    // 末尾掐掉 1 字节：最后一帧不足一整帧，前面完整帧照常解出，不报错、不补静音
    let mut data = S_44K_192K.to_vec();
    data.truncate(data.len() - 1);
    let mut dec = open_aac(&data);
    let mut total = 0usize;
    let mut buf = vec![0.0f32; 2 * 1024];
    loop {
        let n = dec.read_f32(&mut buf).expect("read");
        if n == 0 {
            break;
        }
        total += n / 2;
    }
    let full = direct_pcm(S_44K_192K).len() / 2;
    assert_eq!(total, full - 1024, "只少最后一帧：{total} vs {full}");
}

#[test]
fn decoder_resync_past_garbage_keeps_position_equal_to_output() {
    let data = S_44K_192K;
    let hdr = parse_header(data).expect("首帧头");
    let cut = hdr.frame_len;
    let mut broken = data.get(..cut).expect("首帧").to_vec();
    broken.extend_from_slice(&[0xAA; 32]);
    broken.extend_from_slice(data.get(cut..).expect("余帧"));
    let mut dec = open_aac(&broken);
    let (got, err) = read_all_f32(&mut dec);
    assert!(err.is_none(), "垃圾后应重同步：{err:?}");
    assert_eq!(got, direct_pcm(data), "重同步不得丢帧或补样点");
    assert_eq!(dec.get_position(), (got.len() / 2) as u64);
    assert_eq!(dec.get_position(), 45 * 1024);
}

#[test]
fn decoder_close_frees_and_is_idempotent() {
    let mut dec = open_aac(S_44K_192K);
    dec.close().expect("close");
    assert_eq!(dec.get_state(), DecoderState::Closed);
    dec.close().expect("二次 close 幂等");
    assert_eq!(dec.read_f32(&mut [0.0f32; 4]), Err(DecodeError::NotOpen));
}

#[test]
fn decoder_seek_is_exact_on_every_real_sample() {
    for (si, data) in [S_44K_192K, S_44K_128K, S_48K_256K, S_22K_64K, S_16K_32K]
        .into_iter()
        .enumerate()
    {
        let expect = direct_pcm(data);
        let ch = usize::from(open_aac(data).get_pcm_format().channels);
        let frames = expect.len() / ch;
        let mut dec = open_aac(data);
        for target in [0u64, 1500, (frames / 2) as u64, (frames - 1) as u64] {
            assert_eq!(dec.seek(target).expect("seek"), target);
            let mut got = vec![0.0f32; ch * FRAME_SAMPLES * 4];
            let n = dec.read_f32(&mut got).expect("read");
            let from = target as usize * ch;
            let max = got[..n]
                .iter()
                .zip(&expect[from..from + n])
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            // 落点帧若带 PNS 噪声带，噪声种子起点与顺序解码不同，残差在 09 的 PCM 判据
            // （1e-5 / 110 dB）以内；非噪声帧逐位相同。
            assert!(max <= 1e-5, "sample={si} target={target} max|Δ|={max:e}");
            if n > ch * FRAME_SAMPLES {
                // 之后的重叠由落点帧自身决定，必须逐位相同（证明没有状态漂移）。
                assert_eq!(
                    got[ch * FRAME_SAMPLES..n],
                    expect[from + ch * FRAME_SAMPLES..from + n],
                    "sample={si} target={target} 落点之后必须逐位相同"
                );
            }
        }
    }
}

// ---- LATM/LOAS 容器（09 C-48）----

/// 复用上面的 `BitWriter`：LATM 的 payload 不做字节对齐，只能按 8 位一遍搬。
fn put_bytes_unaligned(w: &mut BitWriter, b: &[u8]) {
    for &x in b {
        w.write(u32::from(x), 8);
    }
}

/// 往 bit writer 里写一个 `StreamMuxConfig`（单节目单层 CBR，AAC-LC）。
fn put_config(w: &mut BitWriter, sampling_index: u8, channel_config: u8, num_program: u32) {
    w.write(0, 1); // useSameStreamMux
    w.write(0, 1); // audioMuxVersion
    w.write(1, 1); // allStreamsSameTimeFraming
    w.write(0, 6); // numSubFrames
    w.write(num_program, 4); // numProgram
    w.write(0, 3); // numLayer
    w.write(2, 5); // audioObjectType = LC
    w.write(u32::from(sampling_index), 4);
    w.write(u32::from(channel_config), 4);
    w.write(0, 1); // frameLengthFlag
    w.write(0, 1); // dependsOnCoreCoder
    w.write(0, 1); // extensionFlag
    w.write(0, 3); // frameLengthType = 0（CBR）
    w.write(0xFF, 8); // latmBufferFullness
    w.write(0, 1); // otherDataPresent
    w.write(0, 1); // crcCheckPresent
}

/// 往 bit writer 里写 `PayloadLengthInfo`（255 续）。
fn put_payload_len(w: &mut BitWriter, len: usize) {
    let mut left = len;
    while left >= 255 {
        w.write(255, 8);
        left -= 255;
    }
    w.write(u32::try_from(left).expect("<255"), 8);
}

/// 把 ADTS 流重封装成 LOAS/LATM：每 `smc_interval` 帧重发一次配置（0 = 只在首帧）。
///
/// payload 紧接 `PayloadLengthInfo`、**不补对齐位**（规范如此，ffmpeg 也如此，09 C-48）。
fn adts_to_latm(adts: &[u8], smc_interval: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let frames = AdtsFrames::new(adts).expect("ADTS 切帧");
    for (n, (at, hdr)) in frames.enumerate() {
        let payload = adts
            .get(at + hdr.header_len()..at + hdr.frame_len)
            .expect("payload");
        let mut w = BitWriter::new();
        if smc_interval == 0 || n % smc_interval == 0 {
            put_config(&mut w, hdr.sampling_index, hdr.channel_config, 0);
        } else {
            w.write(1, 1); // useSameStreamMux
        }
        put_payload_len(&mut w, payload.len());
        put_bytes_unaligned(&mut w, payload);
        let body = w.finish();
        assert!(body.len() < (1 << 13), "帧体超 13 位长度上限");
        out.push(0x56);
        out.push(0xE0 | ((body.len() >> 8) as u8 & 0x1F));
        out.push((body.len() & 0xFF) as u8);
        out.extend_from_slice(&body);
    }
    out
}

/// 逐帧起点（按 LOAS 头走）。
fn latm_frame_starts(data: &[u8]) -> Vec<usize> {
    let mut v = Vec::new();
    let mut at = 0usize;
    while let Some(rest) = data.get(at..) {
        let Ok(hdr) = audiodec_core::decoders::aac::latm::parse_header(rest) else {
            break;
        };
        v.push(at);
        at += hdr.frame_len;
    }
    v
}

fn read_all_f32(dec: &mut AacDecoder) -> (Vec<f32>, Option<DecodeError>) {
    let mut out = Vec::new();
    let mut buf = vec![0.0f32; 4096];
    loop {
        match dec.read_f32(&mut buf) {
            Ok(0) => return (out, None),
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) => return (out, Some(e)),
        }
    }
}

#[test]
fn latm_decodes_identically_to_adts() {
    let expect = direct_pcm(S_44K_128K);
    // 间隔 20 = ffmpeg 的默认重发周期；0 = 只在首帧；1 = 每帧都发。
    for interval in [20usize, 0, 1] {
        let latm = adts_to_latm(S_44K_128K, interval);
        let mut dec = open_aac(&latm);
        let fmt = dec.get_pcm_format();
        assert_eq!(fmt.sample_rate, 44_100);
        assert_eq!(fmt.channels, 2);
        let (got, err) = read_all_f32(&mut dec);
        assert!(err.is_none(), "间隔 {interval}：{err:?}");
        assert_eq!(got.len(), expect.len(), "间隔 {interval}：样点数");
        assert_eq!(got, expect, "间隔 {interval}：必须与 ADTS 逐位相同");
    }
}

#[test]
fn latm_probe_recognises_stream() {
    let latm = adts_to_latm(S_44K_128K, 20);
    let mut src = BytesSource::new(std::sync::Arc::from(latm));
    assert_eq!(probe(&mut src).expect("probe"), Format::Aac);
    // 只有一处同步字巧合、后文不成帧的必须判据不足
    let mut junk = vec![0u8; 32];
    junk[3] = 0x56;
    junk[4] = 0xE0;
    let mut src = BytesSource::new(std::sync::Arc::from(junk));
    assert!(probe(&mut src).is_err(), "单个同步字不算 LATM");
}

#[test]
fn probe_does_not_scan_lead_in_before_latm() {
    // C-55 裁定 6：probe 只从起点（或 ID3v2 后）识别容器，不引入 LEAD_IN_SCAN。
    let latm = adts_to_latm(S_44K_128K, 20);
    let mut junk = vec![0u8; 4096];
    junk.extend_from_slice(&latm);
    let mut src = BytesSource::new(std::sync::Arc::from(junk));
    assert!(probe(&mut src).is_err(), "前导垃圾不应被 probe 扫描跳过");
}

#[test]
fn latm_seek_matches_sequential() {
    let latm = adts_to_latm(S_44K_128K, 20);
    let expect = direct_pcm(S_44K_128K);
    let mut dec = open_aac(&latm);
    assert_eq!(dec.seek(3000).expect("seek"), 3000);
    let mut got = vec![0.0f32; 2 * 1024];
    let n = dec.read_f32(&mut got).expect("read");
    assert_eq!(got[..n], expect[3000 * 2..3000 * 2 + n]);
    // 回退要求可 seek：字节源可以，重新从起点解析
    assert_eq!(dec.seek(0).expect("rewind"), 0);
    let mut head = vec![0.0f32; 2 * 1024];
    assert_eq!(dec.read_f32(&mut head).expect("read"), head.len());
    assert_eq!(head, expect[..2 * 1024]);
}

#[test]
fn latm_on_stream_source_forward_only() {
    let mut rest = adts_to_latm(S_44K_128K, 20);
    let src = audiodec_core::StreamSource::new(Box::new(move |buf: &mut [u8]| {
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        rest.drain(..n);
        Ok(n)
    }));
    let mut dec = AacDecoder::new();
    dec.open(Box::new(src)).expect("打开流");
    let mut buf = vec![0.0f32; 4096];
    assert!(dec.read_f32(&mut buf).expect("读") > 0);
    assert_eq!(dec.seek(0), Err(DecodeError::Unsupported));
    assert!(dec.seek(9000).expect("前向 seek") >= 9000);
}

#[test]
fn latm_truncated_tail_ends_cleanly() {
    let latm = adts_to_latm(S_44K_128K, 20);
    let cut = latm.len() - 5;
    let mut dec = open_aac(latm.get(..cut).expect("截断"));
    let (got, err) = read_all_f32(&mut dec);
    assert!(err.is_none(), "尾部截断不报错：{err:?}");
    assert!(!got.is_empty());
    assert!(got.len() < direct_pcm(S_44K_128K).len(), "最后一帧应被丢弃");
}

#[test]
fn latm_unaligned_payload_tail_truncation_drops_only_last_frame() {
    // payload 紧接 PayloadLengthInfo、不补对齐位；从最后一帧尾部截 1 字节时，
    // 只丢尾帧，前面完整帧必须与 ADTS 顺序解码逐位相同。
    let latm = adts_to_latm(S_44K_128K, 20);
    let starts = latm_frame_starts(&latm);
    assert!(starts.len() > 2, "至少 3 帧");
    let last = *starts.last().expect("最后一帧起点");
    assert!(last > 0);
    let cut = latm.len() - 1;
    assert!(cut > last, "截断必须落在最后一帧内部");
    let mut dec = open_aac(&latm[..cut]);
    let (got, err) = read_all_f32(&mut dec);
    assert!(err.is_none(), "非字节对齐尾帧截断应干净结束：{err:?}");
    let complete = starts.len() - 1;
    let expect = direct_pcm(S_44K_128K);
    assert_eq!(got.len(), complete * 1024 * 2);
    assert_eq!(got, expect[..got.len()]);
}

#[test]
fn latm_config_change_mid_stream_rejected() {
    let a = adts_to_latm(S_44K_128K, 20);
    let b = adts_to_latm(S_48K_256K, 20);
    let starts = latm_frame_starts(&a);
    let cut = starts.get(5).copied().expect("至少 6 帧");
    let mut spliced = a.get(..cut).expect("切点").to_vec();
    spliced.extend_from_slice(&b);
    let mut dec = open_aac(&spliced);
    let (got, err) = read_all_f32(&mut dec);
    assert!(!got.is_empty(), "拼接前的帧照常交付");
    assert_eq!(
        err,
        Some(DecodeError::Unsupported),
        "中途换配置必须明确拒绝"
    );
}

#[test]
fn latm_multi_program_rejected() {
    let mut w = BitWriter::new();
    put_config(&mut w, 4, 2, 1); // numProgram = 1
    put_payload_len(&mut w, 4);
    put_bytes_unaligned(&mut w, &[0x00, 0x00, 0x00, 0x00]);
    let body = w.finish();
    let mut stream = vec![
        0x56,
        0xE0 | ((body.len() >> 8) as u8 & 0x1F),
        (body.len() & 0xFF) as u8,
    ];
    stream.extend_from_slice(&body);
    let mut dec = AacDecoder::new();
    let err = dec
        .open(Box::new(BytesSource::new(std::sync::Arc::from(stream))))
        .err();
    assert_eq!(err, Some(DecodeError::Unsupported));
}

// ---- 1.6.0：LATM/LOAS 的显式 SBR/PS（AOT=5/29）与零信令首帧预扫 ----

const HE_MP4: &[u8] = include_bytes!("data/mp4/he.mp4");

/// 写一个带指定 AOT 的 StreamMuxConfig（单节目单层 CBR）。
fn put_config_aot(
    w: &mut BitWriter,
    audio_object_type: u8,
    sampling_index: u8,
    channel_config: u8,
    ext_sampling_index: u8,
    nested_aot: u8,
) {
    w.write(0, 1); // useSameStreamMux
    w.write(0, 1); // audioMuxVersion
    w.write(1, 1); // allStreamsSameTimeFraming
    w.write(0, 6); // numSubFrames
    w.write(0, 4); // numProgram
    w.write(0, 3); // numLayer
    w.write(u32::from(audio_object_type), 5);
    w.write(u32::from(sampling_index), 4);
    w.write(u32::from(channel_config), 4);
    if audio_object_type == 5 || audio_object_type == 29 {
        w.write(u32::from(ext_sampling_index), 4);
        w.write(u32::from(nested_aot), 5);
    }
    w.write(0, 1); // frameLengthFlag
    w.write(0, 1); // dependsOnCoreCoder
    w.write(0, 1); // extensionFlag
    w.write(0, 3); // frameLengthType = 0（CBR）
    w.write(0xFF, 8); // latmBufferFullness
    w.write(0, 1); // otherDataPresent
    w.write(0, 1); // crcCheckPresent
}

/// 把已切好的 AAC 裸帧封装成 LOAS：每 `smc_interval` 帧带一次指定 AOT 的配置。
fn raw_frames_to_latm(
    frames: &[Vec<u8>],
    aot: u8,
    sampling_index: u8,
    channel_config: u8,
    ext_sampling_index: u8,
    smc_interval: usize,
) -> Vec<u8> {
    let mut out = Vec::new();
    for (n, payload) in frames.iter().enumerate() {
        let mut w = BitWriter::new();
        if n % smc_interval == 0 {
            put_config_aot(
                &mut w,
                aot,
                sampling_index,
                channel_config,
                ext_sampling_index,
                2,
            );
        } else {
            w.write(1, 1); // useSameStreamMux
        }
        put_payload_len(&mut w, payload.len());
        put_bytes_unaligned(&mut w, payload);
        let body = w.finish();
        assert!(body.len() < (1 << 13), "帧体超 13 位长度上限");
        out.push(0x56);
        out.push(0xE0 | ((body.len() >> 8) as u8 & 0x1F));
        out.push((body.len() & 0xFF) as u8);
        out.extend_from_slice(&body);
    }
    out
}

/// 从 he.mp4 样本表取前 `count` 个裸 AAC 帧（HE-AAC：22.05k 核心、44.1k 输出、立体声）。
fn he_mp4_raw_frames(count: u32) -> Vec<Vec<u8>> {
    let mut src = BytesSource::new(std::sync::Arc::from(HE_MP4));
    let track = audiodec_core::decoders::mp4::parse(&mut src).expect("he.mp4 parse");
    (0..count.min(track.sample_count()))
        .map(|i| {
            let loc = track.sample_loc(i).expect("sample_loc");
            let at = loc.phys as usize;
            HE_MP4[at..at + loc.size as usize].to_vec()
        })
        .collect()
}

fn read_f32_exact(dec: &mut impl Decoder, frames: usize, channels: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; frames * channels];
    let mut got = 0usize;
    while got < out.len() {
        let n = dec.read_f32(&mut out[got..]).expect("read_f32");
        assert!(n > 0, "提前 EOF");
        got += n;
    }
    out
}

#[test]
fn latm_he_aac_aot5_explicit_decodes_like_mp4() {
    let frames = he_mp4_raw_frames(32);
    let latm = raw_frames_to_latm(&frames, 5, 7, 2, 4, 20);
    let mut src = BytesSource::new(std::sync::Arc::from(latm.clone()));
    assert_eq!(probe(&mut src).expect("probe"), Format::Aac);
    let mut dec = open_aac(&latm);
    let fmt = dec.get_pcm_format();
    assert_eq!((fmt.sample_rate, fmt.channels), (44_100, 2));
    let got = read_f32_exact(&mut dec, 4096, 2);

    let mut mp4 = audiodec_core::Mp4AacDecoder::new();
    mp4.open(Box::new(BytesSource::new(std::sync::Arc::from(HE_MP4))))
        .expect("he.mp4 open");
    let want = read_f32_exact(&mut mp4, 4096, 2);
    let max_diff = got
        .iter()
        .zip(&want)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    assert!(
        max_diff <= 1e-5,
        "AOT=5 LATM 与 MP4 解码偏差过大: {max_diff}"
    );
}

#[test]
fn latm_zero_signaling_sbr_prescan_doubles_rate() {
    // 配置写 LC 22,050 Hz / 2ch，但首帧带内 SBR；open 预扫必须识别非对齐 LATM payload。
    let frames = he_mp4_raw_frames(4);
    let latm = raw_frames_to_latm(&frames, 2, 7, 2, 4, 20);
    let mut dec = open_aac(&latm);
    let fmt = dec.get_pcm_format();
    assert_eq!((fmt.sample_rate, fmt.channels), (44_100, 2));
    let got = read_f32_exact(&mut dec, 2048, 2);
    assert!(got.iter().all(|v| v.is_finite()));
}

#[test]
fn latm_forward_skip_then_backward_seek_restarts() {
    // 1.7.0 回归：前向快路径跳过帧后 frame_start 必须同步前进，否则回到旧范围
    // 会被误判为前向、源已停在 EOF，read 恒 0（宿主冒烟发现）。
    let frames = he_mp4_raw_frames(32);
    let latm = raw_frames_to_latm(&frames, 5, 7, 2, 4, 20);
    let mut seq_dec = open_aac(&latm);
    let seq = read_f32_exact(&mut seq_dec, 4096, 2);

    let mut dec = open_aac(&latm);
    // 跨帧前向后回退到非 0 帧。
    assert_eq!(dec.seek(5000).expect("forward skip"), 5000);
    assert_eq!(dec.seek(100).expect("backward after forward skip"), 100);
    let got = read_f32_exact(&mut dec, 512, 2);
    let want = &seq[100 * 2..(100 + 512) * 2];
    let max_diff = got
        .iter()
        .zip(want)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    assert!(max_diff <= 1e-5, "前向跳过后回退 100 不一致: {max_diff}");

    // seek 超出末尾 clamp 到 EOF，再回退到非 0 帧与 0 帧。
    assert_eq!(dec.seek(1_000_000).expect("seek beyond end"), 65_536);
    let mut eof = [0.0f32; 8];
    assert_eq!(dec.read_f32(&mut eof).expect("EOF read"), 0);
    assert_eq!(dec.seek(1000).expect("backward after EOF"), 1000);
    let fmt = dec.get_pcm_format();
    assert_eq!((fmt.sample_rate, fmt.channels), (44_100, 2));
    let after = read_f32_exact(&mut dec, 256, 2);
    let want = &seq[1000 * 2..(1000 + 256) * 2];
    let max_diff = after
        .iter()
        .zip(want)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    assert!(max_diff <= 1e-5, "EOF 后回退 1000 不一致: {max_diff}");

    assert_eq!(dec.seek(1_000_000).expect("seek beyond end again"), 65_536);
    assert_eq!(dec.read_f32(&mut eof).expect("EOF read again"), 0);
    assert_eq!(dec.seek(0).expect("backward to 0 after EOF"), 0);
    let head = read_f32_exact(&mut dec, 64, 2);
    let max_diff = head
        .iter()
        .zip(&seq[..128])
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    assert!(max_diff <= 1e-5, "EOF 后回退 0 不一致: {max_diff}");
}

#[test]
fn latm_explicit_aot29_sets_ps_output_format_at_open() {
    // AOT=29：核心 22,050 Hz / 单声道，显式 PS → 输出 44,100 Hz / 2ch。
    let mut w = BitWriter::new();
    put_config_aot(&mut w, 29, 7, 1, 4, 2);
    put_payload_len(&mut w, 0);
    let body = w.finish();
    let mut stream = vec![
        0x56,
        0xE0 | ((body.len() >> 8) as u8 & 0x1F),
        (body.len() & 0xFF) as u8,
    ];
    stream.extend_from_slice(&body);
    let dec = open_aac(&stream);
    let fmt = dec.get_pcm_format();
    assert_eq!((fmt.sample_rate, fmt.channels), (44_100, 2));
}

#[test]
fn latm_he_aac_backward_seek_keeps_format_and_samples() {
    let frames = he_mp4_raw_frames(32);
    let latm = raw_frames_to_latm(&frames, 5, 7, 2, 4, 20);
    let mut src = BytesSource::new(std::sync::Arc::from(latm.clone()));
    assert_eq!(probe(&mut src).expect("probe"), Format::Aac);
    let mut dec = open_aac(&latm);
    let seq = read_f32_exact(&mut dec, 4096, 2);
    assert_eq!(dec.seek(100).expect("backward seek"), 100);
    let fmt = dec.get_pcm_format();
    assert_eq!((fmt.sample_rate, fmt.channels), (44_100, 2));
    let after = read_f32_exact(&mut dec, 1000, 2);
    let max_diff = after
        .iter()
        .zip(&seq[100 * 2..1100 * 2])
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    assert!(max_diff <= 1e-5, "回退 seek 后与顺序解码不一致: {max_diff}");
}

#[test]
fn latm_explicit_he_aac_nested_non_lc_is_profile_unsupported() {
    let mut w = BitWriter::new();
    put_config_aot(&mut w, 29, 7, 1, 4, 1); // nested AOT = 1（非 LC）
    put_payload_len(&mut w, 0);
    let body = w.finish();
    let mut stream = vec![
        0x56,
        0xE0 | ((body.len() >> 8) as u8 & 0x1F),
        (body.len() & 0xFF) as u8,
    ];
    stream.extend_from_slice(&body);
    let mut dec = AacDecoder::new();
    let err = dec
        .open(Box::new(BytesSource::new(std::sync::Arc::from(stream))))
        .err();
    assert_eq!(err, Some(DecodeError::AacProfileUnsupported));
    assert_eq!(
        err.expect("err").as_str(),
        "aac_profile_unsupported",
        "FFI reason_code 不得被上层吞掉"
    );
}

#[test]
fn latm_zero_signaling_sbr_backward_seek_keeps_doubled_rate() {
    // 零信令 LATM（配置 LC 22,050 Hz / 2ch，首帧带内 SBR）：回退 seek 触发 restart，
    // 预扫必须重新把输出规格定为 44,100 Hz / 2ch，样点与顺序解码一致。
    let frames = he_mp4_raw_frames(32);
    let latm = raw_frames_to_latm(&frames, 2, 7, 2, 4, 20);
    let mut dec = open_aac(&latm);
    assert_eq!(dec.get_pcm_format().sample_rate, 44_100);
    let seq = read_f32_exact(&mut dec, 4096, 2);
    assert_eq!(dec.seek(100).expect("backward seek"), 100);
    let fmt = dec.get_pcm_format();
    assert_eq!((fmt.sample_rate, fmt.channels), (44_100, 2));
    let after = read_f32_exact(&mut dec, 1000, 2);
    let max_diff = after
        .iter()
        .zip(&seq[100 * 2..1100 * 2])
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    assert!(max_diff <= 1e-5, "零信令回退 seek 后不一致: {max_diff}");
}

#[test]
fn latm_explicit_he_aac_config_drift_mid_stream_rejected() {
    // 首帧显式 AOT=5，后续帧换回 AOT=2（即使核心采样率/声道相同）：
    // SMC 比较必须包含新增的 sbr/ps 信令位，中途换配置明确 Unsupported。
    let frames = he_mp4_raw_frames(8);
    let mut stream = Vec::new();
    for (n, payload) in frames.iter().enumerate() {
        let mut w = BitWriter::new();
        if n == 0 {
            put_config_aot(&mut w, 5, 7, 2, 4, 2);
        } else {
            put_config_aot(&mut w, 2, 7, 2, 4, 2);
        }
        put_payload_len(&mut w, payload.len());
        put_bytes_unaligned(&mut w, payload);
        let body = w.finish();
        stream.push(0x56);
        stream.push(0xE0 | ((body.len() >> 8) as u8 & 0x1F));
        stream.push((body.len() & 0xFF) as u8);
        stream.extend_from_slice(&body);
    }
    let mut dec = open_aac(&stream);
    let (got, err) = read_all_f32(&mut dec);
    assert!(!got.is_empty(), "换配置前的首帧照常交付");
    assert_eq!(err, Some(DecodeError::Unsupported));
}

#[test]
fn latm_explicit_ps_config_drift_mid_stream_rejected() {
    // 首帧显式 AOT=29（PS），后续帧换回 AOT=2：即使空 payload 不产样点，
    // 配置比较也必须包含 ps_signaled，读到第二帧时明确 Unsupported。
    let mut stream = Vec::new();
    for n in 0..2u8 {
        let mut w = BitWriter::new();
        put_config_aot(&mut w, if n == 0 { 29 } else { 2 }, 7, 1, 4, 2);
        put_payload_len(&mut w, 0);
        let body = w.finish();
        stream.push(0x56);
        stream.push(0xE0 | ((body.len() >> 8) as u8 & 0x1F));
        stream.push((body.len() & 0xFF) as u8);
        stream.extend_from_slice(&body);
    }
    let mut dec = open_aac(&stream);
    let fmt = dec.get_pcm_format();
    assert_eq!((fmt.sample_rate, fmt.channels), (44_100, 2));
    let (got, err) = read_all_f32(&mut dec);
    assert!(got.is_empty());
    assert_eq!(err, Some(DecodeError::Unsupported));
}
