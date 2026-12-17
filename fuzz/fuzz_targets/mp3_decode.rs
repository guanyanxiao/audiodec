#![no_main]
//! MP3 解码路径的 libFuzzer 目标（07 第四编、00 第五编 M3 出口）。
//!
//! 断言口径同 `wav_decode` / `flac_decode`：只允许明确的拒绝，
//! 绝不允许 panic / 越界 / hang / INTERNAL。
//! 额外一条：畸形输入不得让解码器无限产出——累计样点超过上限即判失败。

use std::sync::Arc;

use audiodec_core::{probe, BytesSource, DecodeError, Decoder, Mp3Decoder};
use libfuzzer_sys::fuzz_target;
use std::time::Instant;

/// 单个 fuzz 输入允许解出的样点上限（按 8 声道算 ≈ 1M 帧 ≈ 21 分钟音频）。
/// fuzz 输入最长不过几十 KB，正常 MP3 远达不到；超限说明解码器丢失了终止条件。
const MAX_SAMPLES: u64 = 8_000_000;

/// 单次读取的耗时预算基准：1024 采样 = 100 ms（44.1k/48k），按本次返回的样点数等比换算，
/// 不足 1024 按 1024 计（缓冲解码器一次调用可能解一整块，返回值却很小）。
/// 挂起与 panic 同等严重，纯崩溃检测抓不到「进程卡死」。
/// 调整阈值只允许因硬件基准变化，且必须在 05 记原因与前后值（当前记录见 05 T89）。
const FRAME_BUDGET_US: u128 = 100_000;

/// 本次调用按多少采样计预算；`Ok(0)` 与异常按 1024 计。
fn samples_budget(read: &Result<usize, DecodeError>, nch: usize) -> u128 {
    match read {
        Ok(n) if *n >= 1024 => (*n / nch.max(1)) as u128,
        _ => 1024,
    }
}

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

    let mut dec = Mp3Decoder::new();
    if dec
        .open(Box::new(BytesSource::new(Arc::from(data))))
        .is_err()
    {
        return;
    }

    let nch = usize::from(dec.get_pcm_format().channels).max(1);
    let mut total = 0u64;
    let mut buf16 = vec![0i16; 1152 * nch];
    loop {
        let started = Instant::now();
        let read = dec.read_i16(&mut buf16);
        let elapsed = started.elapsed().as_micros();
        let budget = FRAME_BUDGET_US * samples_budget(&read, nch) / 1024;
        assert!(
            elapsed <= budget,
            "read timeout: {elapsed} us > {budget} us"
        );
        match read {
            Ok(0) => break,
            Ok(n) => total += n as u64,
            Err(err) => {
                assert!(classified(err), "read_i16 返回未分类错误: {err:?}");
                break;
            }
        }
        assert!(
            total <= MAX_SAMPLES,
            "输出样点超限（{total}），疑似无终止条件"
        );
    }

    // 三条换算路径都要走到（02 C-05）。
    let mut buf32 = vec![0i32; 1152 * nch];
    if let Err(err) = dec.read_i32(&mut buf32) {
        assert!(classified(err), "read_i32 返回未分类错误: {err:?}");
    }
    let mut buff = vec![0f32; 1152 * nch];
    if let Err(err) = dec.read_f32(&mut buff) {
        assert!(classified(err), "read_f32 返回未分类错误: {err:?}");
    }

    // seek 路径：帧首、帧中、越末尾钳位。
    let _ = dec.seek(0);
    let _ = dec.seek(1);
    let _ = dec.seek(dec.get_total_frames().unwrap_or(0) / 2);
    let _ = dec.seek(u64::MAX / 2);
    let _ = dec.close();
});
