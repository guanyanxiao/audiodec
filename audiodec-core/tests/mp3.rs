//! MP3 帧层与元信息（07 第四编 4.1–4.5）。

use std::sync::Arc;

use audiodec_core::decoders::mp3::{
    id3v2_len, is_index_frame, parse_header, parse_vbr, ChannelMode, FrameHeader, Version,
};
use audiodec_core::{probe, AudioSource, BytesSource, DecodeError, Decoder, Format, Mp3Decoder};

/// MPEG-1 Layer III，128 kbps，44.1 kHz，立体声，无 padding。
fn hdr_m1_128_stereo() -> [u8; 4] {
    [0xFF, 0xFB, 0x90, 0x00]
}

#[test]
fn mpeg1_frame_len_and_side_info() {
    let h = FrameHeader::parse(hdr_m1_128_stereo()).expect("合法帧头");
    assert_eq!(h.version, Version::Mpeg1);
    assert_eq!(h.channel_mode, ChannelMode::Stereo);
    assert_eq!(h.bitrate_kbps, 128);
    assert_eq!(h.sample_rate, 44100);
    // 144 * 128000 / 44100 = 417.9 → 417，无 padding
    assert_eq!(h.frame_len, 417);
    assert_eq!(h.side_info_len, 32);
    assert_eq!(h.samples_per_frame, 1152);
    assert_eq!(h.channels(), 2);
    assert!(!h.crc_protected);
}

#[test]
fn padding_bit_extends_frame() {
    // b2 = 0x92：bit1 = padding
    let h = FrameHeader::parse([0xFF, 0xFB, 0x92, 0x00]).expect("合法帧头");
    assert_eq!(h.frame_len, 418);
}

#[test]
fn mono_side_info_is_17_bytes() {
    // b3 = 0xC0：channel_mode = mono
    let h = FrameHeader::parse([0xFF, 0xFB, 0x90, 0xC0]).expect("合法帧头");
    assert_eq!(h.channel_mode, ChannelMode::Mono);
    assert_eq!(h.side_info_len, 17);
    assert_eq!(h.channels(), 1);
}

#[test]
fn lsf_uses_576_samples_and_72_coefficient() {
    // MPEG-2 (version bits 10)，64 kbps，22.05 kHz，立体声
    let h = FrameHeader::parse([0xFF, 0xF3, 0x80, 0x00]).expect("合法帧头");
    assert_eq!(h.version, Version::Mpeg2);
    assert_eq!(h.bitrate_kbps, 64);
    assert_eq!(h.sample_rate, 22050);
    // 72 * 64000 / 22050 = 208.9 → 208
    assert_eq!(h.frame_len, 208);
    assert_eq!(h.samples_per_frame, 576);
    assert_eq!(h.side_info_len, 17);
}

#[test]
fn mpeg25_lowest_sample_rate() {
    // MPEG-2.5 (version bits 00)，8 kbps，8 kHz，单声道
    let h = FrameHeader::parse([0xFF, 0xE3, 0x18, 0xC0]).expect("合法帧头");
    assert_eq!(h.version, Version::Mpeg25);
    assert_eq!(h.sample_rate, 8000);
    assert_eq!(h.frame_len, 72);
    assert_eq!(h.side_info_len, 9);
}

#[test]
fn crc_flag_shifts_side_info() {
    // b1 = 0xFA：protection bit = 0 → 有 CRC
    let h = FrameHeader::parse([0xFF, 0xFA, 0x90, 0x00]).expect("合法帧头");
    assert!(h.crc_protected);
    assert_eq!(h.header_and_crc(), 6);
}

#[test]
fn rejects_non_layer3_free_format_and_reserved() {
    // Layer II（b1 位 2..1 = 10）
    assert!(FrameHeader::parse([0xFF, 0xFD, 0x90, 0x00]).is_err());
    // free-format（bitrate_idx = 0）：自 C-47 起可解析，帧长待定（0）
    let ff = FrameHeader::parse([0xFF, 0xFB, 0x00, 0x00]).expect("free-format 帧头合法");
    assert!(ff.free_format);
    assert_eq!(ff.frame_len, 0);
    assert_eq!(ff.sample_rate, 44100);
    // 非法码率（bitrate_idx = 1111）
    assert!(FrameHeader::parse([0xFF, 0xFB, 0xF0, 0x00]).is_err());
    // 保留采样率（sr_idx = 11）
    assert!(FrameHeader::parse([0xFF, 0xFB, 0x9C, 0x00]).is_err());
    // 保留版本（version bits 01）
    assert!(FrameHeader::parse([0xFF, 0xEB, 0x90, 0x00]).is_err());
    // 同步码不完整
    assert!(parse_header(&[0xFF, 0xFB, 0x90]).is_err());
    assert!(FrameHeader::parse([0xFE, 0xFB, 0x90, 0x00]).is_err());
}

