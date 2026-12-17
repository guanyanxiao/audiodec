//! 频谱数据解码（`spectral_data()`）与反量化。
//!
//! 口径（09 C-32，取严格侧）：
//! - escape 只出现在码本 11（值为 16）；展开方式是"数前导 1 的个数"再读同位数，
//!   规范把整段 escape 序列限制在 22 位内，超限判错（05 T40）。
//! - 码本 3/4/7–11 的符号位在符号之后单独读，每个非零分量 1 位，先高后低。
//! - 码本 9/10 的 12 是合法幅度，不是 escape（本仓自踩，05 T63）。
//! - 短窗的窗组**不等长**，组长度必须由 `scale_factor_grouping` 逐位还原（05 T65）。

use super::bits::BitReader;
use super::huffman::decode_spectral;
use super::ics::{BandCodebooks, IcsInfo};
use super::scf::{ScaleFactors, INTENSITY_HCB, INTENSITY_HCB2, NOISE_HCB, ZERO_HCB};
use super::sfb;
use crate::error::DecodeError;

/// 一个声道一个块的谱线数（长窗 1024，短窗 8×128）。
pub const SPECTRUM_LEN: usize = 1024;
/// 短窗单窗谱线数。
pub const SHORT_LEN: usize = 128;
/// escape 序列允许的最大长度（规范：< 22 位）。
pub const ESCAPE_MAX_BITS: u32 = 21;

/// 解码一个声道的谱线并反量化。
///
/// 只处理普通码本与 escape；噪声带（PNS）与强度立体声带留给后续步骤，
/// 这两类带在这里先写 0，避免把未实现的路径伪装成"解出来了"。
///
/// 脉冲补正（`pulse_data`）必须落在**反量化之前**，所以在这里一并应用（05 T82）。
pub fn decode_spectrum(
    br: &mut BitReader<'_>,
    ics: &IcsInfo,
    cb: &BandCodebooks,
    scf: &ScaleFactors,
    sampling_index: u8,
    pulse: Option<&super::pulse::Pulse>,
) -> Result<[f32; SPECTRUM_LEN], DecodeError> {
    let short = ics.is_short();
    let offsets = sfb::offsets(sampling_index, short).ok_or(DecodeError::InvalidArg)?;
    let max_sfb = usize::from(ics.max_sfb);
    let (group_lengths, groups) = ics.group_lengths();
    let band_base = if short { SHORT_LEN } else { SPECTRUM_LEN };
    let pulse = pulse_adjustments(pulse, offsets, short)?;

    let mut out = [0f32; SPECTRUM_LEN];
    let mut window = 0usize;
    for (g, &windows) in group_lengths.iter().enumerate().take(groups) {
        for sfb in 0..max_sfb {
            let codebook = *cb
                .get(g)
                .and_then(|row| row.get(sfb))
                .ok_or(DecodeError::InvalidData)?;
            // 码本必须穷尽列举（09 C-34）：0/13/14/15 不读频谱数据，1..=11 读，
            // 12 是规范保留值，出现即码流错——不许静默当空带。
            match codebook {
                ZERO_HCB | NOISE_HCB | INTENSITY_HCB2 | INTENSITY_HCB => continue,
                12 => return Err(DecodeError::InvalidData),
                1..=11 => {}
                _ => return Err(DecodeError::InvalidData),
            }
            let start = usize::from(*offsets.get(sfb).ok_or(DecodeError::InvalidData)?);
            let end = usize::from(*offsets.get(sfb + 1).ok_or(DecodeError::InvalidData)?);
            if end > band_base {
                return Err(DecodeError::InvalidData);
            }
            // 比例因子已按 `factor - 100` 存储，反量化增益就是 2^(sfo/4)，不再 +100
            let gain = i32::from(
                *scf.sfo
                    .get(g)
                    .and_then(|row| row.get(sfb))
                    .ok_or(DecodeError::InvalidData)?,
            );
            let scale = pow2_quarter(gain);
            for w in 0..windows {
                let base = if short { (window + w) * SHORT_LEN } else { 0 };
                let band = out
                    .get_mut(base + start..base + end)
                    .ok_or(DecodeError::InvalidData)?;
                // 脉冲只作用于首个长窗，短窗里出现脉冲在本层已被判错
                let hits: [(usize, i32); 4] = if base == 0 {
                    pulse_in_band(&pulse, start, end)
                } else {
                    [(usize::MAX, 0); 4]
                };
                decode_band(br, codebook, band, scale, &hits)?;
            }
        }
        window += windows;
    }
    Ok(out)
}

