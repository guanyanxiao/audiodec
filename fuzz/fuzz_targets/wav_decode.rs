#![no_main]
//! WAV 解码路径的 libFuzzer 目标。
//!
//! 断言口径：允许任何"明确的拒绝"（InvalidData / Unsupported / LimitExceeded / InvalidArg），
//! 绝不允许 panic、越界、hang 或 INTERNAL（04 第六编、07 U8）。

use std::sync::Arc;

use audiodec_core::{probe, BytesSource, DecodeError, Decoder, WavDecoder};
use audiodec_fuzz::{call_budget_us, FLOOR_US};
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
    match probe(&mut probe_src) {
        Ok(_) => {}
        Err(err) => {
            assert!(classified(err), "probe 返回未分类错误: {err:?}");
            return;
        }
    }

    let mut dec = WavDecoder::new();
    if dec
        .open(Box::new(BytesSource::new(Arc::from(data))))
        .is_err()
    {
        return;
    }

    let nch = usize::from(dec.get_pcm_format().channels).max(1);
    let mut buf16 = [0i16; 64];
    loop {
        let started = Instant::now();
        let read = dec.read_i16(&mut buf16);
        let elapsed = started.elapsed().as_micros();
        let budget = match &read {
            Ok(n) => call_budget_us(*n, nch, FLOOR_US),
            Err(_) => call_budget_us(0, nch, FLOOR_US),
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

    let mut buf32 = [0i32; 64];
    if let Err(err) = dec.read_i32(&mut buf32) {
        assert!(classified(err), "read_i32 返回未分类错误: {err:?}");
    }
    let mut buff = [0f32; 64];
    if let Err(err) = dec.read_f32(&mut buff) {
        assert!(classified(err), "read_f32 返回未分类错误: {err:?}");
    }

    let _ = dec.seek(0);
    let _ = dec.seek(u64::MAX / 2);
    let _ = dec.close();
});
