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
