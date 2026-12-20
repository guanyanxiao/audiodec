//! ALAC 的自适应 LPC 重建与双声道去相关（09 C-50）。

use alloc::vec::Vec;

use crate::error::DecodeError;

/// 取第 `i` 个元素（内部不变量，越界即内部错误）。
#[inline]
fn at(v: &[i32], i: usize) -> Result<i32, DecodeError> {
    v.get(i).copied().ok_or(DecodeError::Internal)
}

/// 写第 `i` 个元素。
#[inline]
fn put(v: &mut [i32], i: usize, x: i32) -> Result<(), DecodeError> {
    *v.get_mut(i).ok_or(DecodeError::Internal)? = x;
    Ok(())
}

/// 按 `bps` 位符号扩展（`bps` 1..=32）。
#[inline]
fn sext(v: i32, bps: u32) -> i32 {
    if bps >= 32 {
        return v;
    }
    (v.wrapping_shl(32 - bps)) >> (32 - bps)
}

/// 符号函数：正 1、负 -1、零 0。
#[inline]
fn sign_only(v: i32) -> i32 {
    if v > 0 {
        1
    } else if v < 0 {
        -1
    } else {
        0
    }
}

/// 自适应 FIR：把残差 `err` 重建为样本写入 `out`（长度相同），`coefs` 会被就地调整。
///
/// `order == 0` 直接照抄，`order == 31` 走一阶预测（都是规范里的特例）。
pub(super) fn predict(
    err: &[i32],
    out: &mut [i32],
    bps: u32,
    coefs: &mut [i16],
    order: usize,
    quant: u32,
) -> Result<(), DecodeError> {
    let n = out.len().min(err.len());
    if n == 0 {
        return Ok(());
    }
    put(out, 0, at(err, 0)?)?;
    if n == 1 {
        return Ok(());
    }
    if order == 0 {
        for i in 1..n {
            put(out, i, at(err, i)?)?;
        }
        return Ok(());
    }
    if order == 31 {
        for i in 1..n {
            let v = at(out, i - 1)?.wrapping_add(at(err, i)?);
            put(out, i, sext(v, bps))?;
        }
        return Ok(());
    }

    // 预热：前 `order` 个样本是累加。
    let warm = order.min(n - 1);
    for i in 1..=warm {
        let v = at(out, i - 1)?.wrapping_add(at(err, i)?);
        put(out, i, sext(v, bps))?;
    }

    let round = 1i32.wrapping_shl(quant.saturating_sub(1));
    let mut i = warm + 1;
    while i < n {
        // 预测窗：`d = x[i-order-1]`，参照样本 `x[i-order+j]`。
        let base = i - order;
        let d = at(out, base - 1)?;
        let mut val: i32 = 0;
        for j in 0..order {
            let pj = at(out, base + j)?;
            let c = i32::from(*coefs.get(j).ok_or(DecodeError::Internal)?);
            val = val.wrapping_add(pj.wrapping_sub(d).wrapping_mul(c));
        }
        val = val.wrapping_add(round) >> quant;
        let error = at(err, i)?;
        val = val.wrapping_add(d).wrapping_add(error);
        put(out, i, sext(val, bps))?;

        // 系数自适应：残差还没被"吃掉"就继续修。
        let error_sign = sign_only(error);
        if error_sign != 0 {
            let mut left = error as u32;
            let mut j = 0usize;
            while j < order {
                if (left as i32).wrapping_mul(error_sign) <= 0 {
                    break;
                }
                let dv = d.wrapping_sub(at(out, base + j)?);
                let sign = sign_only(dv).wrapping_mul(error_sign);
                let coef = *coefs.get(j).ok_or(DecodeError::Internal)?;
                *coefs.get_mut(j).ok_or(DecodeError::Internal)? = coef.wrapping_sub(sign as i16);
                let scaled = dv.wrapping_mul(sign);
                let step = (scaled >> quant).wrapping_mul(j as i32 + 1) as u32;
                left = left.wrapping_sub(step);
                j += 1;
            }
        }
        i += 1;
    }
    Ok(())
}

/// 双声道去相关：`l -= (r * weight) >> shift`，`r += l`（中/侧还原）。
pub(super) fn decorrelate(
    out: &mut [Vec<i32>],
    n: usize,
    shift: u32,
    weight: u32,
) -> Result<(), DecodeError> {
    let (left, right) = out.split_at_mut(1);
    let l = left.first_mut().ok_or(DecodeError::Internal)?;
    let r = right.first_mut().ok_or(DecodeError::Internal)?;
    for i in 0..n {
        let a = at(l, i)?;
        let b = at(r, i)?;
        let prod = (b as u32).wrapping_mul(weight) as i32;
        let a = a.wrapping_sub(prod >> shift);
        let b = b.wrapping_add(a);
        put(l, i, b)?;
        put(r, i, a)?;
    }
    Ok(())
}

/// 把 `extra_bits` 位尾数拼回低位。
pub(super) fn append_extra_bits(
    out: &mut [Vec<i32>],
    extra: &[Vec<u32>],
    n: usize,
    extra_bits: u32,
) -> Result<(), DecodeError> {
    let channels = out.len().min(extra.len());
    for ch in 0..channels {
        let dst = out.get_mut(ch).ok_or(DecodeError::Internal)?;
        let src = extra.get(ch).ok_or(DecodeError::Internal)?;
        for i in 0..n {
            let v = at(dst, i)? as u32;
            let tail = *src.get(i).ok_or(DecodeError::Internal)?;
            put(dst, i, (v.wrapping_shl(extra_bits) | tail) as i32)?;
        }
    }
    Ok(())
}
