//! 感知噪声替换（PNS，`NOISE_HCB` 带）。
//!
//! 口径（09 C-32）：
//! - 噪声带的增益直接是 `2^(sfo/4)`——`sfo` 已经含 `-NOISE_OFFSET` 的偏移，
//!   **不再加 100**（05 T69）。把它当普通带算会让整条噪声带的能量高 2^25 倍。
//! - 规范只约束"带能量"，不规定伪随机序列；本仓沿用与参考实现相同的 32 位 LCG，
//!   目的是让整帧 PCM 能与参考实现对拍，而不是把序列当规范。
//! - 噪声带不参与 M/S（见 `stereo::apply_ms`）。

use super::ics::{BandCodebooks, IcsInfo};
use super::scf::{ScaleFactors, NOISE_HCB};
use super::sfb;
use super::spec::{pow2_quarter, SHORT_LEN, SPECTRUM_LEN};
use crate::error::DecodeError;

/// 噪声发生器状态：与参考实现同口径的 32 位线性同余。
#[derive(Debug, Clone, Copy)]
pub struct PnsState {
    state: u32,
}

impl Default for PnsState {
    fn default() -> Self {
        Self::new()
    }
}

impl PnsState {
    /// 参考实现的初始种子。
    pub const fn new() -> Self {
        Self { state: 0x1f2e_3d4c }
    }

    /// 推进一次并返回本次的值（按 `i32` 当作浮点值使用）。
    fn next(&mut self) -> f32 {
        self.state = self
            .state
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        self.state as i32 as f32
    }
}

/// 把噪声带的谱线填成"带能量 = 增益²"的伪随机向量。
///
/// 非噪声带保持原样；必须在 M/S 之前调用（与规范的处理顺序一致）。
pub fn substitute(
    spec: &mut [f32; SPECTRUM_LEN],
    ics: &IcsInfo,
    cb: &BandCodebooks,
    scf: &ScaleFactors,
    sampling_index: u8,
    state: &mut PnsState,
) -> Result<(), DecodeError> {
    let short = ics.is_short();
    let offsets = sfb::offsets(sampling_index, short).ok_or(DecodeError::InvalidArg)?;
    let max_sfb = usize::from(ics.max_sfb);
    let (group_lengths, groups) = ics.group_lengths();
    let band_base = if short { SHORT_LEN } else { SPECTRUM_LEN };
    let mut window = 0usize;

    for (g, &windows) in group_lengths.iter().enumerate().take(groups) {
        for sfb in 0..max_sfb {
            let codebook = *cb
                .get(g)
                .and_then(|row| row.get(sfb))
                .ok_or(DecodeError::InvalidData)?;
            if codebook != NOISE_HCB {
                continue;
            }
            let start = usize::from(*offsets.get(sfb).ok_or(DecodeError::InvalidData)?);
            let end = usize::from(*offsets.get(sfb + 1).ok_or(DecodeError::InvalidData)?);
            if end > band_base || start >= end {
                return Err(DecodeError::InvalidData);
            }
            let gain = pow2_quarter(i32::from(
                *scf.sfo
                    .get(g)
                    .and_then(|row| row.get(sfb))
                    .ok_or(DecodeError::InvalidData)?,
            ));
            for w in 0..windows {
                let base = if short { (window + w) * SHORT_LEN } else { 0 };
                let band = spec
                    .get_mut(base + start..base + end)
                    .ok_or(DecodeError::InvalidData)?;
                fill_band(band, gain, state);
            }
        }
        window += windows;
    }
    Ok(())
}

/// 正确舍入的 `sqrtf`。
///
/// `no_std` 环境没有 `f32::sqrt`，而噪声带归一化必须与参考实现的 `sqrtf` 逐位一致，
/// 所以这里用整数平方根 + 最近舍入自己算（不是近似的牛顿迭代），
/// 结论见 05 T71：与 `sqrtf` 在全部可测输入上逐位相同。
pub(super) fn sqrt_f32(x: f32) -> f32 {
    if x == 0.0 {
        return 0.0;
    }
    let bits = x.to_bits();
    let mut exp = ((bits >> 23) & 0xFF) as i32;
    let mut mant = bits & 0x7F_FFFF;
    if exp == 0 {
        // 次正规数：先规格化，指数按实际左移量回退
        let shift = mant.leading_zeros() as i32 - 8;
        if shift <= 0 {
            return 0.0;
        }
        mant <<= shift;
        exp = 1 - shift;
    }
    mant |= 1 << 23;
    let mut m = u64::from(mant);
    let mut scale_exp = exp - 127 - 23;
    if scale_exp & 1 != 0 {
        // 指数为奇数时把尾数左移一位，凑成偶数指数，后面才能直接折半
        m <<= 1;
        scale_exp -= 1;
    }
    let half = scale_exp / 2;
    let n = m << 24;
    let mut root = isqrt_u64(n);
    let rem = n - root * root;
    if rem > root {
        root += 1; // 最近舍入：比较 (r+0.5)² 与 n
    }
    let mut exp_out = half - 12 + 23;
    if root >= 1 << 24 {
        root >>= 1;
        exp_out += 1;
    }
    let field = exp_out + 127;
    if field <= 0 {
        // 次正规结果：直接截断到可表示的位数（PNS 的实际输入不会走到这里）
        let shift = (1 - field) as u32;
        let sig = (root as u32) >> shift;
        return f32::from_bits(sig);
    }
    if field >= 255 {
        return f32::INFINITY;
    }
    f32::from_bits(((field as u32) << 23) | ((root as u32) & 0x7F_FFFF))
}

/// 整数平方根（向下取整）。
fn isqrt_u64(n: u64) -> u64 {
    if n == 0 {
        return 0;
    }
    let mut x = 1u64 << (64 - n.leading_zeros()).div_ceil(2);
    loop {
        let next = (x + n / x) / 2;
        if next >= x {
            return x;
        }
        x = next;
    }
}

/// 填一条带：先取随机数求和，再统一缩放，保证 `Σx² = gain²`。
fn fill_band(band: &mut [f32], gain: f32, state: &mut PnsState) {
    let mut energy = 0f32;
    for slot in band.iter_mut() {
        let value = state.next();
        *slot = value;
        energy += value * value;
    }
    if energy > 0.0 {
        let scale = gain / sqrt_f32(energy);
        for slot in band.iter_mut() {
            *slot *= scale;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sqrt_f32;

    #[test]
    fn sqrt_zero_returns_zero() {
        // T117 根因回归：0 不能走入次正规数分支产出非零次正规值，
        // 否则 SBR 的 `s_m != 0` 会误判为有正弦分量并跳过噪声底。
        assert_eq!(sqrt_f32(0.0).to_bits(), 0);
    }
}
