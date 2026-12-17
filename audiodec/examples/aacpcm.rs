//! 把 ADTS 文件解成裸 f32 PCM（交错、小端），用于与参考实现逐采样对拍。
//!
//! 用法：`cargo run -q -p audiodec --example aacpcm -- <in.aac> <out.bin> [帧数上限]`

use audiodec_core::decoders::aac::adts::AdtsFrames;
use audiodec_core::decoders::aac::frame::{self, FrameDecoder};

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(input) = args.next() else {
        eprintln!("用法：aacpcm <in.aac> <out.bin> [帧数上限]");
        std::process::exit(2);
    };
    let output = args.next().unwrap_or_else(|| String::from("out.bin"));
    let limit: usize = args
        .next()
        .and_then(|v| v.parse().ok())
        .unwrap_or(usize::MAX);

    let buf = std::fs::read(&input).expect("读入文件");
    let adts = match AdtsFrames::new(&buf) {
        Ok(f) => f,
        Err(err) => {
            eprintln!("ADTS 切帧失败：{err:?}");
            std::process::exit(3);
        }
    };
    let skipped = adts.lead_in_skipped();
    if skipped > 0 {
        // 不许静默跳过：跳过多少必须留痕（09 C-30 第 10 项条件 3）。
        eprintln!("前导跳过 {skipped} 字节");
    }
    let mut bytes = Vec::new();
    let mut frames = 0usize;
    let mut decoder = None;
    for (at, hdr) in adts {
        let start = at + hdr.header_len();
        let payload = &buf[start..start + hdr.payload_len()];
        let dec = decoder.get_or_insert_with(|| FrameDecoder::new(hdr.sampling_index));
        let mut pcm = vec![0.0f32; 2 * frame::FRAME_SAMPLES];
        let Ok(info) = dec.decode_block(payload, &mut pcm) else {
            continue;
        };
        for v in pcm.iter().take(info.channels * info.samples) {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        frames += 1;
        if frames >= limit {
            break;
        }
    }
    std::fs::write(&output, &bytes).expect("写出 PCM");
    eprintln!("{frames} 帧 → {output}");
}