#[test]
fn id3v2_syncsafe_length() {
    // size = 0x80,0x00,0x00,0x00 → 非法（最高位为 1）
    assert!(id3v2_len(&[b'I', b'D', b'3', 4, 0, 0, 0x80, 0, 0, 0]).is_none());
    // 普通标签：size bytes 00 00 00 0A → 10 + 10 = 20
    let len = id3v2_len(&[b'I', b'D', b'3', 4, 0, 0, 0x00, 0x00, 0x00, 0x0A]).expect("合法标签");
    assert_eq!(len, 20);
    // footer 标志位：v2.4 再加 10
    let len = id3v2_len(&[b'I', b'D', b'3', 4, 0, 0x10, 0x00, 0x00, 0x00, 0x0A]).expect("合法标签");
    assert_eq!(len, 30);
    // 05 T116：v2.3 的 0x10 是 experimental，不是 footer，不得多加 10 字节
    let len = id3v2_len(&[b'I', b'D', b'3', 3, 0, 0x10, 0x00, 0x00, 0x00, 0x0A]).expect("合法标签");
    assert_eq!(len, 20);
    // 只认版本 2/3/4；头不足 10 字节的 ID3 前缀按损坏标签拒绝
    assert!(id3v2_len(&[b'I', b'D', b'3', 5, 0, 0, 0x00, 0x00, 0x00, 0x0A]).is_none());
    assert!(id3v2_len(&[b'I', b'D', b'3', 3]).is_none());
    // 非 ID3：返回 0（可跳 0 字节），不是 None。
    assert_eq!(id3v2_len(&[0xFF, 0xFB, 0x90, 0x00]), Some(0));
}

/// 构造一帧：帧头 + side info，`Xing`/`LAME` 等索引信息落在 side info 之后的 ancillary 区。
fn frame_with_ancillary(header: [u8; 4], fill: impl Fn(&mut [u8])) -> Vec<u8> {
    let h = FrameHeader::parse(header).expect("合法帧头");
    let mut frame = vec![0u8; h.frame_len];
    frame[..4].copy_from_slice(&header);
    let base = h.header_and_crc() + h.side_info_len;
    fill(&mut frame[base..]);
    frame
}

#[test]
fn xing_with_lame_delay_and_padding() {
    let header = hdr_m1_128_stereo();
    let h = FrameHeader::parse(header).expect("合法帧头");
    let frame = frame_with_ancillary(header, |side| {
        // flags = frames | bytes
        side[..4].copy_from_slice(b"Xing");
        side[4..8].copy_from_slice(&0x0000_0003u32.to_be_bytes());
        side[8..12].copy_from_slice(&1234u32.to_be_bytes()); // frames
        side[12..16].copy_from_slice(&500_000u32.to_be_bytes()); // bytes
                                                                 // 扩展块紧跟其后
        let tag = &mut side[16..];
        tag[..9].copy_from_slice(b"LAME3.100");
        // 第 21..23 字节（LAME tag 规范的 delay/padding 各 12 位）：存 576 与 1105
        tag[21] = 0x24;
        tag[22] = 0x04;
        tag[23] = 0x51;
    });
    let tag = parse_vbr(&frame, h).expect("有索引");
    assert_eq!(tag.total_frames, Some(1234));
    assert!(tag.has_lame);
    // 文件里存的是编码器一侧的值，播放端要补解码器延迟 529（C-41）
    assert_eq!(tag.delay, 576 + 529);
    assert_eq!(tag.padding, 1105 - 529);
    // 可播放帧数 = 1234*1152 - (576+529) - (1105-529)
    assert_eq!(tag.playable_frames(1152), Some(1_234 * 1152 - 1105 - 576));
}

/// ffmpeg 写的扩展块标识是 `Lavc`，不是 `LAME`；按"首字节非 0"识别（C-41）。
#[test]
fn lavc_extension_is_recognised() {
    let header = hdr_m1_128_stereo();
    let h = FrameHeader::parse(header).expect("合法帧头");
    let frame = frame_with_ancillary(header, |side| {
        side[..4].copy_from_slice(b"Info");
        side[4..8].copy_from_slice(&0x0000_0003u32.to_be_bytes());
        side[8..12].copy_from_slice(&40u32.to_be_bytes());
        side[12..16].copy_from_slice(&0x42EFu32.to_be_bytes());
        let tag = &mut side[16..];
        tag[..8].copy_from_slice(b"Lavc58.1");
        tag[21] = 0x24;
        tag[22] = 0x05;
        tag[23] = 0x7C;
    });
    let tag = parse_vbr(&frame, h).expect("有索引");
    assert!(tag.has_lame);
    assert_eq!(tag.delay, 1105);
    assert_eq!(tag.padding, 875);
}