/// 把脉冲点换算成"绝对谱线下标 + 幅度"，并按规范语义累加（02 T82）。
///
/// 位置是**累加**出来的：`k = swb_offset[start_sfb]`，之后每个 5 位 `pulse_offset`
/// 都加在上一个位置上，不是"逐带偏移"。FFmpeg 与 FAAD2 两源在这一点一致。
fn pulse_adjustments(
    pulse: Option<&super::pulse::Pulse>,
    offsets: &[u16],
    short: bool,
) -> Result<[(usize, i32); 4], DecodeError> {
    let mut out = [(usize::MAX, 0i32); 4];
    let Some(pulse) = pulse else {
        return Ok(out);
    };
    if short {
        // 规范与 FFmpeg 都禁止八短窗出现脉冲工具
        return Err(DecodeError::InvalidData);
    }
    let start = usize::from(
        *offsets
            .get(usize::from(pulse.start_sfb))
            .ok_or(DecodeError::InvalidData)?,
    );
    let mut pos = start;
    for i in 0..usize::from(pulse.count) {
        let &(offset, amp) = pulse.points.get(i).ok_or(DecodeError::Internal)?;
        pos += usize::from(offset);
        if pos >= SPECTRUM_LEN {
            return Err(DecodeError::InvalidData);
        }
        if let Some(slot) = out.get_mut(i) {
            *slot = (pos, 1i32 << amp);
        }
    }
    Ok(out)
}

/// 取出落在 `[start, end)` 区间内的脉冲点，换算成带内局部下标。
fn pulse_in_band(pulse: &[(usize, i32); 4], start: usize, end: usize) -> [(usize, i32); 4] {
    let mut out = [(usize::MAX, 0i32); 4];
    let mut n = 0usize;
    for &(pos, amp) in pulse {
        if pos != usize::MAX && pos >= start && pos < end {
            if let Some(slot) = out.get_mut(n) {
                *slot = (pos - start, amp);
                n += 1;
            }
        }
    }
    out
}

/// 解一个带内的一串谱线（带长由 swb 表决定），写入 `dst`。
fn decode_band(
    br: &mut BitReader<'_>,
    codebook: u8,
    dst: &mut [f32],
    scale: f32,
    pulse: &[(usize, i32); 4],
) -> Result<(), DecodeError> {
    let dim: usize = if codebook <= 4 { 4 } else { 2 };
    // 码本 1/2、5/6 的符号在码表内；3/4（四元组）与 7–11（二元组）另读符号位
    let signed_in_table = matches!(codebook, 1 | 2 | 5 | 6);
    let mut pos = 0usize;
    while pos + dim <= dst.len() {
        let mut values = [0i16; 4];
        let escape = decode_spectral(br, codebook, &mut values)?;
        if !signed_in_table {
            for v in values.iter_mut().take(dim) {
                if *v != 0 && br.read(1)? != 0 {
                    *v = -*v;
                }
            }
        }
        for (i, v) in values.iter().enumerate().take(dim) {
            // 符号位可能已把 `v` 取负，escape 判定必须按绝对值（只有码本 11 的 16）
            let mut q = if escape && v.unsigned_abs() == 16 {
                let magnitude = read_escape(br)? as i32;
                if *v < 0 {
                    -magnitude
                } else {
                    magnitude
                }
            } else {
                i32::from(*v)
            };
            if pulse[0].0 != usize::MAX {
                for &(at, amp) in pulse {
                    if at == pos + i {
                        // 脉冲把幅度往外扩（零按负向）——FAAD2 直译规范；FFmpeg 在零处取正向，见 05 T82
                        q = if q > 0 { q + amp } else { q - amp };
                    }
                }
            }
            let value = match super::pow43::POW43.get(q.unsigned_abs() as usize) {
                Some(&pow) => pow * scale,
                None => return Err(DecodeError::InvalidData),
            };
            let signed = if q < 0 { -value } else { value };
            if let Some(slot) = dst.get_mut(pos + i) {
                *slot = signed;
            }
        }
        pos += dim;
    }
    // 带长不是维度整数倍说明段数据或 swb 表对不上，不做静默截断
    if pos != dst.len() {
        return Err(DecodeError::InvalidData);
    }
    Ok(())
}

/// 读 escape 序列，返回绝对值。
///
/// 数前导 1 的个数 `b`（读到 0 为止），再读 `b` 位；值 = `2^(b+4) + 读出值`。
/// 规范要求整段 < 22 位，`b > 8` 即判错（05 T40）。
fn read_escape(br: &mut BitReader<'_>) -> Result<u32, DecodeError> {
    let mut ones = 0u32;
    while br.read(1)? != 0 {
        ones += 1;
        if 1 + ones + (ones + 4) > ESCAPE_MAX_BITS {
            return Err(DecodeError::InvalidData);
        }
    }
    let bits = ones + 4;
    let extra = br.read(bits)?;
    Ok((1u32 << bits) + extra)
}

/// `2^(k/4)`：整数部分走 2 的幂、小数部分查 4 项表。
///
/// 与参考实现的 `powf` 可能差最后一位，属于"bit-exact 待对齐"的已知差异点
/// （05 T64），不在语法层消化。
pub(crate) fn pow2_quarter(k: i32) -> f32 {
    const FRAC: [f32; 4] = [1.0, 1.189_207_1, core::f32::consts::SQRT_2, 1.681_792_9];
    let quotient = k.div_euclid(4);
    let remainder = k.rem_euclid(4) as usize;
    let mut scale = *FRAC.get(remainder).unwrap_or(&1.0);
    if quotient >= 0 {
        for _ in 0..quotient {
            scale *= 2.0;
        }
    } else {
        for _ in 0..-quotient {
            scale *= 0.5;
        }
    }
    scale
}
