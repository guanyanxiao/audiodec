#![no_main]
//! AAC-LC 解码路径的 libFuzzer 目标（00 第五编 M3.5 出口、04 第八编）。
//!
//! 断言口径同其余 target：只允许明确的拒绝，绝不允许 panic / 越界 / hang / INTERNAL，
//! 并且畸形输入不得让解码器无限产出样点。
//!
//! 注意：AAC 尚未接入统一入口（`open()` 仍返回 `Unsupported`），故本目标直接压
//! ADTS 切帧 + 整帧解码这条内核链路。

use std::time::Instant;

use audiodec_core::decoders::aac::adts::AdtsFrames;
use audiodec_core::decoders::aac::frame::{FrameDecoder, FRAME_SAMPLES};
use audiodec_core::DecodeError;
use audiodec_fuzz::{call_budget_us, FLOOR_US};
use libfuzzer_sys::fuzz_target;

/// 单个输入允许解出的样点上限（按 2 声道 ≈ 4000 帧）。
const MAX_SAMPLES: u64 = 8_000_000;
/// 单个输入最多处理的帧数（防止畸形码流把 ADTS 迭代拖成 hang）。
const MAX_FRAMES: usize = 4096;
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
    let Ok(frames) = AdtsFrames::new(data) else {
        return;
    };
    let mut decoder: Option<FrameDecoder> = None;
    let mut pcm = vec![0.0f32; 2 * FRAME_SAMPLES];
    let mut total = 0u64;
    for (at, hdr) in frames.take(MAX_FRAMES) {
        let start = at + hdr.header_len();
        let end = at + hdr.frame_len;
        if end > data.len() || start > end {
            break;
        }
        let Some(payload) = data.get(start..end) else {
            break;
        };
        let dec = decoder.get_or_insert_with(|| FrameDecoder::new(hdr.sampling_index));
        let started = Instant::now();
        let decoded = dec.decode_block(payload, &mut pcm);
        let elapsed = started.elapsed().as_micros();
        let budget = call_budget_us(hdr.samples() as usize, 1, FLOOR_US);
        assert!(
            elapsed <= budget,
            "decode timeout: {elapsed} us > {budget} us（{} 采样）",
            hdr.samples()
        );
        match decoded {
            Ok(info) => {
                total += (info.channels * info.samples) as u64;
                assert!(
                    total <= MAX_SAMPLES,
                    "输出样点超限（{total}），疑似无终止条件"
                );
            }
            Err(err) => assert!(classified(err), "decode_block 返回未分类错误: {err:?}"),
        }
        for &v in pcm.iter().take(2 * FRAME_SAMPLES) {
            assert!(v.is_finite(), "PCM 出现非有限值");
        }
    }
});
