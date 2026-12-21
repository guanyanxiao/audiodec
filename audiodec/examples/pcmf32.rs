//! 把任意支持格式经统一入口解成裸 f32 PCM（交错、小端），写 stdout。
//!
//! 用法：`pcmf32 <input>`；用于 C-51 SBR 对齐门禁与 ffmpeg 参考逐样本对拍。

use std::io::{self, Write};

use audiodec::core::probe::{probe, Format};
use audiodec::core::{
    AacDecoder, AlacDecoder, Decoder, FlacDecoder, Mp3Decoder, Mp4AacDecoder, OggFlacDecoder,
    WavDecoder,
};
use audiodec::io::FileSource;

fn main() -> Result<(), String> {
    let input = std::env::args().nth(1).ok_or("缺少输入文件")?;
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
    eprintln!(
        "{}: {} Hz / {} ch / {} bit",
        format.as_str(),
        pcm.sample_rate,
        pcm.channels,
        pcm.bits_per_sample
    );

    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let mut buf = vec![0.0f32; 1 << 15];
    let mut frames = 0u64;
    loop {
        let n = decoder.read_f32(&mut buf).map_err(|e| format!("{e:?}"))?;
        if n == 0 {
            break;
        }
        let mut bytes = Vec::with_capacity(n * 4);
        for v in buf.iter().take(n) {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        out.write_all(&bytes).map_err(|e| e.to_string())?;
        frames += (n / usize::from(pcm.channels).max(1)) as u64;
    }
    out.flush().map_err(|e| e.to_string())?;
    eprintln!("frames={frames}");
    Ok(())
}
