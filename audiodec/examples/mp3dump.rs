//! MP3 对拍工具：解出 f32 裸 PCM 到 stdout（小端交织），供与 ffmpeg 比对。
//!
//! 用法：`mp3dump <input.mp3> [frames]`

use std::io::{self, Write};

use audiodec::core::{Decoder, Mp3Decoder};
use audiodec::io::FileSource;

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let input = args.next().ok_or("缺少输入文件")?;
    let limit: Option<u64> = match args.next() {
        Some(s) => Some(s.parse::<u64>().map_err(|e| e.to_string())?),
        None => None,
    };

    let src = FileSource::open(&input).map_err(|e| format!("{e:?}"))?;
    let mut decoder = Mp3Decoder::new();
    decoder.open(Box::new(src)).map_err(|e| format!("{e:?}"))?;
    let pcm = decoder.get_pcm_format();
    eprintln!(
        "fmt: {} Hz, {} ch, {} bit",
        pcm.sample_rate, pcm.channels, pcm.bits_per_sample
    );
    eprintln!("total_frames: {:?}", decoder.get_total_frames());

    let nch = usize::from(pcm.channels).max(1);
    let mut buf = vec![0.0f32; 1152 * nch];
    let mut out = io::stdout().lock();
    let mut got_total: u64 = 0;
    loop {
        if let Some(lim) = limit {
            if got_total >= lim {
                break;
            }
        }
        let n = match decoder.read_f32(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                return Err(format!("{e:?}"));
            }
        };
        if n == 0 {
            break;
        }
        let _ = n;
        got_total += (n / nch) as u64;
        let mut bytes = Vec::with_capacity(n * 4);
        for v in buf.iter().take(n) {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        out.write_all(&bytes).map_err(|e| e.to_string())?;
    }
    eprintln!("decoded frames: {got_total}");
    Ok(())
}
