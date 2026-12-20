//! L4 解码适配层：`Decoder` trait（02 4.2）+ L3 各格式实现（彼此不可 import）。

pub mod aac;
pub mod alac;
pub mod flac;
pub mod mp3;
pub mod mp4;
pub mod wav;

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::error::DecodeError;
use crate::format::{DecoderState, PcmFormat};
use crate::source::{AudioSource, SeekFrom};

/// 格式无关的解码器契约。
///
/// 实现必须在 `open` 成功后锁定 `PcmFormat`（T13），并保证位置只按已交付帧递增（T1/T2）。
pub trait Decoder {
    /// 打开数据源并解析头；失败后实例必须回到 `Closed` 且内存已释放。
    fn open(&mut self, source: Box<dyn AudioSource + Send>) -> Result<(), DecodeError>;
    /// 读交织 `i16`；返回**交织元素数**（`channels` 整数倍），`0` 表示 EOF。
    fn read_i16(&mut self, buffer: &mut [i16]) -> Result<usize, DecodeError>;
    /// 读交织 `i32`；单位同 [`Decoder::read_i16`]。
    fn read_i32(&mut self, buffer: &mut [i32]) -> Result<usize, DecodeError>;
    /// 读交织 `f32`；单位同 [`Decoder::read_i16`]。
    fn read_f32(&mut self, buffer: &mut [f32]) -> Result<usize, DecodeError>;
    /// 定位到 `frame`（采样帧）；返回实际落点帧，`≤ frame`。
    fn seek(&mut self, frame: u64) -> Result<u64, DecodeError>;
    /// 已交付帧数。
    fn get_position(&self) -> u64;
    /// 总帧数；流式或未知时 `None`。
    fn get_total_frames(&self) -> Option<u64>;
    /// 源原生格式；未打开时为 [`PcmFormat::EMPTY`]。
    fn get_pcm_format(&self) -> PcmFormat;
    /// 顺序走一遍码流，产出 `(采样号, 相对首帧的字节偏移)` 索引点，供没有内建索引的
    /// 文件（无 SEEKTABLE 的 FLAC）加速 `seek`。默认不支持，返回 `Unsupported`。
    ///
    /// 调用方**必须用独立实例**执行：本方法会把该实例跑到 EOF。
    fn build_seek_index(&mut self) -> Result<Vec<(u64, u64)>, DecodeError> {
        Err(DecodeError::Unsupported)
    }
    /// 注入外部索引点；默认忽略。实现须保证 `seek` 优先使用它们。
    fn set_seek_index(&mut self, points: &[(u64, u64)]) {
        let _ = points;
    }
    /// 文件是否已自带索引（FLAC 的 SEEKTABLE 等）。`true` 时调用方不必再扫一遍。
    fn has_seek_index(&self) -> bool {
        false
    }
    /// 当前状态。
    fn get_state(&self) -> DecoderState;
    /// 关闭并释放缓冲；幂等。
    fn close(&mut self) -> Result<(), DecodeError>;
}

/// 读满 `buf`；不足即视为码流截断（07 U8）。
pub(crate) fn read_exact(src: &mut dyn AudioSource, buf: &mut [u8]) -> Result<(), DecodeError> {
    let mut filled = 0usize;
    while filled < buf.len() {
        let dst = buf.get_mut(filled..).ok_or(DecodeError::Internal)?;
        let n = src.read(dst).map_err(DecodeError::from_source)?;
        if n == 0 {
            return Err(DecodeError::InvalidData);
        }
        filled += n;
    }
    Ok(())
}

/// 跳过 `n` 字节：可 seek 用定位，否则读丢弃（有块上限，T10）。
pub(crate) fn skip(src: &mut dyn AudioSource, n: u64) -> Result<(), DecodeError> {
    if n == 0 {
        return Ok(());
    }
    if src.is_seekable() {
        let target = src
            .position()
            .checked_add(n)
            .ok_or(DecodeError::LimitExceeded)?;
        src.seek(SeekFrom::Start(target))
            .map_err(DecodeError::from_source)?;
        return Ok(());
    }
    let mut left = n;
    let mut tmp = [0u8; 4096];
    while left > 0 {
        let want = usize::try_from(left.min(4096)).map_err(|_| DecodeError::Internal)?;
        let dst = tmp.get_mut(..want).ok_or(DecodeError::Internal)?;
        let got = src.read(dst).map_err(DecodeError::from_source)?;
        if got == 0 {
            return Err(DecodeError::InvalidData);
        }
        left -= got as u64;
    }
    Ok(())
}