#[test]
fn xing_without_lame_leaves_trim_zero() {
    let header = hdr_m1_128_stereo();
    let h = FrameHeader::parse(header).expect("合法帧头");
    let frame = frame_with_ancillary(header, |side| {
        side[..4].copy_from_slice(b"Info");
        side[4..8].copy_from_slice(&0x0000_0001u32.to_be_bytes());
        side[8..12].copy_from_slice(&777u32.to_be_bytes());
    });
    let tag = parse_vbr(&frame, h).expect("有索引");
    assert_eq!(tag.total_frames, Some(777));
    assert!(!tag.has_lame);
    assert_eq!(tag.delay, 0);
    assert_eq!(tag.padding, 0);
}

#[test]
fn vbri_is_recognised_at_fixed_offset() {
    let header = hdr_m1_128_stereo();
    let h = FrameHeader::parse(header).expect("合法帧头");
    let mut frame = frame_with_ancillary(header, |_| {});
    // VBRI 固定在帧头后 32 字节
    frame[36..40].copy_from_slice(b"VBRI");
    frame[50..54].copy_from_slice(&5000u32.to_be_bytes());
    let tag = parse_vbr(&frame, h).expect("有索引");
    assert_eq!(tag.total_frames, Some(5000));
    assert!(!tag.has_lame);
}

/// C-46 反例：单声道 side_info 只有 17 B，按"侧信息之后"找 VBRI 会落到 21 而不是 36。
#[test]
fn vbri_found_in_mono_frame_where_side_info_shifts() {
    let header = [0xFF, 0xFB, 0x90, 0xC0]; // MPEG-1，128 kbps，44.1 kHz，单声道
    let h = FrameHeader::parse(header).expect("合法帧头");
    assert_eq!(h.side_info_len, 17);
    let mut frame = frame_with_ancillary(header, |_| {});
    frame[36..40].copy_from_slice(b"VBRI");
    frame[50..54].copy_from_slice(&42u32.to_be_bytes());
    let tag = parse_vbr(&frame, h).expect("单声道 VBRI 也应认出");
    assert_eq!(tag.total_frames, Some(42));
    assert!(is_index_frame(&frame, h));
}

/// T104：VBRI 的首帧是索引帧，不含音频，必须整帧跳过，否则交付恒比 `total_frames` 多一帧。
#[test]
fn vbri_index_frame_is_skipped() {
    let header = hdr_m1_128_stereo();
    let h = FrameHeader::parse(header).expect("合法帧头");
    let mut bytes = vec![0u8; h.frame_len];
    bytes[..4].copy_from_slice(&header);
    bytes[36..40].copy_from_slice(b"VBRI");
    bytes[40..42].copy_from_slice(&1u16.to_be_bytes());
    bytes[50..54].copy_from_slice(&3u32.to_be_bytes());
    for _ in 0..3 {
        let mut f = vec![0u8; h.frame_len];
        f[..4].copy_from_slice(&header);
        bytes.extend_from_slice(&f);
    }

    let mut d = Mp3Decoder::new();
    d.open(Box::new(BytesSource::new(Arc::from(bytes))))
        .expect("open");
    assert_eq!(d.get_total_frames(), Some(3 * 1152));
    let mut buf = vec![0.0f32; 1152 * 2];
    let mut got = 0u64;
    loop {
        let n = d.read_f32(&mut buf).expect("read");
        if n == 0 {
            break;
        }
        got += (n / 2) as u64; // read_f32 返回交织样点数，2 声道要除回去
    }
    assert_eq!(got, 3 * 1152, "索引帧不得计入交付样点");
}

#[test]
fn no_index_means_unknown_total() {
    let header = hdr_m1_128_stereo();
    let h = FrameHeader::parse(header).expect("合法帧头");
    let frame = frame_with_ancillary(header, |_| {});
    assert!(parse_vbr(&frame, h).is_none(), "无索引应为 None");
}

