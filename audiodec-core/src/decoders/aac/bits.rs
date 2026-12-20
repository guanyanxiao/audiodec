//! 码流位读取（MSB 先出）。

use crate::error::DecodeError;

/// 位读取器：按 ISO/IEC 14496-3 的位顺序自左向右读取。
#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    buf: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    /// 从头开始读。
    pub const fn new(buf: &'a [u8]) -> Self {
        Self { buf, bit: 0 }
    }

    /// 从指定比特偏移开始读（调用方保证 `bit <= buf.len() * 8`）。
    pub const fn at(buf: &'a [u8], bit: usize) -> Self {
        Self { buf, bit }
    }

    /// 跳过 `n` 位；越过末尾即码流截断。
    pub fn skip(&mut self, n: usize) -> Result<(), DecodeError> {
        if self.bits_left() < n {
            return Err(DecodeError::InvalidData);
        }
        self.bit += n;
        Ok(())
    }

    /// 剩余位数。
    pub const fn bits_left(&self) -> usize {
        (self.buf.len() * 8).saturating_sub(self.bit)
    }

    /// 已消耗位数。
    pub const fn bits_read(&self) -> usize {
        self.bit
    }

    /// 读 `n` 位（`n <= 32`）；不足即码流截断。
    pub fn read(&mut self, n: u32) -> Result<u32, DecodeError> {
        if n > 32 {
            return Err(DecodeError::InvalidArg);
        }
        if self.bits_left() < n as usize {
            return Err(DecodeError::InvalidData);
        }
        let mut value = 0u32;
        let mut left = n;
        while left > 0 {
            let byte = self
                .buf
                .get(self.bit / 8)
                .copied()
                .ok_or(DecodeError::InvalidData)?;
            let offset = (self.bit % 8) as u32;
            let take = (8 - offset).min(left);
            let shift = 8 - offset - take;
            let mask = (1u32 << take) - 1;
            value = (value << take) | (u32::from(byte >> shift) & mask);
            self.bit += take as usize;
            left -= take;
        }
        Ok(value)
    }
}
