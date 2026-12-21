//! WAV MS/IMA ADPCM 用例（09 C-53）。
//!
//! 固定样本由 `tests/data/README.md` 记录的 ffmpeg 命令生成，`.s16le` 为
//! ffmpeg 解码参考；逐字节对拍并覆盖 seek、流式、fact 裁剪与畸形块。

use std::sync::Arc;

use audiodec_core::{
    AudioSource, BytesSource, DecodeError, Decoder, PcmFormat, SampleFormat, SeekFrom, SourceError,
    WavDecoder,
};

const FIXTURES: [&str; 4] = [
    "ms_mono_44100_1",
    "ms_stereo_44100_2",
    "ima_mono_44100_1",
    "ima_stereo_44100_2",
];

fn fixture(name: &str) -> (&'static [u8], &'static [u8]) {
    match name {
        "ms_mono_44100_1" => (
            include_bytes!("data/wav/ms_mono_44100_1.wav"),
            include_bytes!("data/wav/ms_mono_44100_1.s16le"),
        ),
        "ms_stereo_44100_2" => (
            include_bytes!("data/wav/ms_stereo_44100_2.wav"),
            include_bytes!("data/wav/ms_stereo_44100_2.s16le"),
        ),
        "ima_mono_44100_1" => (
            include_bytes!("data/wav/ima_mono_44100_1.wav"),
            include_bytes!("data/wav/ima_mono_44100_1.s16le"),
        ),
        _ => (
            include_bytes!("data/wav/ima_stereo_44100_2.wav"),
            include_bytes!("data/wav/ima_stereo_44100_2.s16le"),
        ),
    }
}

fn open(bytes: &'static [u8]) -> WavDecoder {
    let mut d = WavDecoder::new();
    d.open(Box::new(BytesSource::new(Arc::from(bytes))))
        .expect("open");
    d
}

