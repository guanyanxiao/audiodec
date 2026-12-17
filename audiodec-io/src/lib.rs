//! 文件数据源（02 3.2）。std 能力只出现在本 crate，`audiodec-core` 保持 `no_std`。

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::fs::File;
use std::io::{Read, Seek, SeekFrom as IoSeekFrom};
use std::path::Path;

use audiodec_core::{AudioSource, SeekFrom, SourceError};

/// 本地文件源：可 seek；长度取自元数据，取不到时按"长度未知"处理。
pub struct FileSource {
    file: File,
    pos: u64,
    len: Option<u64>,
}

impl FileSource {
    /// 只读打开；不创建、不截断、不加写权限。
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, SourceError> {
        let file = File::open(path).map_err(|_| SourceError::Io)?;
        Ok(Self::from_file(file))
    }

    /// 接管已打开的句柄。
    pub fn from_file(file: File) -> Self {
        let len = file.metadata().ok().map(|meta| meta.len());
        Self { file, pos: 0, len }
    }

    /// 解析目标偏移并做边界检查：允许等于长度（EOF 位置），越过即 `InvalidPos`。
    /// 未知长度时只接受 `Start`/`Current`（`End` 需要长度，返回 `Unsupported`）。
    fn resolve(&self, from: SeekFrom) -> Result<u64, SourceError> {
        let base: i128 = match from {
            SeekFrom::Start(p) => i128::from(p),
            SeekFrom::Current(d) => i128::from(self.pos) + i128::from(d),
            SeekFrom::End(d) => match self.len {
                Some(len) => i128::from(len) + i128::from(d),
                None => return Err(SourceError::Unsupported),
            },
        };
        if base < 0 {
            return Err(SourceError::InvalidPos);
        }
        let target = u64::try_from(base).map_err(|_| SourceError::InvalidPos)?;
        if let Some(len) = self.len {
            if target > len {
                return Err(SourceError::InvalidPos);
            }
        }
        Ok(target)
    }

    fn seek_io(&mut self, from: SeekFrom) -> Result<u64, SourceError> {
        let target = self.resolve(from)?;
        let pos = self
            .file
            .seek(IoSeekFrom::Start(target))
            .map_err(|_| SourceError::InvalidPos)?;
        self.pos = pos;
        Ok(pos)
    }
}

impl AudioSource for FileSource {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        let n = self.file.read(buf).map_err(|_| SourceError::Io)?;
        self.pos = self.pos.saturating_add(n as u64);
        Ok(n)
    }

    fn seek(&mut self, pos: SeekFrom) -> Result<u64, SourceError> {
        self.seek_io(pos)
    }

    fn position(&self) -> u64 {
        self.pos
    }

    fn len_hint(&self) -> Option<u64> {
        self.len
    }

    fn is_seekable(&self) -> bool {
        true
    }

    fn peek(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        // 先读后用同一偏移量回位；回位失败即视为不可用，不隐瞒。
        let n = self.read(buf)?;
        self.seek_io(SeekFrom::Start(self.pos.saturating_sub(n as u64)))?;
        Ok(n)
    }
}
