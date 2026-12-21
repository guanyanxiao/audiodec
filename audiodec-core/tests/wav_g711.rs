//! WAV 的 G.711 A-law / µ-law 用例（09 C-43）。
//!
//! 参考值来源：把 256 个码值按 `fmt tag = 6/7, bits = 8, block_align = 1` 装成 WAV，
//! 交给 ffmpeg 解成 `pcm_s16le` 得到的逐码表。重放脚本见 `tools/wavref/run_g711.sh`，
//! 因此本文件的 `*_TABLE` 是外部参照，不是自家实现的转写。

use std::sync::Arc;

use audiodec_core::{BytesSource, DecodeError, Decoder, SampleFormat, WavDecoder};

const ALAW_TABLE: [i16; 256] = [
    -5504, -5248, -6016, -5760, -4480, -4224, -4992, -4736, -7552, -7296, -8064, -7808, -6528,
    -6272, -7040, -6784, -2752, -2624, -3008, -2880, -2240, -2112, -2496, -2368, -3776, -3648,
    -4032, -3904, -3264, -3136, -3520, -3392, -22016, -20992, -24064, -23040, -17920, -16896,
    -19968, -18944, -30208, -29184, -32256, -31232, -26112, -25088, -28160, -27136, -11008, -10496,
    -12032, -11520, -8960, -8448, -9984, -9472, -15104, -14592, -16128, -15616, -13056, -12544,
    -14080, -13568, -344, -328, -376, -360, -280, -264, -312, -296, -472, -456, -504, -488, -408,
    -392, -440, -424, -88, -72, -120, -104, -24, -8, -56, -40, -216, -200, -248, -232, -152, -136,
    -184, -168, -1376, -1312, -1504, -1440, -1120, -1056, -1248, -1184, -1888, -1824, -2016, -1952,
    -1632, -1568, -1760, -1696, -688, -656, -752, -720, -560, -528, -624, -592, -944, -912, -1008,
    -976, -816, -784, -880, -848, 5504, 5248, 6016, 5760, 4480, 4224, 4992, 4736, 7552, 7296, 8064,
    7808, 6528, 6272, 7040, 6784, 2752, 2624, 3008, 2880, 2240, 2112, 2496, 2368, 3776, 3648, 4032,
    3904, 3264, 3136, 3520, 3392, 22016, 20992, 24064, 23040, 17920, 16896, 19968, 18944, 30208,
    29184, 32256, 31232, 26112, 25088, 28160, 27136, 11008, 10496, 12032, 11520, 8960, 8448, 9984,
    9472, 15104, 14592, 16128, 15616, 13056, 12544, 14080, 13568, 344, 328, 376, 360, 280, 264,
    312, 296, 472, 456, 504, 488, 408, 392, 440, 424, 88, 72, 120, 104, 24, 8, 56, 40, 216, 200,
    248, 232, 152, 136, 184, 168, 1376, 1312, 1504, 1440, 1120, 1056, 1248, 1184, 1888, 1824, 2016,
    1952, 1632, 1568, 1760, 1696, 688, 656, 752, 720, 560, 528, 624, 592, 944, 912, 1008, 976, 816,
    784, 880, 848,
];

const MULAW_TABLE: [i16; 256] = [
    -32124, -31100, -30076, -29052, -28028, -27004, -25980, -24956, -23932, -22908, -21884, -20860,
    -19836, -18812, -17788, -16764, -15996, -15484, -14972, -14460, -13948, -13436, -12924, -12412,
    -11900, -11388, -10876, -10364, -9852, -9340, -8828, -8316, -7932, -7676, -7420, -7164, -6908,
    -6652, -6396, -6140, -5884, -5628, -5372, -5116, -4860, -4604, -4348, -4092, -3900, -3772,
    -3644, -3516, -3388, -3260, -3132, -3004, -2876, -2748, -2620, -2492, -2364, -2236, -2108,
    -1980, -1884, -1820, -1756, -1692, -1628, -1564, -1500, -1436, -1372, -1308, -1244, -1180,
    -1116, -1052, -988, -924, -876, -844, -812, -780, -748, -716, -684, -652, -620, -588, -556,
    -524, -492, -460, -428, -396, -372, -356, -340, -324, -308, -292, -276, -260, -244, -228, -212,
    -196, -180, -164, -148, -132, -120, -112, -104, -96, -88, -80, -72, -64, -56, -48, -40, -32,
    -24, -16, -8, 0, 32124, 31100, 30076, 29052, 28028, 27004, 25980, 24956, 23932, 22908, 21884,
    20860, 19836, 18812, 17788, 16764, 15996, 15484, 14972, 14460, 13948, 13436, 12924, 12412,
    11900, 11388, 10876, 10364, 9852, 9340, 8828, 8316, 7932, 7676, 7420, 7164, 6908, 6652, 6396,
    6140, 5884, 5628, 5372, 5116, 4860, 4604, 4348, 4092, 3900, 3772, 3644, 3516, 3388, 3260, 3132,
    3004, 2876, 2748, 2620, 2492, 2364, 2236, 2108, 1980, 1884, 1820, 1756, 1692, 1628, 1564, 1500,
    1436, 1372, 1308, 1244, 1180, 1116, 1052, 988, 924, 876, 844, 812, 780, 748, 716, 684, 652,
    620, 588, 556, 524, 492, 460, 428, 396, 372, 356, 340, 324, 308, 292, 276, 260, 244, 228, 212,
    196, 180, 164, 148, 132, 120, 112, 104, 96, 88, 80, 72, 64, 56, 48, 40, 32, 24, 16, 8, 0,
];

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

