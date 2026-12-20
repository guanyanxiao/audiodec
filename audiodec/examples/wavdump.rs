//! 把 WAV 解成裸 s16le PCM（交错），用于与参考实现逐采样对拍。
//!
//! 用法：`cargo run -q -p audiodec --example wavdump -- <in.wav> <out.bin>`

use audiodec_core::{Decoder, WavDecoder};

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(input) = args.next() else {
        eprintln!("用法：wavdump <in.wav> <out.bin>");
        std::process::exit(2);
    };
    let output = args.next().unwrap_or_else(|| String::from("out.bin"));

    let mut decoder = WavDecoder::new();
    match decoder.open(Box::new(audiodec_core::BytesSource::new(
        std::fs::read(&input).expect("读入文件").into(),
    ))) {
        Ok(()) => {}
        Err(err) => {
            eprintln!("打开失败：{err:?}");
            std::process::exit(3);
        }
    }
    let fmt = decoder.get_pcm_format();
    eprintln!(
        "{} Hz, {} ch, {} bit, {:?}",
        fmt.sample_rate, fmt.channels, fmt.bits_per_sample, fmt.sample_format
    );

    let mut bytes = Vec::new();
    let mut buf = vec![0i16; 4096];
    loop {
        let n = match decoder.read_i16(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) => {
                eprintln!("解码失败：{err:?}");
                std::process::exit(4);
            }
        };
        for v in buf.iter().take(n) {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
    }
    std::fs::write(&output, &bytes).expect("写出文件");
    eprintln!("{} 帧", decoder.get_position());
}
