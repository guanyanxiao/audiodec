//! L4 适配层：把 ADTS 切帧 + LC 整帧解码包装成 [`Decoder`]（00 第五编 M3.5）。
//!
//! 内存口径按 03 第二/三编：常驻只有一个 128KB 预读缓冲加一帧 PCM 暂存，
//! `read_*` 不分配；`open()` 用 `AdtsFrames` 走一次 64KiB 前导扫描（09 C-30 第 10 项），
//! 之后逐帧自同步（缓冲内找下一个合法头，最多 `MAX_RESYNC` 字节）。
//!
//! 已知边界（不在本层偷偷兜底）：
//! - 只解 LC；`raw_blocks != 0`（一帧多块）与 3 声道及以上一律 `Unsupported`；
//! - ADTS 无索引，`get_total_frames()` 返回 `None`（与 MP3 无 Xing 时同口径）；
//! - 尾部不足一整帧按流结束处理，不补静音、不报错（截断录音可播）；
//! - 非可 seek 的源只能前向 seek，回退返回 `Unsupported`；
//! - `seek` 落点前会先解掉前置帧补 IMDCT 重叠，故落点帧与顺序解码逐位相同；
//!   唯一例外是带 PNS 噪声带的帧——噪声种子起点不同，残差在 09 PCM 判据（1e-5）内。

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use crate::convert::{CastFrom, PcmF32};
use crate::decoders::aac::adts::{parse_header, AdtsFrames, AdtsHeader, HEADER_LEN, LEAD_IN_SCAN};
use crate::decoders::aac::frame::{FrameDecoder, FRAME_SAMPLES};
use crate::decoders::Decoder;
use crate::error::DecodeError;
use crate::format::{DecoderState, PcmFormat, SampleFormat};
use crate::source::{AudioSource, SeekFrom};

/// 预读缓冲容量（03 3.2：硬上限 128KB）。
const BUF_CAP: usize = 128 * 1024;

/// ADTS + LC 解码器。
pub struct AacDecoder {
    state: DecoderState,
    src: Option<Box<dyn AudioSource + Send>>,
    /// 预读缓冲；`buf[..filled]` 有效，头部始终对齐到一帧起点。
    buf: Vec<u8>,
    filled: usize,
    eof: bool,
    fmt: PcmFormat,
    dec: Option<FrameDecoder>,
    /// 当前帧 PCM（交错 f32），容量 `channels × 1024`。
    pcm: Vec<f32>,
    /// 当前帧首采样帧号。
    frame_start: u64,
    /// 当前帧采样帧数（0 表示没有已解帧）。
    frame_frames: usize,
    /// 当前帧已交付/已定位的采样帧数。
    cursor: usize,
    /// 已交付到的采样帧号（= `frame_start + cursor`）。
    pos: u64,
}

impl Default for AacDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl AacDecoder {
    /// 建空解码器（未打开）。
    pub fn new() -> Self {
        Self {
            state: DecoderState::Closed,
            src: None,
            buf: vec![0u8; BUF_CAP],
            filled: 0,
            eof: false,
            fmt: PcmFormat::EMPTY,
            dec: None,
            pcm: vec![0.0f32; 2 * FRAME_SAMPLES],
            frame_start: 0,
            frame_frames: 0,
            cursor: 0,
            pos: 0,
        }
    }

    fn ensure_open(&self) -> Result<(), DecodeError> {
        match self.state {
            DecoderState::Opened => Ok(()),
            DecoderState::Poisoned => Err(DecodeError::Internal),
            DecoderState::Closed => Err(DecodeError::NotOpen),
        }
    }