/// T95：`open()` 的补读段必须把缓冲起点对齐到帧头，否则 Xing 索引静默丢失。
#[test]
fn open_reports_total_frames_from_xing() {
    let header = hdr_m1_128_stereo();
    let h = FrameHeader::parse(header).expect("合法帧头");
    let mut frame = vec![0u8; h.frame_len];
    frame[..4].copy_from_slice(&header);
    let idx = h.header_and_crc() + h.side_info_len;
    frame[idx..idx + 4].copy_from_slice(b"Xing");
    frame[idx + 4..idx + 8].copy_from_slice(&1u32.to_be_bytes()); // flags: frames 有效
    frame[idx + 8..idx + 12].copy_from_slice(&40u32.to_be_bytes());
    let mut d = Mp3Decoder::new();
    d.open(Box::new(BytesSource::new(Arc::from(&frame[..]))))
        .expect("打开");
    assert_eq!(d.get_total_frames(), Some(40 * 1152));
}

#[test]
fn probe_detects_raw_mp3() {
    let raw = [0xFF, 0xFB, 0x90, 0x00, 0x00, 0x00];
    let mut src = BytesSource::new(Arc::from(&raw[..]));
    assert_eq!(probe(&mut src).expect("识别"), Format::Mp3);
    // 探测不得推进游标
    assert_eq!(src.position(), 0);
}

#[test]
fn probe_skips_id3v2_then_detects() {
    let mut data = vec![b'I', b'D', b'3', 4, 0, 0, 0x00, 0x00, 0x00, 0x0A];
    data.extend_from_slice(&[0u8; 10]);
    data.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    let mut src = BytesSource::new(Arc::from(&data[..]));
    assert_eq!(probe(&mut src).expect("识别"), Format::Mp3);
    assert_eq!(src.position(), 0);
}

#[test]
fn probe_rejects_oversized_id3() {
    // size = 0x7F,0x7F,0x7F,0x7F = 268435455 > 1MB
    let data = [b'I', b'D', b'3', 4, 0, 0, 0x7F, 0x7F, 0x7F, 0x7F];
    let mut src = BytesSource::new(Arc::from(&data[..]));
    assert_eq!(probe(&mut src), Err(DecodeError::Unsupported));
}

#[test]
fn probe_id3_then_non_audio_is_rejected() {
    // 09 C-52 负例：ID3 后接随机字节 / WAV magic / 截断标签 → 不得误判为 MP3 或 AAC
    let mut tag = vec![b'I', b'D', b'3', 3, 0, 0, 0x00, 0x00, 0x00, 0x0A];
    tag.extend_from_slice(&[0u8; 10]);
    let mut random = tag.clone();
    random.extend_from_slice(&[0x12, 0x34, 0x56, 0x78].repeat(16));
    assert_eq!(
        probe(&mut BytesSource::new(Arc::from(&random[..]))),
        Err(DecodeError::Unsupported)
    );
    let mut wav = tag.clone();
    wav.extend_from_slice(b"RIFF\x24\x08\x00\x00WAVEfmt ");
    assert_eq!(
        probe(&mut BytesSource::new(Arc::from(&wav[..]))),
        Err(DecodeError::Unsupported)
    );
    // 标签声明 10 字节但文件内不足：ID3 后 EOF/截断 → Unsupported，不 panic
    let truncated = [
        b'I', b'D', b'3', 3, 0, 0, 0x00, 0x00, 0x00, 0x0A, 0x00, 0x00,
    ];
    assert_eq!(
        probe(&mut BytesSource::new(Arc::from(&truncated[..]))),
        Err(DecodeError::Unsupported)
    );
}

#[test]
fn probe_id3_v23_experimental_flag_does_not_shift_offset() {
    // 05 T116：v2.3 flags 0x10（experimental）不得被当 footer 多跳 10 字节
    let mut data = vec![b'I', b'D', b'3', 3, 0, 0x10, 0x00, 0x00, 0x00, 0x0A];
    data.extend_from_slice(&[0u8; 10]);
    data.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00, 0, 0, 0, 0]);
    let mut src = BytesSource::new(Arc::from(&data[..]));
    assert_eq!(probe(&mut src).expect("识别"), Format::Mp3);
}

#[test]
fn probe_rejects_random_bytes() {
    let data = [0u8; 64];
    let mut src = BytesSource::new(Arc::from(&data[..]));
    assert_eq!(probe(&mut src), Err(DecodeError::Unsupported));
}

/// fuzz 回归（C-31）：大值区带表耗尽时必须终止；修复前此输入会死循环。
#[test]
fn huffman_terminates_when_band_table_exhausted() {
    let data: std::sync::Arc<[u8]> =
        std::sync::Arc::from(&include_bytes!("data/hang_c2e33f69.mp3")[..]);
    let mut dec = Mp3Decoder::new();
    dec.open(Box::new(BytesSource::new(data))).expect("open");
    let mut buf = [0i16; 4608];
    let n = dec.read_i16(&mut buf).expect("read");
    assert!(n > 0);
}

