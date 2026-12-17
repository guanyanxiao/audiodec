//! 比例因子解码（`scale_factor_data()`）。
//!
//! 差分累积与裁剪口径照 09 C-32 的严格侧执行：
//! 普通带累加后必须落在 `0..=255`，越界即判错（05 T42）；
//! 噪声带首带是 9 位定长、不是霍夫曼（05 T43）；
//! 强度带位置只用于输出，裁剪不改变累积值本身。

use super::bits::BitReader;
use super::huffman::decode_sf_symbol;
use super::ics::{BandCodebooks, IcsInfo, MAX_GROUPS};
use super::sfb::MAX_SFB_LONG;
use crate::error::DecodeError;

/// 霍夫曼符号的中位偏置（1.5 dB）。
pub const DIFF_ZERO: i32 = 60;
/// 噪声带累加起点相对 `global_gain` 的偏置。
pub const NOISE_OFFSET: i32 = 90;
/// 首个噪声带用定长位数表示噪声能量。
pub const NOISE_PRE_BITS: u32 = 9;
/// 定长噪声能量的中位偏置。
pub const NOISE_PRE: i32 = 256;
/// 强度立体声位置裁剪区间。
pub const INTENSITY_CLAMP: (i32, i32) = (-155, 100);
/// 噪声能量裁剪区间。
pub const NOISE_CLAMP: (i32, i32) = (-100, 155);
/// 普通带比例因子上限（含）。
pub const SCALEFACTOR_MAX: i32 = 255;

/// 码本 0：该带不传数据。
pub const ZERO_HCB: u8 = 0;
/// 码本 13：噪声带（PNS）。
pub const NOISE_HCB: u8 = 13;
/// 码本 14/15：强度立体声带。
pub const INTENSITY_HCB2: u8 = 14;
/// 码本 14/15：强度立体声带。
pub const INTENSITY_HCB: u8 = 15;

/// 每带比例因子，语义同参考实现的 `sfo`（已减 100）：反量化增益 = 2^(值/4)。
#[derive(Clone, Copy)]
pub struct ScaleFactors {
    /// 前 `window_groups` 组、每组前 `max_sfb` 项有效。
    pub sfo: [[i16; MAX_SFB_LONG]; MAX_GROUPS],
}

/// 解一个声道的比例因子。
pub fn parse_scalefactors(
    br: &mut BitReader<'_>,
    ics: &IcsInfo,
    cb: &BandCodebooks,
    global_gain: u8,
) -> Result<ScaleFactors, DecodeError> {
    let max_sfb = usize::from(ics.max_sfb);
    let groups = ics.window_groups();
    if groups == 0 || groups > MAX_GROUPS || max_sfb > MAX_SFB_LONG {
        return Err(DecodeError::InvalidData);
    }
    let mut out = ScaleFactors {
        sfo: [[0i16; MAX_SFB_LONG]; MAX_GROUPS],
    };
    let mut gain = i32::from(global_gain);
    let mut noise = i32::from(global_gain) - NOISE_OFFSET;
    let mut position = 0i32;
    let mut noise_first = true;
    for (g, group) in out.sfo.iter_mut().enumerate().take(groups) {
        for (sfb, slot) in group.iter_mut().enumerate().take(max_sfb) {
            let codebook = *cb
                .get(g)
                .and_then(|row| row.get(sfb))
                .ok_or(DecodeError::InvalidData)?;
            *slot = match codebook {
                ZERO_HCB => 0,
                NOISE_HCB => {
                    let diff = if noise_first {
                        noise_first = false;
                        br.read(NOISE_PRE_BITS)? as i32 - NOISE_PRE
                    } else {
                        i32::from(decode_sf_symbol(br)?) - DIFF_ZERO
                    };
                    noise += diff;
                    noise.clamp(NOISE_CLAMP.0, NOISE_CLAMP.1) as i16
                }
                INTENSITY_HCB | INTENSITY_HCB2 => {
                    position += i32::from(decode_sf_symbol(br)?) - DIFF_ZERO;
                    position.clamp(INTENSITY_CLAMP.0, INTENSITY_CLAMP.1) as i16 - 100
                }
                // 1..=11 是普通码本；12 为规范保留值，出现即码流错（09 C-34）。
                1..=11 => {
                    gain += i32::from(decode_sf_symbol(br)?) - DIFF_ZERO;
                    if !(0..=SCALEFACTOR_MAX).contains(&gain) {
                        return Err(DecodeError::InvalidData);
                    }
                    (gain - 100) as i16
                }
                _ => return Err(DecodeError::InvalidData),
            };
        }
    }
    Ok(out)
}
