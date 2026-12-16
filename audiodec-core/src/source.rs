//! L1 数据源层（02 第三编，裁定 C-03）。
//!
//! 三种实现的能力差异是**契约的一部分**：内存源与文件源可 seek，流源不可。
//! `peek` 是探测层唯一允许的读取方式，且不得推进 `position()`。

use alloc::boxed::Box;
use alloc::sync::Arc;

use crate::error::SourceError;

/// 定位基准。`core` 无 `std::io::SeekFrom`，故自带一份等价定义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekFrom {
    /// 从流起点偏移。
    Start(u64),
    /// 从当前位置偏移，允许负值。
    Current(i64),
    /// 从流末尾偏移，允许负值。
    End(i64),
}

/// 字节来源。实现必须满足：`read` 返回 0 当且仅当 EOF；`position` 单调。
pub trait AudioSource {
    /// 读取至多 `buf.len()` 字节，返回实际读取数；`0` 表示 EOF。
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SourceError>;
    /// 绝对定位；不可 seek 的源必须返回 [`SourceError::Unsupported`]。
    fn seek(&mut self, pos: SeekFrom) -> Result<u64, SourceError>;
    /// 当前绝对偏移。
    fn position(&self) -> u64;
    /// 总长度（已知时）。用于 size 字段上界校验（T11/T17）。
    fn len_hint(&self) -> Option<u64>;
    /// 是否支持随机访问。
    fn is_seekable(&self) -> bool;
    /// 不推进游标的前瞻读取（探测层唯一允许的读取方式）。
    fn peek(&mut self, buf: &mut [u8]) -> Result<usize, SourceError>;
}

/// 内存源：`Arc<[u8]>` 共享、零拷贝（C-04）。
///
/// 不借用外部 `&[u8]`——`Box<dyn AudioSource + Send>` 要求 `'static`，
/// 调用方若只有切片，需自行 `Arc::from(slice)` 复制一次。
pub struct BytesSource {
    data: Arc<[u8]>,
    pos: u64,
}

impl BytesSource {
    /// 用一段共享内存构造，初始游标在 0。
    pub fn new(data: Arc<[u8]>) -> Self {
        Self { data, pos: 0 }
    }

    fn len_u64(&self) -> u64 {
        self.data.len() as u64
    }

    /// 目标偏移越界检查：允许等于长度（EOF 位置）。
    fn clamp_pos(&self, target: u64) -> Result<u64, SourceError> {
        if target > self.len_u64() {
            return Err(SourceError::InvalidPos);
        }
        Ok(target)
    }

    fn resolve(&self, from: SeekFrom) -> Result<u64, SourceError> {
        let base: i128 = match from {
            SeekFrom::Start(p) => return self.clamp_pos(p),
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
            SeekFrom::End(d) => self.len_u64() as i128 + d as i128,
        };
        if base < 0 {
            return Err(SourceError::InvalidPos);
        }
        let target = u64::try_from(base).map_err(|_| SourceError::InvalidPos)?;
        self.clamp_pos(target)
    }

    fn slice_from_pos(&self, max: usize) -> Option<&[u8]> {
        let start = usize::try_from(self.pos).ok()?;
        let rest = self.data.get(start..)?;
        // 末尾不足 `max` 时只返回剩余部分，不得返回空（否则会被当成 EOF）。
        let n = rest.len().min(max);
        rest.get(..n)
    }
}

impl AudioSource for BytesSource {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        let want = buf.len();
        let src = self.slice_from_pos(want).unwrap_or(&[]);
        let n = src.len();
        if let Some(dst) = buf.get_mut(..n) {
            dst.copy_from_slice(src);
        }
        self.pos = self.pos.saturating_add(n as u64);
        Ok(n)
    }

    fn seek(&mut self, pos: SeekFrom) -> Result<u64, SourceError> {
        let target = self.resolve(pos)?;
        self.pos = target;
        Ok(target)
    }

    fn position(&self) -> u64 {
        self.pos
    }

    fn len_hint(&self) -> Option<u64> {
        Some(self.len_u64())
    }

    fn is_seekable(&self) -> bool {
        true
    }

    fn peek(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        let want = buf.len();
        let src = self.slice_from_pos(want).unwrap_or(&[]);
        let n = src.len();
        if let Some(dst) = buf.get_mut(..n) {
            dst.copy_from_slice(src);
        }
        Ok(n)
    }
}

/// 只前进的拉取函数：返回实际读取字节数，`0` 表示 EOF。
pub type PullFn = Box<dyn FnMut(&mut [u8]) -> Result<usize, SourceError> + Send>;

/// 流源：不可 seek、无长度（管道/网络）。
///
/// `seek` 一律 [`SourceError::Unsupported`]，`len_hint` 一律 `None`；
/// 顺序解码必须完整可用（02 3.3）。`peek` 靠内部前瞻缓冲实现，
/// 前瞻过的字节不会丢失，也不会推进 `position()`。
pub struct StreamSource {
    pull: PullFn,
    pos: u64,
    look: alloc::vec::Vec<u8>,
}

impl StreamSource {
    /// 用拉取函数构造。
    pub fn new(pull: PullFn) -> Self {
        Self {
            pull,
            pos: 0,
            look: alloc::vec::Vec::new(),
        }
    }
}

impl AudioSource for StreamSource {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        let mut written = 0usize;
        if !self.look.is_empty() {
            let n = self.look.len().min(buf.len());
            let src = self.look.get(..n).ok_or(SourceError::InvalidPos)?;
            let dst = buf.get_mut(..n).ok_or(SourceError::InvalidPos)?;
            dst.copy_from_slice(src);
            self.look.drain(..n);
            written = n;
            self.pos = self.pos.saturating_add(n as u64);
            if written == buf.len() {
                return Ok(written);
            }
        }
        let dst = buf.get_mut(written..).ok_or(SourceError::InvalidPos)?;
        let n = (self.pull)(dst)?;
        if n > dst.len() {
            // 拉取函数违约，按内部错误处理；不得相信返回值。
            return Err(SourceError::Io);
        }
        self.pos = self.pos.saturating_add(n as u64);
        Ok(written + n)
    }

    fn seek(&mut self, _pos: SeekFrom) -> Result<u64, SourceError> {
        Err(SourceError::Unsupported)
    }

    fn position(&self) -> u64 {
        self.pos
    }

    fn len_hint(&self) -> Option<u64> {
        None
    }

    fn is_seekable(&self) -> bool {
        false
    }

    fn peek(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        let need = buf.len();
        while self.look.len() < need {
            let chunk = 4096usize.max(need.saturating_sub(self.look.len()));
            self.look
                .try_reserve(chunk)
                .map_err(|_| SourceError::OutOfMemory)?;
            let start = self.look.len();
            self.look.resize(start.saturating_add(chunk), 0);
            let dst = self.look.get_mut(start..).ok_or(SourceError::InvalidPos)?;
            let n = match (self.pull)(dst) {
                Ok(n) => n,
                Err(err) => {
                    self.look.truncate(start);
                    return Err(err);
                }
            };
            if n > chunk {
                self.look.truncate(start);
                return Err(SourceError::Io);
            }
            self.look.truncate(start.saturating_add(n));
            if n == 0 {
                break;
            }
        }
        let n = self.look.len().min(need);
        let src = self.look.get(..n).ok_or(SourceError::InvalidPos)?;
        let dst = buf.get_mut(..n).ok_or(SourceError::InvalidPos)?;
        dst.copy_from_slice(src);
        Ok(n)
    }
}
