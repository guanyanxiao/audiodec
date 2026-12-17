//! 时域噪声整形（TNS，`tns_data()`）。
//!
//! 语法解析 + 谱线应用（`apply`）。位宽按窗序列分档（05 T74）：`n_filt` 2/1 位、
//! `length` 6/4 位、`order` 5/3 位，`coef_res` 在每窗滤波器列表开头读一次，
//! 系数位宽 = `3 + coef_res - coef_compress`。

use super::bits::BitReader;
use super::ics::IcsInfo;
use super::sfb;
use super::spec::SPECTRUM_LEN;
use crate::error::DecodeError;

/// 单个窗最多 3 个 TNS 滤波器（长窗 `n_filt` 2 位；短窗 1 位，最多 1 个）。
pub const MAX_TNS_FILTERS: usize = 3;
/// 滤波器阶数上限：AAC-LC 长窗 12、短窗 7（05 T75）。
pub const MAX_TNS_ORDER_LONG: usize = 12;
/// 短窗阶数上限。
pub const MAX_TNS_ORDER_SHORT: usize = 7;
/// 系数位宽上限（`3 + coef_res`）。
pub const MAX_TNS_COEF_BITS: u32 = 4;

/// 一个 TNS 滤波器。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TnsFilter {
    /// 覆盖的带宽（`length`）。
    pub length: u8,
    /// 阶数（`order`）。
    pub order: u8,
    /// 方向（1 = 从高频往低频）。
    pub direction: bool,
    /// 系数字长压缩标志。
    pub coef_compress: bool,
    /// 反射系数原始位值（应用时按 `coef_res`/`coef_compress` 换算）。
    pub coefs: [u8; MAX_TNS_ORDER_LONG],
}

/// 一个声道的 TNS 信息，按窗组织。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TnsInfo {
    /// 每个窗的滤波器（只有前 `counts[w]` 个有效）。
    pub filters: [[TnsFilter; MAX_TNS_FILTERS]; 8],
    /// 每个窗的滤波器个数。
    pub counts: [u8; 8],
    /// 每个窗的 `coef_res`（0 = 3 位系数，1 = 4 位系数）。
    pub coef_res: [bool; 8],
}

/// 空 TNS（`tns_data_present == 0`）。
const EMPTY: TnsInfo = TnsInfo {
    filters: [[TnsFilter {
        length: 0,
        order: 0,
        direction: false,
        coef_compress: false,
        coefs: [0; MAX_TNS_ORDER_LONG],
    }; MAX_TNS_FILTERS]; 8],
    counts: [0; 8],
    coef_res: [false; 8],
};

/// 解 `tns_data()`。
pub fn parse(br: &mut BitReader<'_>, ics: &IcsInfo) -> Result<TnsInfo, DecodeError> {
    if br.read(1)? == 0 {
        return Ok(EMPTY);
    }
    let long = !ics.is_short();
    let n_filt_bits = if long { 2 } else { 1 };
    let length_bits = if long { 6 } else { 4 };
    let order_bits = if long { 5 } else { 3 };
    let max_order = if long {
        MAX_TNS_ORDER_LONG
    } else {
        MAX_TNS_ORDER_SHORT
    };
    let windows = if long { 1 } else { 8 };
    let mut info = EMPTY;

    for w in 0..windows {
        let n_filt = br.read(n_filt_bits)? as usize;
        if n_filt > MAX_TNS_FILTERS || (!long && n_filt > 1) {
            return Err(DecodeError::InvalidData);
        }
        *info.counts.get_mut(w).ok_or(DecodeError::Internal)? = n_filt as u8;
        if n_filt == 0 {
            continue;
        }
        // coef_res 每个窗读一次，决定该窗所有滤波器的系数位宽
        let coef_res = br.read(1)? != 0;
        *info.coef_res.get_mut(w).ok_or(DecodeError::Internal)? = coef_res;
        let coef_bits = MAX_TNS_COEF_BITS - u32::from(!coef_res);
        for f in 0..n_filt {
            let length = br.read(length_bits)? as u8;
            let order = br.read(order_bits)? as usize;
            if order > max_order {
                return Err(DecodeError::InvalidData);
            }
            let filter = info
                .filters
                .get_mut(w)
                .and_then(|row| row.get_mut(f))
                .ok_or(DecodeError::InvalidData)?;
            filter.length = length;
            filter.order = order as u8;
            if order == 0 {
                continue;
            }
            filter.direction = br.read(1)? != 0;
            filter.coef_compress = br.read(1)? != 0;
            let bits = coef_bits - u32::from(filter.coef_compress);
            for slot in filter.coefs.iter_mut().take(order) {
                *slot = br.read(bits)? as u8;
            }
        }
    }
    Ok(info)
}

/// 每采样率的 TNS 频带上限（规范 `max_tns_sfb`，长窗 / 短窗；05 T77）。
const MAX_BANDS_LONG: [u8; 13] = [31, 31, 34, 40, 42, 51, 46, 46, 42, 42, 42, 39, 39];
/// 短窗的上限。
const MAX_BANDS_SHORT: [u8; 13] = [9, 9, 10, 14, 14, 14, 14, 14, 14, 14, 14, 14, 14];