fn decode_all_i16(d: &mut WavDecoder) -> Vec<i16> {
    let mut out = Vec::new();
    let mut buf = [0i16; 333];
    loop {
        let n = d.read_i16(&mut buf).expect("read");
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    out
}

fn ref_i16(raw: &[u8]) -> Vec<i16> {
    raw.as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect()
}

fn check_fixture(name: &str, channels: u16) {
    let (wav, raw) = fixture(name);
    let mut d = open(wav);
    let reference = ref_i16(raw);
    let frames = reference.len() / usize::from(channels);
    assert_eq!(
        d.get_pcm_format(),
        PcmFormat {
            sample_rate: 44100,
            channels: channels as u8,
            bits_per_sample: 16,
            valid_bits: 16,
            sample_format: SampleFormat::Int,
            channel_mask: None,
        }
    );
    assert_eq!(d.get_total_frames(), Some(frames as u64));
    let got = decode_all_i16(&mut d);
    assert_eq!(got, reference);
    assert_eq!(d.get_position(), frames as u64);
}

#[test]
fn ms_adpcm_mono_matches_ffmpeg_bit_exact() {
    check_fixture("ms_mono_44100_1", 1);
}

#[test]
fn ms_adpcm_stereo_matches_ffmpeg_bit_exact() {
    check_fixture("ms_stereo_44100_2", 2);
}

#[test]
fn ima_adpcm_mono_matches_ffmpeg_bit_exact() {
    check_fixture("ima_mono_44100_1", 1);
}

#[test]
fn ima_adpcm_stereo_matches_ffmpeg_bit_exact() {
    check_fixture("ima_stereo_44100_2", 2);
}

#[test]
fn adpcm_seek_matches_sequential_reference() {
    for name in FIXTURES {
        let (wav, raw) = fixture(name);
        let channels = if name.ends_with('1') { 1 } else { 2 };
        let reference = ref_i16(raw);
        let total = reference.len() / channels;
        let mut d = open(wav);
        let spb: usize = if name.starts_with("ms_") {
            if channels == 1 {
                2036
            } else {
                1012
            }
        } else if channels == 1 {
            2041
        } else {
            1017
        };
        let targets = [0, 1, 17, spb - 1, spb, spb + 1, spb * 2 + 3, total - 1];
        for &target in &targets {
            assert_eq!(
                d.seek(target as u64).expect("seek"),
                target as u64,
                "{name}"
            );
            let want = 257usize.min(total - target);
            let mut buf = vec![0i16; want * channels];
            let n = d.read_i16(&mut buf).expect("read after seek");
            assert_eq!(n, want * channels, "{name} @{target}");
            let base = target * channels;
            assert_eq!(buf, reference[base..base + n], "{name} @{target}");
            assert_eq!(d.get_position(), (target + want) as u64);
        }
        assert_eq!(d.seek((total + 999) as u64).expect("clamp"), total as u64);
        let mut one = [0i16; 8];
        assert_eq!(d.read_i16(&mut one).expect("eof"), 0);
    }
}

#[test]
fn adpcm_output_widths_share_same_decoded_samples() {
    for name in FIXTURES {
        let (wav, _) = fixture(name);
        let mut s16 = open(wav);
        let want = decode_all_i16(&mut s16);

        let mut d32 = open(wav);
        let mut got32 = Vec::new();
        let mut buf32 = [0i32; 128];
        loop {
            let n = d32.read_i32(&mut buf32).expect("read_i32");
            if n == 0 {
                break;
            }
            got32.extend_from_slice(&buf32[..n]);
        }
        assert_eq!(got32.len(), want.len());
        for (a, b) in got32.iter().zip(want.iter()) {
            assert_eq!(*a, i32::from(*b) << 16, "{name}");
        }

        let mut df = open(wav);
        let mut gotf = Vec::new();
        let mut buff = [0f32; 128];
        loop {
            let n = df.read_f32(&mut buff).expect("read_f32");
            if n == 0 {
                break;
            }
            gotf.extend_from_slice(&buff[..n]);
        }
        assert_eq!(gotf.len(), want.len());
        for (a, b) in gotf.iter().zip(want.iter()) {
            assert_eq!(*a, f32::from(*b) / 32_768.0, "{name}");
        }
    }
}

struct StreamOnly {
    data: &'static [u8],
    pos: usize,
}

impl AudioSource for StreamOnly {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        let rest = self.data.get(self.pos..).unwrap_or(&[]);
        let n = buf.len().min(rest.len());
        if let Some(dst) = buf.get_mut(..n) {
            dst.copy_from_slice(&rest[..n]);
        }
        self.pos += n;
        Ok(n)
    }

    fn peek(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        let rest = self.data.get(self.pos..).unwrap_or(&[]);
        let n = buf.len().min(rest.len());
        if let Some(dst) = buf.get_mut(..n) {
            dst.copy_from_slice(&rest[..n]);
        }
        Ok(n)
    }

    fn seek(&mut self, _pos: SeekFrom) -> Result<u64, SourceError> {
        Err(SourceError::Unsupported)
    }

    fn position(&self) -> u64 {
        self.pos as u64
    }

    fn len_hint(&self) -> Option<u64> {
        None
    }

    fn is_seekable(&self) -> bool {
        false
    }
}

#[test]
fn adpcm_streaming_uses_fact_and_rejects_seek() {
    let (wav, raw) = fixture("ms_stereo_44100_2");
    let reference = ref_i16(raw);
    let mut d = WavDecoder::new();
    d.open(Box::new(StreamOnly { data: wav, pos: 0 }))
        .expect("stream open");
    assert_eq!(d.get_total_frames(), Some((reference.len() / 2) as u64));
    assert_eq!(decode_all_i16(&mut d), reference);
    assert_eq!(d.seek(0), Err(DecodeError::Unsupported));
}