    /// 尽可能把缓冲填到 `want` 字节（不超过容量）。
    fn pull(&mut self, want: usize) -> Result<(), DecodeError> {
        let want = want.min(self.buf.len());
        if self.filled >= want || self.eof {
            return Ok(());
        }
        let Some(src) = self.src.as_mut() else {
            return Err(DecodeError::NotOpen);
        };
        while self.filled < want {
            let dst = self
                .buf
                .get_mut(self.filled..want)
                .ok_or(DecodeError::Internal)?;
            let n = src.read(dst).map_err(DecodeError::from_source)?;
            if n == 0 {
                self.eof = true;
                break;
            }
            self.filled += n;
        }
        Ok(())
    }

    /// 丢弃缓冲头部 `n` 字节。
    fn consume(&mut self, n: usize) {
        let keep = self.filled.saturating_sub(n);
        self.buf.copy_within(n..self.filled, 0);
        self.filled = keep;
    }

    /// 缓冲头部不是合法头时，跳到下一个合法头（最多扫满整个缓冲）。
    ///
    /// 找不到且已到流尾则清空；未到流尾则只保留末尾 6 字节，继续读。
    fn scan_past_garbage(&mut self) -> Result<(), DecodeError> {
        self.pull(self.buf.len())?;
        let filled = self.filled;
        let mut found = None;
        for at in 1..filled {
            let Some(b0) = self.buf.get(at).copied() else {
                break;
            };
            let Some(b1) = self.buf.get(at + 1).copied() else {
                break;
            };
            if b0 == 0xFF && b1 & 0xF6 == 0xF0 {
                if let Some(rest) = self.buf.get(at..filled) {
                    if parse_header(rest).is_ok() {
                        found = Some(at);
                        break;
                    }
                }
            }
        }
        match found {
            Some(at) => {
                self.consume(at);
                Ok(())
            }
            None if self.eof => {
                self.consume(filled);
                Ok(())
            }
            None => {
                // 半截头可能被切断：留末尾 6 字节再读。
                let keep = 6.min(filled);
                self.consume(filled - keep);
                Ok(())
            }
        }
    }

    /// 保证缓冲头部是一整帧；返回到它的头（不消费）。
    fn peek_frame(&mut self) -> Result<Option<AdtsHeader>, DecodeError> {
        loop {
            if self.filled < HEADER_LEN {
                self.pull(HEADER_LEN)?;
                if self.filled < HEADER_LEN {
                    return Ok(None);
                }
            }
            let hdr = match self.buf.get(..self.filled).map(parse_header) {
                Some(Ok(hdr)) => hdr,
                _ => {
                    self.scan_past_garbage()?;
                    continue;
                }
            };
            // 一帧多块（raw_blocks != 0）本层不解：明确拒绝，不做"只解第一块"。
            if hdr.raw_blocks != 0 {
                return Err(DecodeError::Unsupported);
            }
            if self.filled < hdr.frame_len {
                self.pull(hdr.frame_len)?;
                if self.filled < hdr.frame_len {
                    // 尾部不足一整帧：当流结束（截断录音可播）。
                    return Ok(None);
                }
            }
            return Ok(Some(hdr));
        }
    }

    /// 解缓冲头部的这一帧并消费它；`frame_start` 落在当前 `pos`。
    fn decode_current(&mut self, hdr: AdtsHeader) -> Result<(), DecodeError> {
        let channels = usize::from(self.fmt.channels);
        if channels == 0 {
            return Err(DecodeError::Internal);
        }
        let start = hdr.header_len();
        let end = hdr.frame_len;
        let payload = self.buf.get(start..end).ok_or(DecodeError::Internal)?;
        let pcm = self
            .pcm
            .get_mut(..channels * FRAME_SAMPLES)
            .ok_or(DecodeError::Internal)?;
        let dec = self.dec.as_mut().ok_or(DecodeError::Internal)?;
        let info = dec.decode_block(payload, pcm)?;
        if info.channels != channels {
            return Err(DecodeError::InvalidData);
        }
        self.consume(end);
        self.frame_start = self.pos;
        self.frame_frames = info.samples;
        self.cursor = 0;
        Ok(())
    }

