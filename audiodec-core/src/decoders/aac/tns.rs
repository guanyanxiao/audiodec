//! 时域噪声整形（TNS，`tns_data()`）。
//!
//! 当前只做**语法解析**：把位按规范读干净，供后续 `spectral_data` 对齐，并为下一步滤波准备参数。
//! 位宽按窗序列分档（05 T74）：`n_filt` 2/1 位、`length` 6/4 位、`order` 5/3 位，
//! 且 `coef_res` 在每窗滤波器列表开头读一次，系数位宽 = `3 + coef_res - coef_compress`。

use super::bits::BitReader;
use super::ics::IcsInfo;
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