fn build_wav(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(b"WAVE");
    for (id, payload) in chunks {
        body.extend_from_slice(*id);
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

fn ms_fmt(block_align: u16, samples_per_block: u16, num_coef: u16) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&0x0002u16.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&8000u32.to_le_bytes());
    v.extend_from_slice(&4000u32.to_le_bytes());
    v.extend_from_slice(&block_align.to_le_bytes());
    v.extend_from_slice(&4u16.to_le_bytes());
    let cb = 4 + 4 * num_coef;
    v.extend_from_slice(&cb.to_le_bytes());
    v.extend_from_slice(&samples_per_block.to_le_bytes());
    v.extend_from_slice(&num_coef.to_le_bytes());
    v.extend_from_slice(&256i16.to_le_bytes());
    v.extend_from_slice(&0i16.to_le_bytes());
    v
}

fn ima_fmt(block_align: u16, samples_per_block: u16) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&0x0011u16.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&8000u32.to_le_bytes());
    v.extend_from_slice(&4000u32.to_le_bytes());
    v.extend_from_slice(&block_align.to_le_bytes());
    v.extend_from_slice(&4u16.to_le_bytes());
    v.extend_from_slice(&2u16.to_le_bytes());
    v.extend_from_slice(&samples_per_block.to_le_bytes());
    v
}

fn open_bytes(bytes: Vec<u8>) -> Result<WavDecoder, DecodeError> {
    let mut d = WavDecoder::new();
    d.open(Box::new(BytesSource::new(Arc::from(bytes))))?;
    Ok(d)
}

#[test]
fn adpcm_fact_trims_full_block_output() {
    // block_align=9（7 字节头 + 2 数据字节）→ wSamplesPerBlock=6。
    let mut block = Vec::new();
    block.extend_from_slice(&[0u8, 16, 0]); // predictor=0, idelta=16
    block.extend_from_slice(&1000i16.to_le_bytes()); // sample1
    block.extend_from_slice(&500i16.to_le_bytes()); // sample2
    block.extend_from_slice(&[0x00, 0x00]);
    let wav = build_wav(&[
        (b"fmt ", ms_fmt(9, 6, 1)),
        (b"fact", 4u32.to_le_bytes().to_vec()),
        (b"data", block),
    ]);
    let mut d = open_bytes(wav).expect("open");
    assert_eq!(d.get_total_frames(), Some(4));
    let mut out = [0i16; 8];
    assert_eq!(d.read_i16(&mut out).expect("read"), 4);
    assert_eq!(&out[..4], &[500, 1000, 1000, 1000]);
    assert_eq!(d.read_i16(&mut out).expect("eof"), 0);
}

#[test]
fn adpcm_rejects_invalid_samples_per_block_and_fact() {
    let data = vec![0u8; 9];
    let bad_spb = build_wav(&[(b"fmt ", ms_fmt(9, 5, 1)), (b"data", data.clone())]);
    assert_eq!(open_bytes(bad_spb).err(), Some(DecodeError::InvalidData));

    let bad_fact = build_wav(&[
        (b"fmt ", ms_fmt(9, 6, 1)),
        (b"fact", 7u32.to_le_bytes().to_vec()),
        (b"data", vec![0u8; 9]),
    ]);
    assert_eq!(open_bytes(bad_fact).err(), Some(DecodeError::InvalidData));

    let big_block = build_wav(&[(b"fmt ", ms_fmt(32769, 65526, 1)), (b"data", vec![0u8; 9])]);
    assert_eq!(
        open_bytes(big_block).err(),
        Some(DecodeError::LimitExceeded)
    );
}

#[test]
fn adpcm_rejects_bad_block_headers() {
    // MS：predictor 索引超出系数表。
    let mut ms_block = vec![0u8; 9];
    ms_block[0] = 1;
    let ms_wav = build_wav(&[(b"fmt ", ms_fmt(9, 6, 1)), (b"data", ms_block)]);
    let mut d = open_bytes(ms_wav).expect("open");
    let mut out = [0i16; 8];
    assert_eq!(d.read_i16(&mut out), Err(DecodeError::InvalidData));

    // IMA：step_index > 88。
    let mut ima_block = vec![0u8; 8];
    ima_block[2..4].copy_from_slice(&89u16.to_le_bytes());
    let ima_wav = build_wav(&[(b"fmt ", ima_fmt(8, 9)), (b"data", ima_block)]);
    let mut d = open_bytes(ima_wav).expect("open");
    assert_eq!(d.read_i16(&mut out), Err(DecodeError::InvalidData));
}

