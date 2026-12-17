//! 加窗与帧间重叠相加。
//!
//! 长窗 2048 点、短窗 256 点；窗表只存前一半（`window_tab`），后一半靠镜像。
//! `LongStart` / `LongStop` 是"左右两半不同形状"的过渡窗，所以加窗接口收左右两个形状。
//! 重叠相加按 AAC 语义：长窗重叠段 1024、短窗 128。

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

/// 给一个 `2M` 点 IMDCT 输出乘窗：前半用 `left` 升起、后半用 `right` 落下。
#[allow(clippy::indexing_slicing)] // 长度已校验，`i` 与 `2*len-1-i` 都在界内
pub fn apply(left: Shape, right: Shape, data: &mut [f32]) -> Result<(), DecodeError> {
    let len = data.len() / 2;
    if !data.len().is_multiple_of(2) || (len != LONG_HALF && len != SHORT_HALF) {
        return Err(DecodeError::Internal);
    }
    let long = len == LONG_HALF;
    let lw = half_table(left, long);
    let rw = half_table(right, long);
    for (i, v) in data.iter_mut().enumerate().take(len) {
        *v *= lw[i];
    }
    for (i, &w) in rw.iter().enumerate().take(len) {
        let idx = 2 * len - 1 - i;
        data[idx] *= w;
    }
    Ok(())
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

    /// `EightShort`：8 个已乘窗的 256 点，按 128 步长叠加。
    ///
    /// 第 8 个短窗的后 128 点溢到下一帧，所以 `prev` 只有前 128 个非零。
    #[allow(clippy::indexing_slicing)] // 长度已校验，`acc` 的 1152 项由 8×128 步长覆盖
    pub fn push_short(&mut self, windows: &[f32], out: &mut [f32]) -> Result<(), DecodeError> {
        let n = 2 * SHORT_HALF;
        if windows.len() != 8 * n || out.len() != FRAME_LEN {
            return Err(DecodeError::Internal);
        }
        let mut acc = [0.0f32; FRAME_LEN + SHORT_HALF];
        for (w, blk) in windows.chunks_exact(n).enumerate() {
            for (j, &v) in blk.iter().enumerate() {
                acc[w * SHORT_HALF + j] += v;
            }
        }
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = self.prev[i] + acc[i];
        }
        self.prev = [0.0; LONG_HALF];
        self.prev[..SHORT_HALF].copy_from_slice(&acc[FRAME_LEN..]);
        Ok(())
    }
}
