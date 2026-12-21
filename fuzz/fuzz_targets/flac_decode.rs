#![no_main]
//! FLAC 解码路径的 libFuzzer 目标（07 第三编、00 第五编 M2 出口）。
//!
//! 断言口径同 `wav_decode`：只允许明确的拒绝，绝不允许 panic / 越界 / hang / INTERNAL。

use std::sync::Arc;

use audiodec_core::{probe, BytesSource, DecodeError, Decoder, FlacDecoder};
use audiodec_fuzz::{call_budget_us, FLAC_FLOOR_US};
use libfuzzer_sys::fuzz_target;
use std::time::Instant;

fn classified(err: DecodeError) -> bool {
    matches!(
        err,
        DecodeError::InvalidData
            | DecodeError::Unsupported
            | DecodeError::InvalidArg
            | DecodeError::LimitExceeded
            | DecodeError::NotOpen
            | DecodeError::HeAacSbrUnsupported
            | DecodeError::HeAacPsUnsupported
            | DecodeError::AacProfileUnsupported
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

    // FLAC 一次 read 内部会解一整块（最大 65535 采样）；缓冲给到 8192 采样/声道，
    // 让返回值与内部工作量同量级，预算才可按样点等比（05 T89）。
    let nch = usize::from(dec.get_pcm_format().channels).max(1);
    let mut buf16 = vec![0i16; 8192 * nch];
    loop {
        let started = Instant::now();
        let read = dec.read_i16(&mut buf16);
        let elapsed = started.elapsed().as_micros();
        let budget = match &read {
            Ok(n) => call_budget_us(*n, nch, FLAC_FLOOR_US),
            Err(_) => call_budget_us(0, nch, FLAC_FLOOR_US),
        };
        assert!(
            elapsed <= budget,
            "read timeout: {elapsed} us > {budget} us"
        );
        match read {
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
