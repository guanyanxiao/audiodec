//! 霍夫曼解码（M3.5：当前只做码本 0，即比例因子差值符号）。

use super::bits::BitReader;
use super::hufftab_sf::{MAX_CODE_LEN, SF_CODE, SF_LEN, SF_OFFSET, SF_SYM};
use crate::error::DecodeError;

/// 码本 0 的"符号 → 码字"，仅供测试与样本构造使用。
///
/// 走的是同一张表，避免测试自带一份编码表而与解码不一致。
pub fn sf_codeword(symbol: u8) -> Option<(u32, u8)> {
    let idx = SF_SYM.iter().position(|&sym| sym == symbol)?;
    Some((*SF_CODE.get(idx)?, *SF_LEN.get(idx)?))
}

/// 解一个比例因子差值符号（码本 0，121 个码字，最大码长 19）。
///
/// 表按 (码长, 码字) 升序存放，`SF_OFFSET[len]` 给出该长度的区间，
/// 因此逐位推进到某长度后只需在该长度的小区间里线性比对。
pub fn decode_sf_symbol(br: &mut BitReader<'_>) -> Result<u8, DecodeError> {
    let mut code = 0u32;
    for len in 1..=MAX_CODE_LEN {
        code = (code << 1) | br.read(1)?;
        let start = usize::from(*SF_OFFSET.get(len).ok_or(DecodeError::InvalidData)?);
        let end = usize::from(*SF_OFFSET.get(len + 1).ok_or(DecodeError::InvalidData)?);
        let (codes, syms) = (
            SF_CODE.get(start..end).unwrap_or(&[]),
            SF_SYM.get(start..end).unwrap_or(&[]),
        );
        for (&candidate, &symbol) in codes.iter().zip(syms) {
            if candidate == code {
                return Ok(symbol);
            }
        }
    }
    Err(DecodeError::InvalidData)
}

/// 频谱码本的最长码字位数。
///
/// 不是直觉里的 12 位：码本 3 最长 16 位、码本 5 达 13 位、码本 9 达 15 位。
/// 按 12 位截断会让这些码本的尾部码字永远解不出（05 T61）。
pub const SPECTRAL_MAX_CODE_LEN: usize = 16;

/// 解一个频谱符号（码本 1–11），结果写入 `out`，返回该符号是否含 escape。
///
/// 码本 1–6 直接是带符号值；码本 7–11 存的是幅度，符号位在符号之后单独读，
/// 幅度达到 `LAV` 即该分量是 escape（如何展开 escape 由调用方按 05 T40 处理）。
pub fn decode_spectral(
    br: &mut BitReader<'_>,
    book: u8,
    out: &mut [i16; 4],
) -> Result<bool, DecodeError> {
    let index = usize::from(book)
        .checked_sub(1)
        .filter(|&i| i < super::hufftab_spec::BOOKS)
        .ok_or(DecodeError::InvalidArg)?;
    let keys = *super::hufftab_spec::BOOK_KEYS
        .get(index)
        .ok_or(DecodeError::InvalidArg)?;
    let vals = *super::hufftab_spec::BOOK_VALS
        .get(index)
        .ok_or(DecodeError::InvalidArg)?;
    let dim = usize::from(
        *super::hufftab_spec::DIM
            .get(index)
            .ok_or(DecodeError::InvalidArg)?,
    );
    let lav = *super::hufftab_spec::LAV
        .get(index)
        .ok_or(DecodeError::InvalidArg)?;
    let mut code = 0u32;
    for len in 1..=SPECTRAL_MAX_CODE_LEN {
        code = (code << 1) | br.read(1)?;
        let key = ((len as u32) << 16) | code;
        if let Ok(pos) = keys.binary_search(&key) {
            let start = pos * dim;
            let mut escape = false;
            for (i, slot) in out.iter_mut().enumerate().take(dim) {
                let value = *vals.get(start + i).ok_or(DecodeError::InvalidData)?;
                escape |= lav != 0 && i16::from(value) == lav;
                *slot = i16::from(value);
            }
            return Ok(escape);
        }
    }
    Err(DecodeError::InvalidData)
}
