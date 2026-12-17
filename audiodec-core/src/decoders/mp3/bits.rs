//! MP3 Layer III 位读取器（MSB 优先，越界按 0 补齐）。
//!
//! 只服务于 `granule` 的霍夫曼/比例因子解码：需要"前瞻 n bit + 跳过 n bit"，
//! 越界不报错而是补 0，与 07 第四编"码流截断按零填充读到 part2_3_length"一致。

/// 位游标；`limit` 之后读出的都是 0（不在 `pos` 处报错）。
pub(crate) struct BitReader<'a> {
    buf: &'a [u8],
    pos: usize,
    limit: usize,
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            limit: buf.len().saturating_mul(8),
        }
    }

    /// 当前位位置。
    pub(crate) fn pos(&self) -> usize {
        self.pos
    }

    /// 已被上层截断的位上限。
    pub(crate) fn limit(&self) -> usize {
        self.limit
    }

    /// 直接跳到 `pos`（用于"本 granule 读完，按 part2_3_length 对齐"）。
    pub(crate) fn seek(&mut self, pos: usize) {
        self.pos = pos.min(self.limit.max(self.pos));
    }

    /// 前瞻 `n` bit（`n <= 32`），越界补 0。
    pub(crate) fn peek(&self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        let mut v: u32 = 0;
        let mut i = 0;
        while i < n {
            let bit = self.pos.saturating_add(i as usize);
            let b = if bit < self.limit {
                let byte = self.buf.get(bit >> 3).copied().unwrap_or(0);
                (byte >> (7 - (bit & 7))) & 1
            } else {
                0
            };
            v = (v << 1) | u32::from(b);
            i += 1;
        }
        v
    }

    /// 跳过 `n` bit。
    pub(crate) fn skip(&mut self, n: u32) {
        self.pos = self.pos.saturating_add(n as usize);
    }
}

#[cfg(test)]
mod tests {
    use super::BitReader;

    #[test]
    fn peek_and_skip() {
        let data = [0b1011_0010u8, 0b0100_1111u8];
        let mut br = BitReader::new(&data);
        assert_eq!(br.peek(4), 0b1011);
        br.skip(4);
        assert_eq!(br.peek(4), 0b0010);
        br.skip(4);
        assert_eq!(br.peek(8), 0b0100_1111);
        // 越界补 0
        br.skip(8);
        assert_eq!(br.peek(8), 0);
    }

    #[test]
    fn limit_zero_pads() {
        let data = [0xFFu8];
        let mut br = BitReader::new(&data);
        br.limit = 3;
        assert_eq!(br.peek(5), (0b1110_0000 >> 3));
    }
}
