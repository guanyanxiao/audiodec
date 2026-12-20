//! ALAC（09 C-50）：与 ffmpeg 解码结果逐字节对拍。
//!
//! `data/mp4/a.s16le` 是 ffmpeg 4.4.2 解 `a.m4a` 的裸 PCM，且与源 WAV 的 PCM
//! **逐字节一致**（无损），所以这个比对同时钉住"解码正确"和"无损"。
//! `data/mp4/c.s32le` 是 24 bit 样本的 ffmpeg 解码结果（左对齐到 32 bit）。

use std::sync::Arc;

use audiodec_core::decoders::alac::AlacDecoder;
use audiodec_core::{AudioSource, BytesSource, Decoder};

const A_M4A: &[u8] = include_bytes!("data/mp4/a.m4a");
const A_S16LE: &[u8] = include_bytes!("data/mp4/a.s16le");
const C_M4A: &[u8] = include_bytes!("data/mp4/c.m4a");
const C_S32LE: &[u8] = include_bytes!("data/mp4/c.s32le");

fn source(bytes: &'static [u8]) -> Box<dyn AudioSource + Send> {
    Box::new(BytesSource::new(Arc::from(bytes)))
}

/// 连续读到底，返回交织 `i16`。
fn read_all_i16(dec: &mut AlacDecoder, channels: usize) -> Vec<i16> {
    let mut out = Vec::new();
    let mut buf = vec![0i16; channels * 1024];
    loop {
        let n = dec.read_i16(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    out
}

#[test]
fn alac_16bit_matches_source_pcm() {
    let mut dec = AlacDecoder::new();
    dec.open(source(A_M4A)).unwrap();
    let fmt = dec.get_pcm_format();
    assert_eq!(fmt.sample_rate, 44_100);
    assert_eq!(fmt.channels, 2);
    assert_eq!(fmt.bits_per_sample, 16);
    assert_eq!(dec.get_total_frames(), Some(88_200));

    let pcm = read_all_i16(&mut dec, 2);
    let want: Vec<i16> = A_S16LE
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c))
        .collect();
    assert_eq!(pcm.len(), want.len(), "样点数不一致");
    assert_eq!(pcm.len(), 88_200 * 2);
    let mut first_diff = None;
    for (i, (a, b)) in pcm.iter().zip(want.iter()).enumerate() {
        if a != b {
            first_diff = Some((i, *a, *b));
            break;
        }
    }
    assert_eq!(first_diff, None, "首个不一致样本");
    assert_eq!(dec.get_position(), 88_200);
}

#[test]
fn alac_24bit_matches_reference() {
    let mut dec = AlacDecoder::new();
    dec.open(source(C_M4A)).unwrap();
    let fmt = dec.get_pcm_format();
    assert_eq!(fmt.bits_per_sample, 24);
    assert_eq!(fmt.channels, 2);
    assert_eq!(dec.get_total_frames(), Some(11_025));

    let mut pcm = Vec::new();
    let mut buf = vec![0i32; 2 * 512];
    loop {
        let n = dec.read_i32(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        pcm.extend_from_slice(&buf[..n]);
    }
    let want: Vec<i32> = C_S32LE
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| i32::from_le_bytes(*c))
        .collect();
    assert_eq!(pcm.len(), want.len());
    let mut first_diff = None;
    for (i, (a, b)) in pcm.iter().zip(want.iter()).enumerate() {
        if a != b {
            first_diff = Some((i, *a, *b));
            break;
        }
    }
    assert_eq!(first_diff, None, "首个不一致样本");
}

#[test]
fn alac_seek_matches_sequential() {
    let mut seq_dec = AlacDecoder::new();
    seq_dec.open(source(A_M4A)).unwrap();
    let all = read_all_i16(&mut seq_dec, 2);

    let mut dec = AlacDecoder::new();
    dec.open(source(A_M4A)).unwrap();
    for target in [0u64, 1, 1023, 4096, 4097, 50_000, 88_199] {
        let landed = dec.seek(target).unwrap();
        assert_eq!(landed, target);
        assert_eq!(dec.get_position(), target);
        let mut buf = vec![0i16; 2 * 64];
        let n = dec.read_i16(&mut buf).unwrap();
        let start = (target as usize) * 2;
        assert_eq!(
            &buf[..n],
            &all[start..start + n],
            "seek 到 {target} 后前 {n} 个元素不一致"
        );
    }
}

#[test]
fn alac_rejects_aac_track() {
    // MP4 里是 AAC-LC 时，ALAC 解码器必须拒（不静默乱解）。
    let b = include_bytes!("data/mp4/b.m4a");
    let mut dec = AlacDecoder::new();
    let err = dec.open(source(b)).unwrap_err();
    assert_eq!(err, audiodec_core::DecodeError::Unsupported);
    assert_eq!(dec.get_state(), audiodec_core::DecoderState::Closed);
}
