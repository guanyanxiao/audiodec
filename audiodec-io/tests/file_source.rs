//! FileSource 契约测试（02 3.2）：长度、定位、peek 不推进游标。

use std::io::Write;
use std::path::PathBuf;

use audiodec_core::{AudioSource, SeekFrom, SourceError};
use audiodec_io::FileSource;

fn temp_path(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("audiodec-{}-{}.bin", std::process::id(), name));
    p
}

fn write_temp(name: &str, data: &[u8]) -> PathBuf {
    let p = temp_path(name);
    let mut f = std::fs::File::create(&p).expect("create");
    f.write_all(data).expect("write");
    p
}

#[test]
fn reads_seeks_and_peeks() {
    let path = write_temp("file-source", b"0123456789");
    let mut src = FileSource::open(&path).expect("open");
    assert_eq!(src.len_hint(), Some(10));
    assert!(src.is_seekable());

    let mut buf = [0u8; 4];
    assert_eq!(src.read(&mut buf).expect("read"), 4);
    assert_eq!(&buf, b"0123");
    assert_eq!(src.position(), 4);

    // peek 不推进游标，但能看到后续字节。
    let mut peek = [0u8; 3];
    assert_eq!(src.peek(&mut peek).expect("peek"), 3);
    assert_eq!(&peek, b"456");
    assert_eq!(src.position(), 4);

    assert_eq!(src.seek(SeekFrom::Start(8)).expect("seek"), 8);
    assert_eq!(src.read(&mut buf).expect("read"), 2);
    assert_eq!(&buf[..2], b"89");
    assert_eq!(src.read(&mut buf).expect("eof"), 0);

    // 越界定位报错，不静默钳位。
    assert_eq!(
        src.seek(SeekFrom::Start(99)).expect_err("oob"),
        SourceError::InvalidPos
    );

    std::fs::remove_file(&path).expect("cleanup");
}

#[test]
fn missing_file_is_io_error() {
    let mut p = std::env::temp_dir();
    p.push("audiodec-definitely-missing-file.bin");
    let err = match FileSource::open(&p) {
        Ok(_) => panic!("must fail"),
        Err(err) => err,
    };
    assert_eq!(err, SourceError::Io);
}

#[test]
fn feeds_wav_decoder_end_to_end() {
    use audiodec_core::{Decoder, WavDecoder};

    // 16-bit 单声道，3 帧。
    let pcm: [i16; 3] = [1, -2, 3];
    let data: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(b"WAVE");
    let mut fmt: Vec<u8> = Vec::new();
    fmt.extend_from_slice(&1u16.to_le_bytes());
    fmt.extend_from_slice(&1u16.to_le_bytes());
    fmt.extend_from_slice(&8000u32.to_le_bytes());
    fmt.extend_from_slice(&16000u32.to_le_bytes());
    fmt.extend_from_slice(&2u16.to_le_bytes());
    fmt.extend_from_slice(&16u16.to_le_bytes());
    body.extend_from_slice(b"fmt ");
    body.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
    body.extend_from_slice(&fmt);
    body.extend_from_slice(b"data");
    body.extend_from_slice(&(data.len() as u32).to_le_bytes());
    body.extend_from_slice(&data);
    let mut file: Vec<u8> = Vec::new();
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&(body.len() as u32).to_le_bytes());
    file.extend_from_slice(&body);

    let path = write_temp("wav", &file);
    let src = FileSource::open(&path).expect("open");
    let mut dec = WavDecoder::new();
    dec.open(Box::new(src)).expect("open wav");
    assert_eq!(dec.get_total_frames(), Some(3));

    let mut out = [0i16; 3];
    assert_eq!(dec.read_i16(&mut out).expect("read"), 3);
    assert_eq!(out, pcm);
    assert_eq!(dec.seek(1).expect("seek"), 1);
    assert_eq!(dec.read_i16(&mut out).expect("read"), 2);
    assert_eq!(&out[..2], &pcm[1..]);

    std::fs::remove_file(&path).expect("cleanup");
}
