//! L2 块缓冲（02 第二编；读路径零堆分配，缓冲区在 open 时一次分配）。
//!
//! 只做"按块取字节"，不含任何格式知识；位级读放在各解码器内。

use alloc::vec::Vec;

use crate::error::SourceError;
use crate::source::AudioSource;

/// 固定容量的顺序块缓冲。
pub struct BlockBuffer {
    data: Vec<u8>,
    pos: usize,
    len: usize,
}

impl BlockBuffer {
    /// 以 `cap` 字节容量构造；分配失败返回 [`SourceError::OutOfMemory`]。
    pub fn new(cap: usize) -> Result<Self, SourceError> {
        if cap == 0 {
            return Err(SourceError::InvalidPos);
        }
        let mut data: Vec<u8> = Vec::new();
        data.try_reserve_exact(cap)
            .map_err(|_| SourceError::OutOfMemory)?;
        data.resize(cap, 0);
        Ok(Self {
            data,
            pos: 0,
            len: 0,
        })
    }

    /// 总容量（字节）。
    pub fn capacity(&self) -> usize {
        self.data.len()
    }

    /// 已缓冲但未消费的字节数。
    pub fn available(&self) -> usize {
        self.len.saturating_sub(self.pos)
    }

    /// 丢弃全部缓冲并复位游标（`seek` 后必须调用，T3）。
    pub fn reset(&mut self) {
        self.pos = 0;
        self.len = 0;
    }

    /// 保证至少 `need` 字节可用，必要时从 `src` 续读。
    ///
    /// 返回实际可用字节数：等于 `need` 表示足够，小于表示已到 EOF。
    /// 不再要求"必须读满"——EOF 是正常状态，不是错误。
    pub fn ensure(&mut self, src: &mut dyn AudioSource, need: usize) -> Result<usize, SourceError> {
        if need > self.capacity() {
            return Err(SourceError::LimitExceeded);
        }
        if self.available() >= need {
            return Ok(self.available());
        }
        self.compact();
        while self.available() < need {
            let room = self.capacity().saturating_sub(self.len);
            if room == 0 {
                break;
            }
            let dst = self
                .data
                .get_mut(self.len..)
                .ok_or(SourceError::InvalidPos)?;
            let n = src.read(dst)?;
            if n == 0 {
                break;
            }
            if n > room {
                return Err(SourceError::Io);
            }
            self.len = self.len.saturating_add(n);
        }
        Ok(self.available())
    }

    /// 取走接下来 `n` 字节；不足 `n` 返回 `None` 且不消费。
    pub fn take(&mut self, n: usize) -> Option<&[u8]> {
        if n > self.available() {
            return None;
        }
        let end = self.pos.checked_add(n)?;
        let slice = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    /// 把未消费部分搬到缓冲区头部，腾出尾部空间。
    fn compact(&mut self) {
        if self.pos == 0 {
            return;
        }
        let avail = self.available();
        if avail > 0 {
            self.data.copy_within(self.pos..self.len, 0);
        }
        self.pos = 0;
        self.len = avail;
    }
}
