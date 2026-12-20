//! MP3 帧层体检工具（07 第四编 4.4/4.5 的 T35 口径）。
//!
//! 用法：
//! ```text
//! mp3scan <input.mp3>
//! ```
//! 打印：ID3v2 长度、首帧参数、索引（Xing/Info/VBRI）给出的帧数、
//! LAME 的 delay/padding，以及**可播放帧数**与对应时长。
//! 用于核对 `get_total_frames()` 的口径，不对拍 PCM（解码在 M3 阶段 C）。

use std::io::{self, Write};

use audiodec::core::decoders::mp3::{id3v2_len, parse_vbr, FrameHeader};
use audiodec::core::probe::{probe, Format};
use audiodec::core::{AudioSource, SeekFrom};
use audiodec::io::FileSource;

fn main() -> Result<(), String> {
    let input = std::env::args().nth(1).ok_or("缺少输入文件")?;
    let mut src = FileSource::open(&input).map_err(|e| format!("{e:?}"))?;
    let format = probe(&mut src).map_err(|e| format!("{e:?}"))?;
    if format != Format::Mp3 {
        return Err(format!("不是 MP3，探测结果是 {}", format.as_str()));
    }
    let size = src.len_hint().ok_or("需要可 seek 的输入")?;

    let mut head = [0u8; 10];
    let got = read_upto(&mut src, &mut head)?;
    let id3 = if got == 10 {
        id3v2_len(&head).unwrap_or(0)
    } else {
        0
    };
    src.seek(SeekFrom::Start(id3 as u64))
        .map_err(|e| format!("{e:?}"))?;

    let mut raw = [0u8; 4];
    if read_upto(&mut src, &mut raw)? != 4 {
        return Err("首帧不完整".into());
    }
    let header = FrameHeader::parse(raw).map_err(|e| format!("{e:?}"))?;
    if header.frame_len <= header.header_and_crc() {
        return Err("首帧帧长小于帧头（free-format 间距不可信）".into());
    }
    let mut frame = vec![0u8; header.frame_len];
    frame[..4].copy_from_slice(&raw);
    let rest = frame.len() - 4;
    if read_upto(&mut src, frame.get_mut(4..).ok_or("缓冲不足")?)? != rest {
        return Err("首帧被截断".into());
    }
    let vbr = parse_vbr(&frame, header);

    let mut frames = vbr.as_ref().and_then(|t| t.total_frames);
    if frames.is_none() {
        // 无索引：顺序数帧（帧长固定，可直接按长度跳）。
        let mut count = 0u64;
        let mut pos = id3 as u64;
        loop {
            if src.seek(SeekFrom::Start(pos)).is_err() {
                break;
            }
            let mut h = [0u8; 4];
            if read_upto(&mut src, &mut h)? != 4 {
                break;
            }
            let Ok(fh) = FrameHeader::parse(h) else {
                break;
            };
            let next = pos + fh.frame_len as u64;
            if next > size {
                break;
            }
            count += 1;
            pos = next;
        }
        frames = Some(count);
    }

    let playable = vbr
        .as_ref()
        .and_then(|t| t.playable_frames(header.samples_per_frame));
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let _ = writeln!(out, "file        : {input}");
    let _ = writeln!(out, "bytes       : {size}");
    let _ = writeln!(out, "id3v2       : {id3} B");
    let _ = writeln!(
        out,
        "frame0      : {:?} / {} Hz / {} ch / {} kbps / side {} B / len {} B{}",
        header.version,
        header.sample_rate,
        header.channels(),
        header.bitrate_kbps,
        header.side_info_len,
        header.frame_len,
        if header.free_format {
            " / free-format（头里没有帧长）"
        } else if header.crc_protected {
            " / crc"
        } else {
            ""
        }
    );
    let _ = writeln!(out, "spf         : {}", header.samples_per_frame);
    let _ = writeln!(
        out,
        "index       : frames={frames:?} lame={}",
        vbr.as_ref().is_some_and(|t| t.has_lame)
    );
    let _ = writeln!(
        out,
        "delay/pad   : {}/{}",
        vbr.as_ref().map_or(0, |t| t.delay),
        vbr.as_ref().map_or(0, |t| t.padding)
    );
    let _ = writeln!(out, "playable    : {playable:?} 帧");
    if let Some(p) = playable {
        let seconds = p as f64 / f64::from(header.sample_rate);
        let _ = writeln!(out, "duration    : {seconds:.3} s");
    }
    Ok(())
}

fn read_upto(src: &mut dyn AudioSource, buf: &mut [u8]) -> Result<usize, String> {
    let mut filled = 0;
    while filled < buf.len() {
        let dst = buf.get_mut(filled..).ok_or("游标越界")?;
        let n = src.read(dst).map_err(|e| format!("{e:?}"))?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}
