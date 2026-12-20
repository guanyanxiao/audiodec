//! L1 数据源与 L5 探测层的契约测试（02 第三编、第六编）。

use std::sync::Arc;

use audiodec_core::{probe, AudioSource, BytesSource, Format, SeekFrom, StreamSource};

fn bytes_source(data: Vec<u8>) -> BytesSource {
    BytesSource::new(Arc::from(data))
}

fn pipe(data: Vec<u8>) -> StreamSource {
    let mut rest = data;
    StreamSource::new(Box::new(move |buf: &mut [u8]| {
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        rest.drain(..n);
        Ok(n)
    }))
}

#[test]
fn bytes_source_basics() {
    let mut s = bytes_source(vec![1, 2, 3, 4]);
    assert_eq!(s.len_hint(), Some(4));
    assert!(s.is_seekable());

    let mut buf = [0u8; 2];
    assert_eq!(s.read(&mut buf).expect("read"), 2);
    assert_eq!(buf, [1, 2]);
    assert_eq!(s.position(), 2);

    // peek 不推进游标。
    let mut peek = [0u8; 2];
    assert_eq!(s.peek(&mut peek).expect("peek"), 2);
    assert_eq!(peek, [3, 4]);
    assert_eq!(s.position(), 2);

    assert_eq!(s.seek(SeekFrom::Start(0)).expect("seek"), 0);
    assert_eq!(s.seek(SeekFrom::End(-1)).expect("seek"), 3);
    assert_eq!(s.seek(SeekFrom::Current(1)).expect("seek"), 4);
    // 越界定位必须报错，不得静默钳位。
    assert!(s.seek(SeekFrom::Start(5)).is_err());
    assert!(s.seek(SeekFrom::Current(-10)).is_err());

    let mut buf = [0u8; 4];
    assert_eq!(s.read(&mut buf).expect("eof"), 0);
}

#[test]
fn stream_source_peek_keeps_bytes() {
    let mut s = pipe(vec![7, 8, 9, 10, 11, 12]);
    assert_eq!(s.peek(&mut [0u8; 4]).expect("peek"), 4);
    assert_eq!(s.position(), 0);
    assert!(!s.is_seekable());
    assert_eq!(s.len_hint(), None);
    assert!(s.seek(SeekFrom::Start(0)).is_err());

    // 前瞻过的字节必须还能读出来。
    let mut head = [0u8; 2];
    assert_eq!(s.read(&mut head).expect("read"), 2);
    assert_eq!(head, [7, 8]);
    assert_eq!(s.position(), 2);

    let mut peek = [0u8; 3];
    assert_eq!(s.peek(&mut peek).expect("peek"), 3);
    assert_eq!(peek, [9, 10, 11]);

    let mut rest = [0u8; 8];
    assert_eq!(s.read(&mut rest).expect("read"), 4);
    assert_eq!(&rest[..4], &[9, 10, 11, 12]);
    assert_eq!(s.position(), 6);
    assert_eq!(s.read(&mut rest).expect("eof"), 0);
}

#[test]
fn stream_source_read_fills_from_look_then_pull() {
    let mut s = pipe(vec![1, 2, 3, 4, 5]);
    assert_eq!(s.peek(&mut [0u8; 3]).expect("peek"), 3);
    let mut buf = [0u8; 5];
    // 先吐 3 字节前瞻，再从拉取函数取剩余 2 字节。
    assert_eq!(s.read(&mut buf).expect("read"), 5);
    assert_eq!(buf, [1, 2, 3, 4, 5]);
}

#[test]
fn probe_detects_supported_magic() {
    let mut w = bytes_source(b"RIFF\0\0\0\0WAVEfmt ".to_vec());
    assert_eq!(probe(&mut w).expect("wav"), Format::Wav);
    assert_eq!(w.position(), 0, "探测不得推进游标");

    let mut f = bytes_source(b"fLaC\0\0\0\x22".to_vec());
    assert_eq!(probe(&mut f).expect("flac"), Format::Flac);

    // 流源也要能探测（靠 peek 的前瞻缓冲）。
    let mut s = pipe(b"RIFF\0\0\0\0WAVE".to_vec());
    assert_eq!(probe(&mut s).expect("wav via stream"), Format::Wav);
    let mut buf = [0u8; 12];
    assert_eq!(s.read(&mut buf).expect("read"), 12);
    assert_eq!(&buf, b"RIFF\0\0\0\0WAVE");
}

#[test]
fn probe_rejects_unknown_and_short() {
    // RF64/BW64 自 C-45 起与 RIFF 同路（长度在 ds64 里），这里只验拒绝形状不对的。
    let mut rf64 = bytes_source(b"RF64\0\0\0\0WAVE".to_vec());
    assert_eq!(probe(&mut rf64).expect("rf64"), Format::Wav);
    let mut rf64_bad = bytes_source(b"RF64\0\0\0\0AVI ".to_vec());
    assert!(probe(&mut rf64_bad).is_err());

    let mut avi = bytes_source(b"RIFF\0\0\0\0AVI ".to_vec());
    assert!(probe(&mut avi).is_err());

    let mut noise = bytes_source(vec![0xAB; 32]);
    assert!(probe(&mut noise).is_err());

    let mut short = bytes_source(vec![0x52, 0x49]);
    assert!(probe(&mut short).is_err());

    // M3 起 MP3 帧头可识别（帧层已交付），AAC 仍明确不支持。
    let mut mp3 = bytes_source(vec![0xFF, 0xFB, 0x90, 0x64]);
    assert_eq!(probe(&mut mp3), Ok(Format::Mp3));
    let mut aac = bytes_source(vec![0xFF, 0xF1, 0x50, 0x80]);
    assert!(probe(&mut aac).is_err());
}
