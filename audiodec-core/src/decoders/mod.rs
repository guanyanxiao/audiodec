//! L4 解码适配层：`Decoder` trait（02 4.2）+ L3 各格式实现（彼此不可 import）。

pub mod wav;

use alloc::boxed::Box;

use crate::error::DecodeError;
use crate::format::{DecoderState, PcmFormat};
use crate::source::AudioSource;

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
    /// 当前状态。
    fn get_state(&self) -> DecoderState;
    /// 关闭并释放缓冲；幂等。
    fn close(&mut self) -> Result<(), DecodeError>;
}