fn wav(fmt: Vec<u8>, data: Vec<u8>) -> Vec<u8> {
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(b"WAVE");
    for (id, payload) in [(b"fmt ", &fmt), (b"data", &data)] {
        body.extend_from_slice(id);
        body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        body.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn open(bytes: Vec<u8>) -> Result<WavDecoder, DecodeError> {
    let mut d = WavDecoder::new();
    d.open(Box::new(BytesSource::new(Arc::from(bytes))))?;
    Ok(d)
}

#[test]
fn alaw_full_code_table_matches_reference() {
    let data: Vec<u8> = (0..=255u8).collect();
    let mut d = open(wav(fmt_pcm(6, 1, 8000, 8, 1), data)).expect("open alaw");
    assert_eq!(d.get_total_frames(), Some(256));

    // 对外位深按解码后的 16-bit 线性报（C-43）。
    let fmt = d.get_pcm_format();
    assert_eq!(fmt.bits_per_sample, 16);
    assert_eq!(fmt.valid_bits, 16);
    assert_eq!(fmt.sample_format, SampleFormat::Int);

    let mut buf = [0i16; 256];
    assert_eq!(d.read_i16(&mut buf).expect("read"), 256);
    assert_eq!(buf, ALAW_TABLE);
}

#[test]
fn mulaw_full_code_table_matches_reference() {
    let data: Vec<u8> = (0..=255u8).collect();
    let mut d = open(wav(fmt_pcm(7, 1, 8000, 8, 1), data)).expect("open mulaw");
    assert_eq!(d.get_total_frames(), Some(256));

    let mut buf = [0i16; 256];
    assert_eq!(d.read_i16(&mut buf).expect("read"), 256);
    assert_eq!(buf, MULAW_TABLE);
}

#[test]
fn g711_stereo_seek_and_f32_path() {
    // 两帧立体声：码值 (0x00,0x80) / (0x55,0xD5) / (0xAA,0x2A) / (0xFF,0x7F)
    let data = vec![0x00, 0x80, 0x55, 0xD5, 0xAA, 0x2A, 0xFF, 0x7F];
    let mut d = open(wav(fmt_pcm(7, 2, 16000, 8, 2), data)).expect("open mulaw stereo");
    assert_eq!(d.get_total_frames(), Some(4));

    let mut buf = [0i16; 4];
    assert_eq!(d.read_i16(&mut buf).expect("read"), 4);
    assert_eq!(
        buf,
        [
            MULAW_TABLE[0x00],
            MULAW_TABLE[0x80],
            MULAW_TABLE[0x55],
            MULAW_TABLE[0xD5]
        ]
    );

    // seek 回到帧 2，后续两帧按码表复现（不依赖解码历史）。
    assert_eq!(d.seek(2).expect("seek"), 2);
    assert_eq!(d.read_i16(&mut buf).expect("read"), 4);
    assert_eq!(
        buf,
        [
            MULAW_TABLE[0xAA],
            MULAW_TABLE[0x2A],
            MULAW_TABLE[0xFF],
            MULAW_TABLE[0x7F]
        ]
    );

    // f32 路径就是 i16 / 32768（C-05 的既有规则，不为 G.711 新开一条）。
    assert_eq!(d.seek(0).expect("seek"), 0);
    let mut fbuf = [0f32; 4];
    assert_eq!(d.read_f32(&mut fbuf).expect("read"), 4);
    assert_eq!(fbuf[0], f32::from(MULAW_TABLE[0x00]) / 32_768.0);
    assert_eq!(fbuf[1], f32::from(MULAW_TABLE[0x80]) / 32_768.0);
}

#[test]
fn g711_wrong_bits_and_non_4bit_adpcm_stay_unsupported() {
    // A-law 规范固定 8-bit 容器；写 16 一律拒绝，不猜。
    let e = match open(wav(fmt_pcm(6, 1, 8000, 16, 2), vec![0u8; 8])) {
        Ok(_) => panic!("16-bit alaw 必须拒绝"),
        Err(e) => e,
    };
    assert_eq!(e, DecodeError::Unsupported);

    // IMA ADPCM 自 C-53 起支持 4-bit；3-bit 仍在能力外。
    let e = match open(wav(fmt_pcm(0x11, 1, 8000, 3, 256), vec![0u8; 256])) {
        Ok(_) => panic!("3-bit adpcm 仍然能力外"),
        Err(e) => e,
    };
    assert_eq!(e, DecodeError::Unsupported);
}
