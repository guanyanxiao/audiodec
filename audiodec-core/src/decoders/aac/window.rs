//! 加窗与帧间重叠相加。
//!
//! 长窗 2048 点、短窗 256 点；窗表只存前一半（`window_tab`），后一半靠镜像。
//! `LongStart` / `LongStop` 是"左右两半不同形状"的过渡窗，所以加窗接口收左右两个形状。
//! 重叠相加按 AAC 语义：长窗重叠段 1024、短窗 128。

use super::ics::WindowSequence;
use super::window_tab::{KBD_LONG, KBD_SHORT, SINE_LONG, SINE_SHORT};
use crate::error::DecodeError;

/// 长窗重叠段长度（也是长窗半窗长度）。
pub const LONG_HALF: usize = 1024;
/// 短窗重叠段长度（也是短窗半窗长度）。
pub const SHORT_HALF: usize = 128;
/// 一帧输出采样数。
pub const FRAME_LEN: usize = 1024;

/// 窗形状。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// 正弦窗。
    Sine,
    /// KBD（Kaiser-Bessel derived）窗。
    Kbd,
}

fn half_table(shape: Shape, long: bool) -> &'static [f32] {
    match (shape, long) {
        (Shape::Sine, true) => &SINE_LONG,
        (Shape::Kbd, true) => &KBD_LONG,
        (Shape::Sine, false) => &SINE_SHORT,
        (Shape::Kbd, false) => &KBD_SHORT,
    }
}

/// 帧间重叠状态（保存上一帧窗后的后半段）。
#[derive(Debug)]
pub struct Overlap {
    prev: [f32; LONG_HALF],
}

impl Default for Overlap {
    fn default() -> Self {
        Self::new()
    }
}

impl Overlap {
    /// 全零初始状态（每个声道一份）。
    pub const fn new() -> Self {
        Self {
            prev: [0.0; LONG_HALF],
        }
    }

    /// 长窗（含 `LongStart` / `LongStop`）：`windowed` 是已乘窗的 2048 点。
    #[allow(clippy::indexing_slicing)] // `out` 长度已校验，下标都在界内
    pub fn push_long(&mut self, windowed: &[f32], out: &mut [f32]) -> Result<(), DecodeError> {
        if windowed.len() != 2 * LONG_HALF || out.len() != FRAME_LEN {
            return Err(DecodeError::Internal);
        }
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = self.prev[i] + windowed[i];
        }
        self.prev.copy_from_slice(&windowed[LONG_HALF..]);
        Ok(())
    }
}

/// 短窗起始偏移：八短窗整组放在帧缓冲的 `[448, 1472)`。
///
/// 448 = `(1024 - 128) / 2`，`LongStart` / `LongStop` 的直通段也按这个偏移对齐，
/// 三条路径必须用同一个常数，否则长↔短切换处每帧错位（05 T83）。
pub const SHORT_OFFSET: usize = 448;

/// 给长窗家族（`OnlyLong` / `LongStart` / `LongStop`）的 2048 点 IMDCT 输出乘窗。
///
/// 左半用上一帧的窗形（`prev`）、右半用当前帧的窗形（`cur`）；过渡窗的直通段按
/// `SHORT_OFFSET` 对齐：`LongStart` 右半 = `[1×448][短窗落下 128][0×448]`，
/// `LongStop` 左半 = `[0×448][短窗升起 128][1×448]`。
#[allow(clippy::indexing_slicing)] // 长度已校验，所有下标都由 `SHORT_OFFSET`/`len` 定界
pub fn apply_long(
    seq: WindowSequence,
    prev: Shape,
    cur: Shape,
    data: &mut [f32],
) -> Result<(), DecodeError> {
    let len = LONG_HALF;
    if data.len() != 2 * len || seq == WindowSequence::EightShort {
        return Err(DecodeError::Internal);
    }
    let lw = half_table(prev, true);
    let cw = half_table(cur, true);
    let sw_prev = half_table(prev, false);
    let sw_cur = half_table(cur, false);

    // 左半
    if seq == WindowSequence::LongStop {
        for v in data.iter_mut().take(SHORT_OFFSET) {
            *v = 0.0;
        }
        for i in 0..SHORT_HALF {
            data[SHORT_OFFSET + i] *= sw_prev[i];
        }
    } else {
        for (i, v) in data.iter_mut().enumerate().take(len) {
            *v *= lw[i];
        }
    }

    // 右半
    if seq == WindowSequence::LongStart {
        for i in 0..SHORT_HALF {
            let idx = len + SHORT_OFFSET + i;
            data[idx] *= sw_cur[SHORT_HALF - 1 - i];
        }
        for v in data.iter_mut().skip(len + SHORT_OFFSET + SHORT_HALF) {
            *v = 0.0;
        }
    } else {
        for (i, w) in cw.iter().enumerate() {
            data[2 * len - 1 - i] *= w;
        }
    }
    Ok(())
}

/// 八短窗：8 个 256 点 IMDCT 输出逐窗乘窗，按 128 步长叠加进 2048 点帧缓冲。
///
/// 第 1 个短窗的左半用上一帧窗形（`prev`），其余全部用当前帧窗形（`cur`）。
/// `blocks` 是 8×256 的 IMDCT 输出，`buf` 会被清零后写入。
#[allow(clippy::indexing_slicing)] // 长度已校验；`SHORT_OFFSET + 128*k + i < 1472`
pub fn apply_short(
    prev: Shape,
    cur: Shape,
    blocks: &[f32],
    buf: &mut [f32],
) -> Result<(), DecodeError> {
    let n = 2 * SHORT_HALF;
    if blocks.len() != 8 * n || buf.len() != 2 * LONG_HALF {
        return Err(DecodeError::Internal);
    }
    let sw_prev = half_table(prev, false);
    let sw_cur = half_table(cur, false);
    for v in buf.iter_mut() {
        *v = 0.0;
    }
    for k in 0..8 {
        let block = blocks.get(k * n..k * n + n).ok_or(DecodeError::Internal)?;
        let left = if k == 0 { sw_prev } else { sw_cur };
        let base = SHORT_OFFSET + k * SHORT_HALF;
        for i in 0..SHORT_HALF {
            buf[base + i] += block[i] * left[i];
        }
        for i in 0..SHORT_HALF {
            buf[base + SHORT_HALF + i] += block[SHORT_HALF + i] * sw_cur[SHORT_HALF - 1 - i];
        }
    }
    Ok(())
}