// ---- seek（05 T30/T35、09 C-38）----

const SEEKS_SEEDS: [(&str, &[u8]); 4] = [
    ("t.mp3", include_bytes!("../../fuzz/seeds/mp3_decode/t.mp3")),
    (
        "t_c.mp3",
        include_bytes!("../../fuzz/seeds/mp3_decode/t_c.mp3"),
    ),
    (
        "t_d.mp3",
        include_bytes!("../../fuzz/seeds/mp3_decode/t_d.mp3"),
    ),
    (
        "t_e.mp3",
        include_bytes!("../../fuzz/seeds/mp3_decode/t_e.mp3"),
    ),
];

fn open_mp3(data: &[u8]) -> Mp3Decoder {
    let mut d = Mp3Decoder::new();
    d.open(Box::new(BytesSource::new(Arc::from(data))))
        .expect("打开");
    d
}

fn decode_all(data: &[u8]) -> (Vec<f32>, usize, usize) {
    let mut d = open_mp3(data);
    let fmt = d.get_pcm_format();
    let nch = usize::from(fmt.channels).max(1);
    let spf = if fmt.sample_rate < 32_000 { 576 } else { 1152 };
    let mut all = Vec::new();
    let mut buf = vec![0.0f32; 4096];
    loop {
        let n = d.read_f32(&mut buf).expect("读");
        if n == 0 {
            break;
        }
        all.extend_from_slice(&buf[..n]);
    }
    (all, nch, spf)
}

/// 02 4.3（T101）：容量不足一帧 → InvalidArg；返回值必为声道数整数倍，尾部残余不得写入。
#[test]
fn read_buffer_smaller_than_frame_is_invalid_arg() {
    let data = include_bytes!("../../fuzz/seeds/mp3_decode/t.mp3");
    let mut d = open_mp3(data);
    let channels = usize::from(d.get_pcm_format().channels);
    assert!(channels >= 2, "该样本必须是多声道，否则用例无意义");

    let mut one = [0.0f32; 1];
    assert_eq!(
        d.read_f32(&mut one).expect_err("容量 < channels 必须拒绝"),
        DecodeError::InvalidArg
    );
    assert_eq!(one, [0.0], "拒绝时不得写入任何字节");
    assert_eq!(d.get_position(), 0);

    // 容量 = channels + 1：只允许写满一帧，多出来的那个元素保持原值。
    let mut overflow = vec![9.0f32; channels + 1];
    let n = d.read_f32(&mut overflow).expect("读");
    assert_eq!(n % channels, 0, "返回值必须是声道数整数倍");
    assert_eq!(n, channels);
    assert_eq!(overflow[channels], 9.0, "尾部残余不得写入");
}

/// T102/T103：`total_frames` 必须等于实际交付帧数，末尾 `position` 落在 total 上。
#[test]
fn total_frames_matches_delivered_frames() {
    for (name, data) in SEEKS_SEEDS {
        let (all, nch, _spf) = decode_all(data);
        let frames = (all.len() / nch) as u64;
        let mut d = open_mp3(data);
        let total = d.get_total_frames().expect("这些种子都有 Xing/Info 索引");
        assert_eq!(total, frames, "{name}：total_frames 与交付帧数不一致");
        let mut buf = vec![0.0f32; 4096];
        while d.read_f32(&mut buf).expect("读") > 0 {}
        assert_eq!(
            d.get_position(),
            total,
            "{name}：EOF 处 position 应等于 total"
        );
    }
}

/// 落点后第 2 帧起逐位相同，落点帧 ≤1e-5（09 C-38：QMF 跨帧历史占 1 帧）。
#[test]
fn decoder_seek_matches_sequential_on_every_seed() {
    for (name, data) in SEEKS_SEEDS {
        let (all, nch, spf) = decode_all(data);
        let frames = (all.len() / nch) as u64;
        // 边界：0（索引帧之后第一个可播放样点）、第一个音频帧、中段、末帧、末帧前一帧（09 C-41）。
        let landings = [
            0,
            spf as u64,
            spf as u64 + 1,
            1500,
            frames / 2,
            frames.saturating_sub(1),
            frames.saturating_sub(2000),
        ];
        for want in landings {
            let mut d = open_mp3(data);
            let actual = d
                .seek(want)
                .unwrap_or_else(|e| panic!("{name} seek({want}): {e:?}"));
            assert_eq!(actual, want, "{name} 落点");
            let mut got = Vec::new();
            let mut buf = vec![0.0f32; 4096];
            loop {
                let n = d.read_f32(&mut buf).expect("读");
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
            }
            assert_tail_matches(name, want, &got, &all, actual, nch, spf);
        }
    }
}