    /// 解出下一帧可交付的数据（纯填充帧自动跳过）。
    fn next_decoded(&mut self) -> Result<bool, DecodeError> {
        loop {
            let Some(hdr) = self.peek_frame()? else {
                return Ok(false);
            };
            self.decode_current(hdr)?;
            if self.frame_frames > 0 {
                return Ok(true);
            }
        }
    }

    /// 三路共用的读取循环。
    fn fill<T>(&mut self, out: &mut [T]) -> Result<usize, DecodeError>
    where
        T: CastFrom<PcmF32> + Copy,
    {
        let channels = usize::from(self.fmt.channels);
        if channels == 0 {
            return Err(DecodeError::Internal);
        }
        let cap_frames = out.len() / channels;
        if cap_frames == 0 {
            return Err(DecodeError::InvalidArg);
        }
        let mut done = 0usize;
        while done < cap_frames {
            if self.cursor >= self.frame_frames {
                self.frame_frames = 0;
                self.cursor = 0;
                if !self.next_decoded()? {
                    break;
                }
            }
            let avail = self.frame_frames - self.cursor;
            let want = core::cmp::min(avail, cap_frames - done);
            let from = self.cursor * channels;
            let to = from + want * channels;
            let src = self.pcm.get(from..to).ok_or(DecodeError::Internal)?;
            let dst = out
                .get_mut(done * channels..(done + want) * channels)
                .ok_or(DecodeError::Internal)?;
            for (cell, s) in dst.iter_mut().zip(src.iter()) {
                *cell = T::cast(PcmF32(*s));
            }
            self.cursor += want;
            done += want;
            self.pos += want as u64;
        }
        Ok(done * channels)
    }

    /// 解析起点：64KiB 内跳前导垃圾（09 C-30 第 10 项），锁定格式与解码器。
    fn parse_open(&mut self) -> Result<(), DecodeError> {
        self.pull(LEAD_IN_SCAN)?;
        let filled = self.filled;
        let buf = self.buf.get(..filled).ok_or(DecodeError::Internal)?;
        let skip = AdtsFrames::new(buf)?.lead_in_skipped();
        self.consume(skip);
        let filled = self.filled;
        let buf = self.buf.get(..filled).ok_or(DecodeError::Internal)?;
        let hdr = parse_header(buf)?;
        if hdr.object_type != 2 {
            // 07 第五编：只做 LC；Main/SSR/LTP 一律拒绝。
            return Err(DecodeError::Unsupported);
        }
        if hdr.raw_blocks != 0 {
            return Err(DecodeError::Unsupported);
        }
        let channels = match hdr.channel_config {
            1 => 1u8,
            2 => 2u8,
            _ => return Err(DecodeError::Unsupported),
        };
        self.fmt = PcmFormat {
            sample_rate: hdr.sample_rate,
            channels,
            bits_per_sample: 32,
            valid_bits: 32,
            sample_format: SampleFormat::Float,
            channel_mask: None,
        };
        self.dec = Some(FrameDecoder::new(hdr.sampling_index));
        self.frame_start = 0;
        self.frame_frames = 0;
        self.cursor = 0;
        self.pos = 0;
        Ok(())
    }

    /// 回到流起点重新解析（seek 回退用；要求源可 seek）。
    fn restart(&mut self) -> Result<(), DecodeError> {
        self.src
            .as_mut()
            .ok_or(DecodeError::NotOpen)?
            .seek(SeekFrom::Start(0))
            .map_err(DecodeError::from_source)?;
        self.filled = 0;
        self.eof = false;
        self.dec = None;
        self.parse_open()
    }

    /// 释放缓冲与源（出错与 close 共用）。
    fn reset_all(&mut self) {
        self.state = DecoderState::Closed;
        self.src = None;
        self.filled = 0;
        self.eof = false;
        self.fmt = PcmFormat::EMPTY;
        self.dec = None;
        self.frame_start = 0;
        self.frame_frames = 0;
        self.cursor = 0;
        self.pos = 0;
    }
}

