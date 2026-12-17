#![no_main]
//! FLAC 解码路径的 libFuzzer 目标（07 第三编、00 第五编 M2 出口）。
//!
//! 断言口径同 `wav_decode`：只允许明确的拒绝，绝不允许 panic / 越界 / hang / INTERNAL。

use std::sync::Arc;

use audiodec_core::{probe, BytesSource, DecodeError, Decoder, FlacDecoder};
use libfuzzer_sys::fuzz_target;

fn classified(err: DecodeError) -> bool {
    matches!(
        err,
        DecodeError::InvalidData
            | DecodeError::Unsupported
            | DecodeError::InvalidArg
            | DecodeError::LimitExceeded
            | DecodeError::NotOpen
    )
}

fuzz_target!(|data: &[u8]| {
    let mut probe_src = BytesSource::new(Arc::from(data));
    if let Err(err) = probe(&mut probe_src) {
        assert!(classified(err), "probe 返回未分类错误: {err:?}");
        return;
    }

    let mut dec = FlacDecoder::new();
    if dec
        .open(Box::new(BytesSource::new(Arc::from(data))))
        .is_err()
    {
        return;
    }

    let mut buf16 = [0i16; 128];
    loop {
        match dec.read_i16(&mut buf16) {
            Ok(0) => break,
            Ok(_) => {}
            Err(err) => {
                assert!(classified(err), "read_i16 返回未分类错误: {err:?}");
                break;
            }
        }
    }

    // 三条换算路径都要走到（02 C-05）。
    let mut buf32 = [0i32; 128];
    if let Err(err) = dec.read_i32(&mut buf32) {
        assert!(classified(err), "read_i32 返回未分类错误: {err:?}");
    }
    let mut buff = [0f32; 128];
    if let Err(err) = dec.read_f32(&mut buff) {
        assert!(classified(err), "read_f32 返回未分类错误: {err:?}");
    }

    // seek 路径：块内、跨块、越末尾钳位。
    let _ = dec.seek(0);
    let _ = dec.seek(1);
    let _ = dec.seek(dec.get_total_frames().unwrap_or(0) / 2);
    let _ = dec.seek(u64::MAX / 2);
    let _ = dec.close();
});
