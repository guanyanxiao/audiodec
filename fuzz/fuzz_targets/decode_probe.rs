#![no_main]
//! 探测 + 全链路解码的 libFuzzer 目标（03 第八编 8.1 的 `decode_probe`）。
//!
//! 与单格式 target 的区别：**不跳过探测层**。探测是最先接触恶意输入的地方，
//! 它自己出错（误判格式、越界读、把垃圾当 header）会和随后的解码错误一起暴露。
//!
//! 断言口径同其余 target：只允许明确的拒绝（InvalidData / Unsupported / InvalidArg /
//! LimitExceeded / NotOpen / NotAac / HeaderNotFound），绝不允许 panic、越界、hang、INTERNAL。

use std::sync::Arc;
use std::time::Instant;

use audiodec_core::{
    probe, AacDecoder, BytesSource, DecodeError, Decoder, FlacDecoder, Format, Mp3Decoder,
    AlacDecoder, Mp4AacDecoder, OggFlacDecoder, WavDecoder,
};
use audiodec_fuzz::{call_budget_us, FLOOR_US};
use libfuzzer_sys::fuzz_target;

/// 单个输入最多交付的交错样点数（防止畸形码流无限产出）。
const MAX_SAMPLES: u64 = 4_000_000;

fn classified(err: DecodeError) -> bool {
    matches!(
        err,
        DecodeError::InvalidData
            | DecodeError::Unsupported
            | DecodeError::InvalidArg
            | DecodeError::LimitExceeded
            | DecodeError::NotOpen
            | DecodeError::NotAac
            | DecodeError::HeaderNotFound
            | DecodeError::HeAacSbrUnsupported
            | DecodeError::HeAacPsUnsupported
            | DecodeError::AacProfileUnsupported
    )
}

fuzz_target!(|data: &[u8]| {
    // 第一步：探测。垃圾输入在这里就该被拒；允许拒绝，不允许 panic。
    let mut probe_src = BytesSource::new(Arc::from(data));
    let format = match probe(&mut probe_src) {
        Ok(format) => format,
        Err(err) => {
            assert!(classified(err), "probe 返回未分类错误: {err:?}");
            return;
        }
    };

    // 第二步：按探测结果走真实入口（`open` 内部会再探测一次，这正是要压的重复路径）。
    let mut dec: Box<dyn Decoder> = match format {
        Format::Wav => Box::new(WavDecoder::new()),
        Format::Flac => Box::new(FlacDecoder::new()),
        Format::Mp3 => Box::new(Mp3Decoder::new()),
        Format::Aac => Box::new(AacDecoder::new()),
        Format::OggFlac => Box::new(OggFlacDecoder::new()),
        Format::Mp4 => Box::new(Mp4AacDecoder::new()),
        Format::Alac => Box::new(AlacDecoder::new()),
    };
    if let Err(err) = dec.open(Box::new(BytesSource::new(Arc::from(data)))) {
        assert!(classified(err), "open 返回未分类错误: {err:?}");
        return;
    }

    let nch = usize::from(dec.get_pcm_format().channels).max(1);
    let mut buf = [0f32; 256];
    let mut total = 0u64;
    loop {
        let started = Instant::now();
        let read = dec.read_f32(&mut buf);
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
            Ok(n) => {
                total += n as u64;
                assert!(total <= MAX_SAMPLES, "输出样点超限（{total}）");
                for &v in buf.iter().take(n) {
                    assert!(v.is_finite(), "PCM 出现非有限值");
                }
            }
            Err(err) => {
                assert!(classified(err), "read_f32 返回未分类错误: {err:?}");
                break;
            }
        }
    }

    // 第三步：位置语义与边界（03 8.3：0 / 1 / total-1 / total / >total）。
    let total_frames = dec.get_total_frames();
    for target in [0u64, 1, u64::MAX / 2] {
        match dec.seek(target) {
            Ok(pos) => assert_eq!(dec.get_position(), pos, "seek 返回值与 position 不一致"),
            Err(err) => assert!(classified(err), "seek 返回未分类错误: {err:?}"),
        }
    }
    if let Some(total) = total_frames {
        for target in [total.saturating_sub(1), total, total + 1] {
            if let Err(err) = dec.seek(target) {
                assert!(classified(err), "seek 边界返回未分类错误: {err:?}");
            }
        }
    }
    let _ = dec.close();
});