impl Decoder for AacDecoder {
    fn open(&mut self, source: Box<dyn AudioSource + Send>) -> Result<(), DecodeError> {
        match self.state {
            DecoderState::Opened => return Err(DecodeError::InvalidArg),
            DecoderState::Poisoned => return Err(DecodeError::Internal),
            DecoderState::Closed => {}
        }
        self.src = Some(source);
        match self.parse_open() {
            Ok(()) => {
                self.state = DecoderState::Opened;
                Ok(())
            }
            Err(err) => {
                self.reset_all();
                Err(err)
            }
        }
    }

    fn read_i16(&mut self, buffer: &mut [i16]) -> Result<usize, DecodeError> {
        self.ensure_open()?;
        self.fill(buffer)
    }

    fn read_i32(&mut self, buffer: &mut [i32]) -> Result<usize, DecodeError> {
        self.ensure_open()?;
        self.fill(buffer)
    }

    fn read_f32(&mut self, buffer: &mut [f32]) -> Result<usize, DecodeError> {
        self.ensure_open()?;
        self.fill(buffer)
    }

    fn seek(&mut self, frame: u64) -> Result<u64, DecodeError> {
        self.ensure_open()?;
        // 落在当前帧内（含已交付部分）：直接移动游标，不重新解码。
        if self.frame_frames > 0
            && frame >= self.frame_start
            && frame <= self.frame_start + self.frame_frames as u64
        {
            self.cursor =
                usize::try_from(frame - self.frame_start).map_err(|_| DecodeError::Internal)?;
            self.pos = frame;
            return Ok(frame);
        }
        if frame < self.frame_start {
            let seekable = self.src.as_ref().ok_or(DecodeError::NotOpen)?.is_seekable();
            if !seekable {
                return Err(DecodeError::Unsupported);
            }
            self.restart()?;
        } else {
            // 前向：把当前帧剩余部分记为已交付。
            self.pos = self.frame_start + self.frame_frames as u64;
            self.frame_frames = 0;
            self.cursor = 0;
        }
        loop {
            if self.pos == frame {
                return Ok(self.pos);
            }
            let Some(hdr) = self.peek_frame()? else {
                return Ok(self.pos);
            };
            let n = u64::from(hdr.samples());
            // 当前帧与下一帧都整帧落在目标之前：只消费字节，不解码。
            // LC 每帧采样数固定（`samples()` 恒 1024），所以留两帧就够补重叠。
            if self.pos + n + n <= frame {
                self.consume(hdr.frame_len);
                self.pos += n;
                continue;
            }
            // 剩下至多两帧：老实解出来。第一帧的输出丢弃，只为了把 IMDCT 重叠
            // 状态补齐——否则落点帧的整帧都少掉前置重叠（07 第五编 ≤1 帧误差的来源）。
            self.decode_current(hdr)?;
            if self.pos + n > frame {
                let off = usize::try_from(frame - self.pos).map_err(|_| DecodeError::Internal)?;
                if off > self.frame_frames {
                    return Err(DecodeError::Internal);
                }
                self.cursor = off;
                self.pos = frame;
                return Ok(frame);
            }
            self.frame_frames = 0;
            self.cursor = 0;
            self.pos += n;
        }
    }

    fn get_position(&self) -> u64 {
        self.pos
    }

    fn get_total_frames(&self) -> Option<u64> {
        // ADTS 无索引（00 第五编：流式或未知时为 None）。
        None
    }

    fn get_pcm_format(&self) -> PcmFormat {
        self.fmt
    }

    fn get_state(&self) -> DecoderState {
        self.state
    }

    fn close(&mut self) -> Result<(), DecodeError> {
        self.reset_all();
        // 真归还：close 后不保留大缓冲。
        self.buf = Vec::new();
        self.pcm = Vec::new();
        Ok(())
    }
}