#[test]
fn adpcm_rejects_unsupported_shapes() {
    // 非 4-bit。
    let mut fmt = ms_fmt(9, 6, 1);
    fmt[14] = 8;
    let wav = build_wav(&[(b"fmt ", fmt), (b"data", vec![0u8; 9])]);
    assert_eq!(open_bytes(wav).err(), Some(DecodeError::Unsupported));

    // 超过 2 声道。
    let mut fmt = ima_fmt(8, 1);
    fmt[2] = 3;
    let wav = build_wav(&[(b"fmt ", fmt), (b"data", vec![0u8; 24])]);
    assert_eq!(open_bytes(wav).err(), Some(DecodeError::Unsupported));

    // MP3-in-WAV 仍是能力外。
    let mut fmt = ms_fmt(9, 6, 1);
    fmt[0] = 0x55;
    fmt[1] = 0x00;
    let wav = build_wav(&[(b"fmt ", fmt), (b"data", vec![0u8; 9])]);
    assert_eq!(open_bytes(wav).err(), Some(DecodeError::Unsupported));
}

#[test]
fn adpcm_accepts_stereo_ms_odd_block_and_header_only_ima() {
    // 立体声 MS：block_align=15（14 字节头 + 1 数据字节）→ 2 + 1 = 3 帧。
    let mut fmt = Vec::new();
    fmt.extend_from_slice(&0x0002u16.to_le_bytes());
    fmt.extend_from_slice(&2u16.to_le_bytes());
    fmt.extend_from_slice(&8000u32.to_le_bytes());
    fmt.extend_from_slice(&4000u32.to_le_bytes());
    fmt.extend_from_slice(&15u16.to_le_bytes());
    fmt.extend_from_slice(&4u16.to_le_bytes());
    fmt.extend_from_slice(&8u16.to_le_bytes());
    fmt.extend_from_slice(&3u16.to_le_bytes());
    fmt.extend_from_slice(&1u16.to_le_bytes());
    fmt.extend_from_slice(&256i16.to_le_bytes());
    fmt.extend_from_slice(&0i16.to_le_bytes());
    let mut block = Vec::new();
    block.extend_from_slice(&[0, 0]); // predictor[2]
    block.extend_from_slice(&16i16.to_le_bytes()); // idelta[0]
    block.extend_from_slice(&16i16.to_le_bytes()); // idelta[1]
    block.extend_from_slice(&100i16.to_le_bytes()); // sample1[0]
    block.extend_from_slice(&200i16.to_le_bytes()); // sample1[1]
    block.extend_from_slice(&50i16.to_le_bytes()); // sample2[0]
    block.extend_from_slice(&150i16.to_le_bytes()); // sample2[1]
    block.push(0x00);
    let wav = build_wav(&[(b"fmt ", fmt), (b"data", block)]);
    let mut d = open_bytes(wav).expect("open stereo ms odd block");
    assert_eq!(d.get_total_frames(), Some(3));
    let mut out = [0i16; 8];
    assert_eq!(d.read_i16(&mut out).expect("read"), 6);
    assert_eq!(&out[..6], &[50, 150, 100, 200, 100, 200]);

    // IMA：block_align=4（仅 4 字节头）→ wSamplesPerBlock=1，输出头里的 predictor。
    let mut ima_block = Vec::new();
    ima_block.extend_from_slice(&321i16.to_le_bytes());
    ima_block.extend_from_slice(&0u16.to_le_bytes());
    let wav = build_wav(&[(b"fmt ", ima_fmt(4, 1)), (b"data", ima_block)]);
    let mut d = open_bytes(wav).expect("open header-only ima block");
    assert_eq!(d.get_total_frames(), Some(1));
    assert_eq!(d.read_i16(&mut out).expect("read"), 1);
    assert_eq!(out[0], 321);
}
