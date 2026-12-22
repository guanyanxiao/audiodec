//! MP4 盒层（09 C-50 第 2 项）：顺序走盒，只读盒头与需要的小体积叶子盒。
//!
//! 约束：
//! - **不读 `mdat` 内容**：可 seek 的源用 `skip` 跳过，不可 seek 的源在 `mdat` 出现时由上层拒绝；
//! - 每个叶子盒整段读入前先查上限（`MAX_LEAF`），超限 `LimitExceeded`，不按声明长度无界分配；
//! - 结构性错误（长度自相矛盾、盒体越界）一律 `InvalidData`——容器层的"文件坏了"不得借 `Io`（02 3.2b）。

use alloc::vec;
use alloc::vec::Vec;

use crate::decoders::{read_exact, skip};
use crate::error::DecodeError;
use crate::source::AudioSource;

/// 盒头最短长度（32 位 `size` + `type`）。
const MIN_HEADER: u64 = 8;
/// `size == 1` 时的扩展头长度（`largesize`）。
const LARGE_HEADER: u64 = 16;
/// 单个叶子盒整段读入的上限。
pub(crate) const MAX_LEAF: u64 = 256 * 1024;

/// 盒类型（4 字节 ASCII）。
pub(crate) type FourCC = [u8; 4];

/// 盒头：类型 + 盒体在文件里的绝对区间。
#[derive(Debug, Clone, Copy)]
pub(crate) struct BoxHead {
    /// 盒类型。
    pub(crate) typ: FourCC,
    /// 盒起点（含盒头）。
    pub(crate) start: u64,
    /// 盒体起点（盒头之后）。
    pub(crate) body_start: u64,
    /// 盒体长度（不含盒头）。
    pub(crate) body_len: u64,
}

impl BoxHead {
    /// 盒体终点（盒的整体终点）。
    pub(crate) fn end(&self) -> u64 {
        self.body_start.saturating_add(self.body_len)
    }
}

/// 顺序盒游标：`pos` 单调前进，绝不回退。
pub(crate) struct Cursor<'a> {
    src: &'a mut dyn AudioSource,
    pos: u64,
    /// 游标可用区域终点（文件长度或上层给的边界）。
    end: u64,
}

impl<'a> Cursor<'a> {
    /// 从 `start` 起读，最远到 `end`（不含）。调用方负责把源定位到 `start`。
    pub(crate) fn new(src: &'a mut dyn AudioSource, start: u64, end: u64) -> Self {
        Self {
            src,
            pos: start,
            end,
        }
    }

    /// 读满 `n` 字节到 `buf`；不足即截断（`InvalidData`）。
    fn read_array(&mut self, buf: &mut [u8]) -> Result<(), DecodeError> {
        let n = u64::try_from(buf.len()).map_err(|_| DecodeError::LimitExceeded)?;
        let next = self.pos.checked_add(n).ok_or(DecodeError::LimitExceeded)?;
        if next > self.end {
            return Err(DecodeError::InvalidData);
        }
        read_exact(self.src, buf)?;
        self.pos = next;
        Ok(())
    }

    /// 读下一个盒头，且要求整盒落在 `limit` 内；区域走完返回 `None`。
    pub(crate) fn next_box(&mut self, limit: u64) -> Result<Option<BoxHead>, DecodeError> {
        let limit = limit.min(self.end);
        if self.pos >= limit {
            return Ok(None);
        }
        if limit - self.pos < MIN_HEADER {
            // 不足一个盒头的尾巴：结构不自洽。
            return Err(DecodeError::InvalidData);
        }
        let box_start = self.pos;
        let mut head = [0u8; 8];
        self.read_array(&mut head)?;
        let [a, b, c, d, e, f, g, h] = head;
        let size32 = u32::from_be_bytes([a, b, c, d]);
        let typ = [e, f, g, h];
        let (size, header) = match size32 {
            // size == 0：延伸到区域终点。区域终点未知（流）时无法界定，直接拒绝。
            0 => {
                if limit == u64::MAX {
                    return Err(DecodeError::InvalidData);
                }
                (limit - self.pos + MIN_HEADER, MIN_HEADER)
            }
            1 => {
                let mut large = [0u8; 8];
                self.read_array(&mut large)?;
                let [a, b, c, d, e, f, g, h] = large;
                (u64::from_be_bytes([a, b, c, d, e, f, g, h]), LARGE_HEADER)
            }
            n => (u64::from(n), MIN_HEADER),
        };
        if size < header {
            return Err(DecodeError::InvalidData);
        }
        let body_len = size - header;
        let body_start = self.pos;
        let end = body_start
            .checked_add(body_len)
            .ok_or(DecodeError::LimitExceeded)?;
        if end > limit {
            return Err(DecodeError::InvalidData);
        }
        Ok(Some(BoxHead {
            typ,
            start: box_start,
            body_start,
            body_len,
        }))
    }

