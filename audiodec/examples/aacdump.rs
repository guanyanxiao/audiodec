//! 把 AAC（ADTS 或 LATM/LOAS）走**统一入口**解成裸 f32 PCM（交错、小端），写 stdout。
//!
//! 用法：`cargo run -q -p audiodec --example aacdump -- <in.latm> > out.pcm`
//!
//! 与 `aacpcm` 的区别：那个直接调帧解码器只吃 ADTS；这个走 `probe` + `AacDecoder`，
//! 覆盖容器判定与逐帧切分（09 C-48 的门禁工具）。

use std::io::{self, Write};

use audiodec::core::probe::probe;
use audiodec::core::{AacDecoder, Decoder};
use audiodec::io::FileSource;

fn main() -> Result<(), String> {
    let input = std::env::args().nth(1).ok_or("缺少输入文件")?;
    let mut src = FileSource::open(&input).map_err(|e| format!("{e:?}"))?;
    probe(&mut src).map_err(|e| format!("{e:?}"))?;
    let mut dec = AacDecoder::new();
    dec.open(Box::new(src)).map_err(|e| format!("{e:?}"))?;
    let fmt = dec.get_pcm_format();
    eprintln!(
        "fmt: {} Hz, {} ch, {} bit",
        fmt.sample_rate, fmt.channels, fmt.bits_per_sample
    );

    let mut buf = vec![0.0f32; 4096 * usize::from(fmt.channels).max(1)];
    let mut out = io::stdout().lock();
    let mut frames = 0u64;
    loop {
        let n = dec.read_f32(&mut buf).map_err(|e| format!("{e:?}"))?;
        if n == 0 {
            break;
        }
        let mut bytes = Vec::with_capacity(n * 4);
        for v in buf.iter().take(n) {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        out.write_all(&bytes).map_err(|e| e.to_string())?;
        frames += (n / usize::from(fmt.channels).max(1)) as u64;
    }
    eprintln!("decoded frames: {frames}");
    Ok(())
}
