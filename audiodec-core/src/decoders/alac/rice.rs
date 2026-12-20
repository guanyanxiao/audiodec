//! ALAC 的 Golomb-Rice 残差解码（09 C-50）。
//!
//! 参数换算按规范：`mult = rice_history_mult * cookie.pb / 4`，历史初值 `cookie.mb`，
//! 参数上限 `cookie.kb`（`kb == 0` 的流调用方已拒）。

use super::Bits;
use crate::error::DecodeError;

/// `floor(log2(v))`；`v == 0` 取 `0`（与 C 侧 `av_log2` 一致）。
fn log2(v: u32) -> u32 {
    if v == 0 {
        0
    } else {
        31 - v.leading_zeros()
    }
}

/// 解一个标量：一元码 0..=9，`> 8` 走 `bps` 位直读的替代编码。
fn scalar(bits: &mut Bits<'_>, k: u32, bps: u32) -> Result<u32, DecodeError> {
    let mut x = bits.unary9()?;
    if x > 8 {
        return bits.u32(bps);
    }
    if k != 1 {
        let extrabits = bits.peek(k)?;
        // 乘 2^k - 1，再补 `k` 位近似值。
        x = (x << k) - x;
        if extrabits > 1 {
            x += extrabits - 1;
            bits.skip(k)?;
        } else {
            bits.skip(k - 1)?;
        }
    }
    Ok(x)
}

/// 解满 `out`（长度即样点数）。
pub(super) fn decompress(
    bits: &mut Bits<'_>,
    out: &mut [i32],
    bps: u32,
    initial: u32,
    mult: u32,
    limit: u32,
) -> Result<(), DecodeError> {
    let n = out.len();
    let mut history = initial;
    let mut sign_modifier = 0u32;
    let mut i = 0usize;
    while i < n {
        let k = log2((history >> 9) + 3).min(limit);
        let mut x = scalar(bits, k, bps)?;
        x = x.wrapping_add(sign_modifier);
        sign_modifier = 0;
        // 折半还原符号：`(x >> 1) ^ -(x & 1)`。
        *out.get_mut(i).ok_or(DecodeError::Internal)? = ((x >> 1) as i32) ^ -((x & 1) as i32);
        history = if x > 0xffff {
            0xffff
        } else {
            history
                .wrapping_add(x.wrapping_mul(mult))
                .wrapping_sub(history.wrapping_mul(mult) >> 9)
        };
        // 历史足够小：后面可能跟一段"零点块"。
        if history < 128 && i + 1 < n {
            let k = (7 - log2(history) + ((history + 16) >> 6)).min(limit);
            let block = scalar(bits, k, 16)?;
            let room = n - i - 1;
            let block = block as usize;
            if block > room {
                return Err(DecodeError::InvalidData);
            }
            if block > 0 {
                for slot in out.iter_mut().skip(i + 1).take(block) {
                    *slot = 0;
                }
                i += block;
            }
            if block <= 0xffff {
                sign_modifier = 1;
            }
            history = 0;
        }
        i += 1;
    }
    Ok(())
}