    /// 顺序读入固定长度字节（供流式解析大叶子盒，不整段分配）。
    pub(crate) fn read_bytes(&mut self, buf: &mut [u8]) -> Result<(), DecodeError> {
        self.read_array(buf)
    }

    /// 整段读入盒体（含上限检查）。
    pub(crate) fn read_body(&mut self, head: &BoxHead, cap: u64) -> Result<Vec<u8>, DecodeError> {
        if head.body_len > cap {
            return Err(DecodeError::LimitExceeded);
        }
        let len = usize::try_from(head.body_len).map_err(|_| DecodeError::LimitExceeded)?;
        let mut out = vec![0u8; len];
        self.read_array(&mut out)?;
        Ok(out)
    }

    /// 跳过盒体（可 seek 的源直接定位，否则读丢弃）。
    pub(crate) fn skip_body(&mut self, head: &BoxHead) -> Result<(), DecodeError> {
        let target = head.end();
        if target < self.pos {
            return Err(DecodeError::InvalidData);
        }
        let delta = target - self.pos;
        if delta > 0 {
            skip(self.src, delta)?;
            self.pos = target;
        }
        Ok(())
    }

    /// 跳到区域末（盒体内允许有对齐填充）。
    pub(crate) fn skip_to(&mut self, target: u64) -> Result<(), DecodeError> {
        if target < self.pos {
            return Err(DecodeError::InvalidData);
        }
        let delta = target - self.pos;
        if delta > 0 {
            skip(self.src, delta)?;
            self.pos = target;
        }
        Ok(())
    }
}

/// 无符号大端解码：`buf[at..]` 起 `N` 字节。越界即 `InvalidData`。
pub(crate) fn be_u16(buf: &[u8], at: usize) -> Result<u16, DecodeError> {
    let rest = buf.get(at..).ok_or(DecodeError::InvalidData)?;
    let [a, b, ..] = <[u8; 2]>::try_from(rest.get(..2).ok_or(DecodeError::InvalidData)?)
        .map_err(|_| DecodeError::InvalidData)?;
    Ok(u16::from_be_bytes([a, b]))
}

/// 无符号大端解码：4 字节。
pub(crate) fn be_u32(buf: &[u8], at: usize) -> Result<u32, DecodeError> {
    let rest = buf.get(at..).ok_or(DecodeError::InvalidData)?;
    let [a, b, c, d] = <[u8; 4]>::try_from(rest.get(..4).ok_or(DecodeError::InvalidData)?)
        .map_err(|_| DecodeError::InvalidData)?;
    Ok(u32::from_be_bytes([a, b, c, d]))
}

/// 无符号大端解码：8 字节。
pub(crate) fn be_u64(buf: &[u8], at: usize) -> Result<u64, DecodeError> {
    let rest = buf.get(at..).ok_or(DecodeError::InvalidData)?;
    let [a, b, c, d, e, f, g, h] =
        <[u8; 8]>::try_from(rest.get(..8).ok_or(DecodeError::InvalidData)?)
            .map_err(|_| DecodeError::InvalidData)?;
    Ok(u64::from_be_bytes([a, b, c, d, e, f, g, h]))
}

/// 有符号大端解码：4 字节。
pub(crate) fn be_i32(buf: &[u8], at: usize) -> Result<i32, DecodeError> {
    be_u32(buf, at).map(|v| v as i32)
}

/// 在 `parent` 盒体里顺序走子盒，回调拿到 `(游标, 子盒头)`。
///
/// 回调不必消费盒体：返回后游标会被推进到该子盒终点（已消费到底时为无操作）。
/// 子盒之间的游标状态是同一个，嵌套调用不会错位。
pub(crate) fn for_each_child<F>(
    cur: &mut Cursor<'_>,
    parent: &BoxHead,
    mut f: F,
) -> Result<(), DecodeError>
where
    F: FnMut(&mut Cursor<'_>, BoxHead) -> Result<(), DecodeError>,
{
    while let Some(head) = cur.next_box(parent.end())? {
        f(cur, head)?;
        cur.skip_to(head.end())?;
    }
    cur.skip_to(parent.end())?;
    Ok(())
}