/// 09 C-38：落点帧逐采样 ≤1e-5；落点之后第 2 帧起 `f32` 位模式逐位相同。
fn assert_tail_matches(
    name: &str,
    want: u64,
    got: &[f32],
    all: &[f32],
    actual: u64,
    nch: usize,
    spf: usize,
) {
    let start = usize::try_from(actual).unwrap() * nch;
    assert_eq!(got.len(), all.len() - start, "{name} seek({want}) 长度");
    let warm = 2 * spf * nch;
    for (i, (&g, &s)) in got.iter().zip(all[start..].iter()).enumerate() {
        if i < warm {
            assert!(
                (g - s).abs() <= 1e-5,
                "{name} seek({want}) 落点帧第 {i} 个样点差 {}",
                (g - s).abs()
            );
        } else {
            assert_eq!(
                g.to_bits(),
                s.to_bits(),
                "{name} seek({want}) 第 {i} 个样点不逐位相等"
            );
        }
    }
}

#[test]
fn decoder_seek_past_end_clamps_to_total() {
    let (_, data) = SEEKS_SEEDS[0];
    let mut d = open_mp3(data);
    let total = d.get_total_frames().expect("Xing 时长");
    assert_eq!(d.seek(total + 1000).expect("越界 seek"), total);
    let mut eof = [0.0f32; 8];
    assert_eq!(d.read_f32(&mut eof).expect("EOF"), 0);
    // clamp 到 EOF 后仍必须能回退（09 C-55 裁定 1 的同类回归）。
    assert_eq!(d.seek(0).expect("EOF 后回退"), 0);
    assert_eq!(d.get_position(), 0);
    assert!(d.read_f32(&mut eof).expect("回退后读取") > 0);
}

#[test]
fn decoder_forward_only_on_stream_source() {
    let mut rest = SEEKS_SEEDS[0].1.to_vec();
    let src = audiodec_core::StreamSource::new(Box::new(move |buf: &mut [u8]| {
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        rest.drain(..n);
        Ok(n)
    }));
    let mut d = Mp3Decoder::new();
    d.open(Box::new(src)).expect("打开流");
    // 不可 seek：首帧走 `pending` 分支，不解析 Xing/LAME，索引帧与 delay 都不裁（09 C-41 已知边界）。
    assert_eq!(
        d.get_total_frames(),
        None,
        "不可 seek 的流不解析索引，长度未知"
    );
    let mut buf = vec![0.0f32; 4096];
    assert!(d.read_f32(&mut buf).expect("读") > 0);
    assert_eq!(d.seek(0), Err(DecodeError::Unsupported));
    let fwd = d.seek(5000).expect("前向 seek");
    assert_eq!(fwd, 5000);
}

// ---- free-format（09 C-47）----

/// 造 free-format 流：每帧 `len` 字节、码率索引 0，载荷全零（解出静音）。
fn free_format_stream(len: usize, frames: usize) -> Vec<u8> {
    let header = [0xFFu8, 0xFB, 0x00, 0x00];
    let mut out = Vec::with_capacity(len * frames);
    for _ in 0..frames {
        out.extend_from_slice(&header);
        out.resize(out.len() + len - 4, 0);
    }
    out
}

fn decode_frames(data: Vec<u8>) -> (Option<u64>, u64) {
    let mut d = Mp3Decoder::new();
    d.open(Box::new(BytesSource::new(Arc::from(data))))
        .expect("open");
    let total = d.get_total_frames();
    let mut buf = vec![0.0f32; 1152 * 2];
    let mut got = 0u64;
    loop {
        let n = d.read_f32(&mut buf).expect("read");
        if n == 0 {
            break;
        }
        got += (n / 2) as u64;
    }
    (total, got)
}

#[test]
fn free_format_len_comes_from_sync_gap() {
    for len in [500usize, 1001, 1440] {
        let (_, got) = decode_frames(free_format_stream(len, 4));
        assert_eq!(got, 4 * 1152, "帧长 {len}：四帧都要解出来");
    }
}

#[test]
fn free_format_probe_recognises_stream() {
    let mut src = BytesSource::new(Arc::from(free_format_stream(500, 4)));
    assert_eq!(probe(&mut src).expect("probe"), Format::Mp3);
}

#[test]
fn free_format_inconsistent_spacing_rejected() {
    // 首帧 500、第二帧 520：第三个同步字不在 帧首+2×500，必须拒绝而不是硬解。
    let mut data = free_format_stream(500, 1);
    let second = free_format_stream(520, 1);
    data.extend_from_slice(&second);
    data.extend_from_slice(&free_format_stream(500, 2));
    let mut d = Mp3Decoder::new();
    let err = d
        .open(Box::new(BytesSource::new(Arc::from(data))))
        .expect_err("间距不自洽必须拒绝");
    assert_eq!(err, DecodeError::InvalidData);
}