/// 位值 → 反射系数。
///
/// 规范把系数定义成**量化角的正弦**：正值除 `base - 0.5`、负值除 `base + 0.5`（都按 π/2 归一），
/// `base` 由 `coef_res` 决定（3 位 → 4、4 位 → 8）。因此这里按公式算，不落常量表（05 T76）。
pub fn reflection_coef(raw: u8, coef_res: bool, coef_compress: bool) -> f32 {
    let bits = MAX_TNS_COEF_BITS - u32::from(!coef_res) - u32::from(coef_compress);
    let mask = (1u8 << bits) - 1;
    let sign = 1u8 << (bits - 1);
    let value = raw & mask;
    // 符号位是**传输的最高位**，按补码还原成带符号整数
    let signed: i8 = if value & sign != 0 {
        (value as i8) - (1i8 << bits)
    } else {
        value as i8
    };
    let base = if coef_res { 8.0f32 } else { 4.0f32 };
    let c = f32::from(signed);
    let scale = if c >= 0.0 {
        (base - 0.5) / core::f32::consts::FRAC_PI_2
    } else {
        (base + 0.5) / core::f32::consts::FRAC_PI_2
    };
    sin_f32(c / scale)
}

/// `sin` 的 `no_std` 实现：抬到 f64 泰勒展开到 `x^13`，误差远小于 f32 的半个 ulp。
///
/// 入参落在 `(-π/2, π/2)`（4 位系数的边界是 ±84.7°），级数在此区间收敛良好。
fn sin_f32(x: f32) -> f32 {
    let x = f64::from(x);
    let x2 = x * x;
    let mut term = x;
    let mut sum = x;
    for k in 1..=6u32 {
        term = -term * x2 / (f64::from(2 * k) * f64::from(2 * k + 1));
        sum += term;
    }
    sum as f32
}

/// 反射系数 → LPC 系数（Levinson 递推；`a[0]` 对应一阶，滤波时做减法）。
#[allow(clippy::indexing_slicing)] // 下标上界：m ≤ order ≤ MAX_TNS_ORDER_LONG
pub fn lpc_coefs(filter: &TnsFilter, coef_res: bool, a: &mut [f32; MAX_TNS_ORDER_LONG]) {
    let mut b = [0.0f32; MAX_TNS_ORDER_LONG];
    for m in 1..=usize::from(filter.order) {
        let k = reflection_coef(filter.coefs[m - 1], coef_res, filter.coef_compress);
        a[m - 1] = k;
        for i in 1..m {
            b[i - 1] = a[i - 1] + k * a[m - i - 1];
        }
        a[..m - 1].copy_from_slice(&b[..m - 1]);
    }
}

/// 在**已完成反量化（含 M/S、PNS）**的谱线上应用 TNS（05 T77）。
///
/// 滤波区间是 `[bottom, top)` 两个频带边界之间的样点；`direction` 决定从高频往低频逐个滤。
/// 区间两端都按 `max_tns_sfb` 与 `max_sfb` 钳制，滤波器状态从零开始（只引用区间内已滤过的样点，
/// 与 FFmpeg / FAAD2 / Symphonia 三源一致）。
pub fn apply(
    info: &TnsInfo,
    ics: &IcsInfo,
    sampling_index: u8,
    spec: &mut [f32; SPECTRUM_LEN],
) -> Result<(), DecodeError> {
    let short = ics.is_short();
    let offsets = sfb::offsets(sampling_index, short).ok_or(DecodeError::Unsupported)?;
    let num_swb = sfb::num_swb(sampling_index, short).ok_or(DecodeError::Unsupported)?;
    let bands = if short {
        &MAX_BANDS_SHORT
    } else {
        &MAX_BANDS_LONG
    };
    let limit = usize::from(
        *bands
            .get(usize::from(sampling_index))
            .ok_or(DecodeError::Unsupported)?,
    )
    .min(usize::from(ics.max_sfb))
    .min(num_swb);
    let windows = if short { 8 } else { 1 };

    for w in 0..windows {
        let count = usize::from(*info.counts.get(w).ok_or(DecodeError::Internal)?);
        let coef_res = *info.coef_res.get(w).ok_or(DecodeError::Internal)?;
        let mut bottom = num_swb;
        for f in 0..count {
            let filter = info
                .filters
                .get(w)
                .and_then(|row| row.get(f))
                .ok_or(DecodeError::Internal)?;
            let top = bottom;
            bottom = top.saturating_sub(usize::from(filter.length));
            let order = usize::from(filter.order);
            if order == 0 {
                continue;
            }
            let start = *offsets
                .get(bottom.min(limit))
                .ok_or(DecodeError::Internal)? as usize;
            let end = *offsets.get(top.min(limit)).ok_or(DecodeError::Internal)? as usize;
            let base = w * 128;
            let size = end.saturating_sub(start);
            if size == 0 {
                continue;
            }
            let mut lpc = [0.0f32; MAX_TNS_ORDER_LONG];
            lpc_coefs(filter, coef_res, &mut lpc);
            let (first, inc) = if filter.direction {
                (base + end - 1, -1i32)
            } else {
                (base + start, 1i32)
            };
            ar_filter(spec, first, inc, size, order, &lpc);
        }
    }
    Ok(())
}

/// 全极点（AR）滤波，原地改写：`y(n) = x(n) - Σ lpc[j] · y(n-j-1)`。
///
/// 状态不另开数组：区间外的样点不会被读到（`j < m`），等价于零初始状态。
#[allow(clippy::indexing_slicing)] // 下标由 first + m·inc 给出，j < m ≤ size，恒在本窗区间内
fn ar_filter(
    spec: &mut [f32; SPECTRUM_LEN],
    first: usize,
    inc: i32,
    size: usize,
    order: usize,
    lpc: &[f32; MAX_TNS_ORDER_LONG],
) {
    let mut idx = first as i32;
    for m in 0..size {
        let cur = idx as usize;
        for (j, k) in lpc.iter().enumerate().take(order.min(m)) {
            let prev = (idx - (j as i32 + 1) * inc) as usize;
            spec[cur] -= spec[prev] * k;
        }
        idx += inc;
    }
}
