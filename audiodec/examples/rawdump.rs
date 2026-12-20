//! 参考比对工具：把任意支持格式解成与 `flac -d --force-raw-format` 同口径的裸 PCM。
//!
//! 用法：
//! ```text
//! rawdump <input> [seek_frame]
//! ```
//! 输出：小端、有符号、每样本 `ceil(bits_per_sample / 8)` 字节、右对齐；写 stdout。
//! 说明：`09` C-01 规定位置单位为采样帧，`seek_frame` 即目标帧号。

use std::io::{self, Write};

use audiodec::core::probe::{probe, Format};
use audiodec::core::{
    AacDecoder, AlacDecoder, Decoder, FlacDecoder, Mp3Decoder, Mp4AacDecoder, OggFlacDecoder,
    WavDecoder,
};
use audiodec::io::FileSource;

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let input = args.next().ok_or("缺少输入文件")?;
    let seek_to = match args.next() {
        Some(s) => Some(s.parse::<u64>().map_err(|e| e.to_string())?),
        None => None,
    };

    let mut src = FileSource::open(&input).map_err(|e| format!("{e:?}"))?;
    let format = probe(&mut src).map_err(|e| format!("{e:?}"))?;
    let mut decoder: Box<dyn Decoder> = match format {
        Format::Flac => Box::new(FlacDecoder::new()),
        Format::OggFlac => Box::new(OggFlacDecoder::new()),
        Format::Wav => Box::new(WavDecoder::new()),
        Format::Mp4 => Box::new(Mp4AacDecoder::new()),
        Format::Alac => Box::new(AlacDecoder::new()),
        Format::Aac => Box::new(AacDecoder::new()),
        Format::Mp3 => Box::new(Mp3Decoder::new()),
    };
    decoder.open(Box::new(src)).map_err(|e| format!("{e:?}"))?;

    let pcm = decoder.get_pcm_format();
    // float64 等 >32 bit 的源：shift 取 0，直接按位宽原样输出（F3）。
    let shift = 32u32.saturating_sub(u32::from(pcm.bits_per_sample));
    let width = usize::from(pcm.bits_per_sample).div_ceil(8);

    let valid = if pcm.valid_bits == pcm.bits_per_sample {
        String::new()
    } else {
        format!("（有效 {} bit）", pcm.valid_bits)
    };
    eprintln!(
        "{}: {} Hz / {} ch / {} bit{}",
        format.as_str(),
        pcm.sample_rate,
        pcm.channels,
        pcm.bits_per_sample,
        valid
    );

    if let Some(frame) = seek_to {
        let landed = decoder.seek(frame).map_err(|e| format!("{e:?}"))?;
        eprintln!("seek({frame}) -> {landed}");
    }

    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let mut buf = vec![0i32; 1 << 16];
    let mut bytes = Vec::with_capacity((1 << 16) * width);

    loop {
        let n = decoder.read_i32(&mut buf).map_err(|e| format!("{e:?}"))?;
        if n == 0 {
            break;
        }
        bytes.clear();
        for &s in &buf[..n] {
            let v = (s >> shift) as i64;
            bytes.extend_from_slice(&v.to_le_bytes()[..width]);
        }
        out.write_all(&bytes).map_err(|e| e.to_string())?;
    }
    out.flush().map_err(|e| e.to_string())?;

    eprintln!(
        "frames={} total={:?} state={:?}",
        decoder.get_position(),
        decoder.get_total_frames(),
        decoder.get_state()
    );
    Ok(())
}