#[test]
fn free_format_short_frame_len_is_invalid_data() {
    // CI fuzz 抓到的回归：free-format 间距短到装不下帧头（5 字节）时，
    // `payload_start > len` 会落到 Internal；必须归为输入坏（InvalidData）或干净结束。
    let mut data = Vec::new();
    for _ in 0..3 {
        data.extend_from_slice(&[0xFF, 0xFB, 0x03, 0x03]);
        data.push(0x00);
    }
    data.extend_from_slice(&[0xFF, 0xFB, 0x03, 0x03, 0x4F]);
    let mut d = Mp3Decoder::new();
    let mut buf = vec![0.0f32; 1152 * 2];
    match d.open(Box::new(BytesSource::new(Arc::from(data)))) {
        Ok(()) => loop {
            match d.read_f32(&mut buf) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => {
                    assert_ne!(e, DecodeError::Internal, "坏输入不得报 Internal：{e:?}");
                    break;
                }
            }
        },
        Err(e) => assert_ne!(e, DecodeError::Internal, "坏输入不得报 Internal：{e:?}"),
    }
}

#[test]
fn free_format_on_stream_source_unsupported() {
    // 不可 seek 时无法回退重解，free-format 只能明确拒绝（不是部分解码）。
    let mut rest = free_format_stream(500, 4);
    let src = audiodec_core::StreamSource::new(Box::new(move |buf: &mut [u8]| {
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        rest.drain(..n);
        Ok(n)
    }));
    let mut d = Mp3Decoder::new();
    assert_eq!(d.open(Box::new(src)).err(), Some(DecodeError::Unsupported));
}

// ---- 坏帧重同步（05 T23/T97）----

fn frame_offsets(data: &[u8]) -> Vec<usize> {
    let mut v = Vec::new();
    let mut off = 45; // 本仓种子的 ID3v2 标签长度
    while off + 4 <= data.len() {
        let Ok(h) = parse_header(&data[off..]) else {
            break;
        };
        v.push(off);
        off += h.frame_len;
    }
    v
}

#[test]
fn decoder_resyncs_after_garbage_between_frames() {
    let data = SEEKS_SEEDS[0].1;
    let (all, nch, _) = decode_all(data);
    let offs = frame_offsets(data);
    assert!(offs.len() > 10, "种子帧数不足");
    let cut = offs[6];
    let mut broken = data[..cut].to_vec();
    broken.extend_from_slice(&[0u8; 16]);
    broken.extend_from_slice(&data[cut..]);

    let mut d = open_mp3(&broken);
    let mut got = Vec::new();
    let mut buf = vec![0.0f32; 4096];
    loop {
        let n = d.read_f32(&mut buf).expect("重同步后不该报错");
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
    }
    assert_eq!(got.len(), all.len(), "插垃圾不应丢帧或补帧");
    assert_eq!(
        d.get_position(),
        (got.len() / nch) as u64,
        "重同步不得把垃圾字节计入 position"
    );
    let tail = 8192.min(got.len());
    for (i, (&g, &s)) in got[got.len() - tail..]
        .iter()
        .zip(all[all.len() - tail..].iter())
        .enumerate()
    {
        assert_eq!(g.to_bits(), s.to_bits(), "尾部第 {i} 个样点应逐位相同");
    }
}

#[test]
fn decoder_stops_after_unrecoverable_garbage() {
    let data = SEEKS_SEEDS[0].1;
    let offs = frame_offsets(data);
    // 从第一个音频帧起（跳过 Xing/Info 索引帧，索引帧本身不产出音频，T102）
    let mut broken = data[offs[1]..offs[2]].to_vec();
    broken.extend_from_slice(&vec![0u8; 64 * 1024]);

    let mut d = open_mp3(&broken);
    let mut got = 0usize;
    let mut buf = vec![0.0f32; 4096];
    loop {
        let n = d.read_f32(&mut buf).expect("扫不到同步字按流结束");
        if n == 0 {
            break;
        }
        got += n;
    }
    assert!(got > 0, "首帧应解出");
    assert_eq!(got, 1152 * 2, "64 KiB 垃圾内无可同步帧，只应输出首帧");
}

