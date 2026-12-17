//! 声道对处理：M/S 立体声。
//!
//! 口径（09 C-32，取三源里更严的一侧，05 T70）：
//! - 只有两声道同一带都是普通码本（`< NOISE_HCB`）时才合并；
//!   任一侧是噪声带或强度立体声带都必须跳过。
//! - 合并式：`mid' = mid + side`、`side' = mid - side`（先算 `tmp = mid - side`）。

use super::ics::{BandCodebooks, IcsInfo};
use super::scf::NOISE_HCB;
use super::sfb;
use super::spec::{SHORT_LEN, SPECTRUM_LEN};
use crate::error::DecodeError;

/// 按 `ms_mask_present` / `ms_used` 逐带做 M/S 合并。
///
/// `ms_mask_present`：0 全不用、1 逐带位图、2 全用；3 已在解析层判错。
#[allow(clippy::too_many_arguments)]
pub fn apply_ms(
    left: &mut [f32; SPECTRUM_LEN],
    right: &mut [f32; SPECTRUM_LEN],
    ics: &IcsInfo,
    left_cb: &BandCodebooks,
    right_cb: &BandCodebooks,
    ms_mask_present: u8,
    ms_used: u128,
    sampling_index: u8,
) -> Result<(), DecodeError> {
    if ms_mask_present == 0 {
        return Ok(());
    }
    let short = ics.is_short();
    let offsets = sfb::offsets(sampling_index, short).ok_or(DecodeError::InvalidArg)?;
    let max_sfb = usize::from(ics.max_sfb);
    let (group_lengths, groups) = ics.group_lengths();
    let band_base = if short { SHORT_LEN } else { SPECTRUM_LEN };
    let mut window = 0usize;

    for (g, &windows) in group_lengths.iter().enumerate().take(groups) {
        for sfb in 0..max_sfb {
            let bit = g * max_sfb + sfb;
            let used = ms_mask_present == 2 || (ms_mask_present == 1 && (ms_used >> bit) & 1 == 1);
            if !used {
                continue;
            }
            let left_book = *left_cb
                .get(g)
                .and_then(|row| row.get(sfb))
                .ok_or(DecodeError::InvalidData)?;
            let right_book = *right_cb
                .get(g)
                .and_then(|row| row.get(sfb))
                .ok_or(DecodeError::InvalidData)?;
            if left_book >= NOISE_HCB || right_book >= NOISE_HCB {
                continue;
            }
            let start = usize::from(*offsets.get(sfb).ok_or(DecodeError::InvalidData)?);
            let end = usize::from(*offsets.get(sfb + 1).ok_or(DecodeError::InvalidData)?);
            if end > band_base || start >= end {
                return Err(DecodeError::InvalidData);
            }
            for w in 0..windows {
                let base = if short { (window + w) * SHORT_LEN } else { 0 };
                let l = left
                    .get_mut(base + start..base + end)
                    .ok_or(DecodeError::InvalidData)?;
                let r = right
                    .get_mut(base + start..base + end)
                    .ok_or(DecodeError::InvalidData)?;
                for (m, s) in l.iter_mut().zip(r.iter_mut()) {
                    let tmp = *m - *s;
                    *m += *s;
                    *s = tmp;
                }
            }
        }
        window += windows;
    }
    Ok(())
}