#[test]
fn decoder_seek_backwards_after_playback() {
    let (name, data) = SEEKS_SEEDS[0];
    let (all, nch, spf) = decode_all(data);
    let mut d = open_mp3(data);
    let mut buf = vec![0.0f32; 2 * 5000];
    let mut played = 0usize;
    while played < 20_000 {
        let n = d.read_f32(&mut buf).expect("读");
        if n == 0 {
            break;
        }
        played += n / nch;
    }
    assert!(played >= 20_000);
    // 回退：必须走"重扫帧头 → 冷启动 → 预热"路径，不能沿用当前滤波历史。
    assert_eq!(d.seek(5000), Ok(5000));
    let mut got = Vec::new();
    loop {
        let n = d.read_f32(&mut buf).expect("读");
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
    }
    assert_tail_matches(name, 5000, &got, &all, 5000, nch, spf);
}

/// 去掉首帧里的 Xing/Info 索引块，等价于"编码器没写索引"的流（A 的既定语义：长度未知）。
fn strip_index(data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    let first = frame_offsets(data)[0];
    let end = first + parse_header(&data[first..]).expect("首帧头").frame_len;
    for tag in [b"Xing".as_slice(), b"Info".as_slice()] {
        if let Some(pos) = out[first..end]
            .windows(4)
            .position(|w| w == tag)
            .map(|p| first + p)
        {
            out[pos..pos + 4].fill(0);
        }
    }
    out
}

/// 09 C-38 / A 的既定语义：无索引样本（无 Xing/VBRI）总长恒 `None`，
/// 且重同步的字节级扫描不得推进 position（position 只由已输出样点驱动）。
#[test]
fn garbage_keeps_total_unknown_and_position_untouched() {
    let (name, data) = SEEKS_SEEDS[0];
    let clean = strip_index(data);
    assert_eq!(
        open_mp3(&clean).get_total_frames(),
        None,
        "{name} 去索引后长度未知"
    );
    let (all, nch, _) = decode_all(&clean);
    let offs = frame_offsets(&clean);
    assert!(offs.len() > 10, "{name} 帧数不足");

    let cut = offs[6];
    let mut broken = clean[..cut].to_vec();
    broken.extend_from_slice(&[0u8; 16]);
    broken.extend_from_slice(&clean[cut..]);

    let mut d = open_mp3(&broken);
    assert_eq!(d.get_total_frames(), None, "{name} 无索引时长度未知");
    let mut got = Vec::new();
    let mut buf = vec![0.0f32; 4096];
    loop {
        let n = d.read_f32(&mut buf).expect("重同步后不该报错");
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
        // 扫描期间 position 只能等于已输出样点数，不能因读字节而前移。
        assert_eq!(
            d.get_position(),
            u64::try_from(got.len() / nch).unwrap(),
            "{name} position 被扫描推进"
        );
    }
    assert_eq!(got.len(), all.len(), "{name} 插垃圾不应丢帧");
    assert_eq!(d.get_total_frames(), None, "{name} 解码后仍未知");
}

/// 09 C-30/07：同一码流内采样率或声道数变化是坏流，必须按 `InvalidData` 拒绝。
///
/// 回归自 fuzz：此前 `decode_attempt` 会把 `pcm_fmt` 更新成后一帧的头，
/// 而 `pcm` 仍按首帧尺寸分配，`seek` 据此算出越界偏移并返回 `Internal`
/// （把输入问题报成内部错误，等于把"恶意输入能触发 Internal"写进 ABI 契约）。
#[test]
fn mixed_stream_headers_rejected_and_seek_stays_classified() {
    let data = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/mp3/mixed_header_sr_ch.mp3"
    ))
    .expect("回归样本必须存在");
    let mut d = open_mp3(&data);
    let total = d.get_total_frames();
    let mut buf = vec![0.0f32; 4096];
    let mut err = None;
    for _ in 0..64 {
        match d.read_f32(&mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                err = Some(e);
                break;
            }
        }
    }
    // 两种收尾都合法：重同步在 64 KiB 内找不到自洽帧就按流结束（09 C-31），
    // 或者连续失败到上限报 `InvalidData`；不许是 `Internal`，更不许 panic。
    match err {
        None | Some(DecodeError::InvalidData) => {}
        Some(e) => panic!("坏流只许按流结束或 InvalidData 收尾，收到 {e:?}"),
    }

    // seek 在坏流上只许"钳到末尾"或返回可分类错误，不许 Internal/panic。
    let mut d = open_mp3(&data);
    for target in [u64::MAX / 2, total.unwrap_or(1).saturating_sub(1), 0, 1] {
        match d.seek(target) {
            Ok(_) => {}
            Err(e) => assert!(
                matches!(
                    e,
                    DecodeError::InvalidData | DecodeError::Unsupported | DecodeError::NotOpen
                ),
                "seek 返回了不该出现的错误: {e:?}"
            ),
        }
    }
}
