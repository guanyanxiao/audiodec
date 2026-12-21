//! L4 适配层：把 ADTS / LOAS 切帧 + LC 整帧解码包装成 [`Decoder`]（00 第五编 M3.5、09 C-48）。
//!
//! 内存口径按 03 第二/三编：常驻只有一个 128KB 预读缓冲加一帧 PCM 暂存，
//! `read_*` 不分配；`open()` 用 `AdtsFrames` 走一次 64KiB 前导扫描（09 C-30 第 10 项），
//! 之后逐帧自同步（缓冲内找下一个合法头，最多 `MAX_RESYNC` 字节）。
//!
//! 已知边界（不在本层偷偷兜底）：
//! - 只解 LC；`raw_blocks != 0`（一帧多块）与 3 声道及以上一律 `Unsupported`；
//! - 容器按起始字节自动判定：`0x56 0xE?` 走 LOAS/LATM，否则走 ADTS；两套容器共用
//!   `Frame` 抽象与后续全部逻辑；
//! - LATM 的 payload 不做字节对齐（`PayloadMux()` 是裸比特串），需按位重对齐到
//!   `shift` 中转缓冲再解析（05 T105）；`StreamMuxConfig` 可在流中重复出现，
//!   重复出现时必须与首帧一致，变了即 `Unsupported`；
//! - ADTS 无索引，`get_total_frames()` 返回 `None`（与 MP3 无 Xing 时同口径）；
//! - 尾部不足一整帧按流结束处理，不补静音、不报错（截断录音可播）；
//! - 非可 seek 的源只能前向 seek，回退返回 `Unsupported`；
//! - `seek` 落点前会先解掉前置帧补 IMDCT 重叠，故落点帧与顺序解码逐位相同；
//!   唯一例外是带 PNS 噪声带的帧——噪声种子起点不同，残差在 09 PCM 判据（1e-5）内。

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use crate::convert::{CastFrom, PcmF32};
use crate::decoders::aac::adts::{
    parse_header, AdtsFrames, HEADER_LEN, LEAD_IN_SCAN, SAMPLE_RATES,
};
use crate::decoders::aac::frame::{FrameDecoder, FRAME_SAMPLES, MAX_FRAME_SAMPLES};
use crate::decoders::aac::ics::ElementId;
use crate::decoders::aac::sbr::{SbrState, ELEM_CPE, ELEM_SCE, SBR_FRAME_SAMPLES};
use crate::decoders::aac::{ics, latm};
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
    /// 当前帧 PCM（交错 f32），容量 `channels × MAX_FRAME_SAMPLES`。
    pcm: Vec<f32>,
    /// 当前帧首采样帧号。
    frame_start: u64,
    /// 当前帧采样帧数（0 表示没有已解帧）。
    frame_frames: usize,
    /// 当前帧已交付/已定位的采样帧数。
    cursor: usize,
    /// 已交付到的采样帧号（= `frame_start + cursor`）。
    pos: u64,
    /// 容器类型（`open()` 按起始字节判定，之后整条流不变）。
    container: Container,
    /// 当前生效的 LATM 配置（`StreamMuxConfig`）；ADTS 流恒为 `None`。
    latm: Option<latm::MuxConfig>,
    /// LATM 位重对齐中转缓冲（容量按帧上限一次性预留）。
    shift: Vec<u8>,
    /// 标称每帧每声道样点数（1024，SBR 检出后 2048）。
    nominal_samples: usize,
    /// 是否已把 `fmt.sample_rate` 翻倍（SBR 仅翻一次）。
    sbr_rate_applied: bool,
}

/// 容器类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Container {
    /// ADTS（`0xFFF` 同步字 + 7/9 字节头）。
    Adts,
    /// LOAS/LATM（`0x2B7` 同步字 + `AudioMuxElement`）。
    Latm,
}

/// 一帧在预读缓冲里的位置（两种容器统一成同一形态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Frame {
    /// 整帧字节数（含头）。
    total_len: usize,
    /// payload 起点的**位**偏移（相对缓冲头部）。
    payload_bit: usize,
    /// payload 字节数。
    payload_len: usize,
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
            pcm: vec![0.0f32; 2 * MAX_FRAME_SAMPLES],
            frame_start: 0,
            frame_frames: 0,
            cursor: 0,
            pos: 0,
            container: Container::Adts,
            latm: None,
            shift: Vec::new(),
            nominal_samples: FRAME_SAMPLES,
            sbr_rate_applied: false,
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
            let Some(rest) = self.buf.get(at..filled) else {
                break;
            };
            let ok = match self.container {
                Container::Adts => {
                    matches!(rest.get(..2), Some([0xFF, b]) if b & 0xF6 == 0xF0)
                        && parse_header(rest).is_ok()
                }
                Container::Latm => latm::is_sync(rest, 0) && latm::parse_header(rest).is_ok(),
            };
            if ok {
                found = Some(at);
                break;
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

    /// 保证缓冲头部是一整帧；返回到它的位置描述（不消费）。
    fn peek_frame(&mut self) -> Result<Option<Frame>, DecodeError> {
        match self.container {
            Container::Adts => self.peek_adts(),
            Container::Latm => self.peek_latm(),
        }
    }

    /// ADTS：7/9 字节头 + payload；长度、块数全在头里。
    fn peek_adts(&mut self) -> Result<Option<Frame>, DecodeError> {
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
            return Ok(Some(Frame {
                total_len: hdr.frame_len,
                payload_bit: hdr.header_len() * 8,
                payload_len: hdr.payload_len(),
            }));
        }
    }

    /// LOAS：3 字节同步层 + `AudioMuxElement`；payload 起于非字节边界（09 C-48）。
    fn peek_latm(&mut self) -> Result<Option<Frame>, DecodeError> {
        loop {
            if self.filled < latm::HEADER_LEN {
                self.pull(latm::HEADER_LEN)?;
                if self.filled < latm::HEADER_LEN {
                    return Ok(None);
                }
            }
            let hdr = match self.buf.get(..self.filled).map(latm::parse_header) {
                Some(Ok(hdr)) => hdr,
                _ => {
                    self.scan_past_garbage()?;
                    continue;
                }
            };
            if self.filled < hdr.frame_len {
                self.pull(hdr.frame_len)?;
                if self.filled < hdr.frame_len {
                    return Ok(None);
                }
            }
            let el = {
                let body = self
                    .buf
                    .get(latm::HEADER_LEN..hdr.frame_len)
                    .ok_or(DecodeError::Internal)?;
                latm::parse_audio_mux_element(body, self.latm)?
            };
            if let Some(cfg) = el.config {
                // 配置可在流中重复出现（ffmpeg 每 20 帧重发一次）；变了就是流中途换参数。
                match self.latm {
                    Some(cur) if cur != cfg => return Err(DecodeError::Unsupported),
                    _ => self.latm = Some(cfg),
                }
            }
            return Ok(Some(Frame {
                total_len: hdr.frame_len,
                payload_bit: latm::HEADER_LEN * 8 + el.payload_bit,
                payload_len: el.payload_len,
            }));
        }
    }

    /// 解缓冲头部的这一帧并消费它；`frame_start` 落在当前 `pos`。
    fn decode_current(&mut self, frame: Frame) -> Result<(), DecodeError> {
        let channels = usize::from(self.fmt.channels);
        if channels == 0 {
            return Err(DecodeError::Internal);
        }
        if frame.payload_len == 0 {
            // 空帧（只有 END/FIL）：整帧丢弃，不产出样点。
            self.consume(frame.total_len);
            self.frame_start = self.pos;
            self.frame_frames = 0;
            self.cursor = 0;
            return Ok(());
        }
        let payload: &[u8] = if frame.payload_bit.is_multiple_of(8) {
            let at = frame.payload_bit / 8;
            self.buf
                .get(at..at + frame.payload_len)
                .ok_or(DecodeError::Internal)?
        } else {
            let filled = self.filled;
            let src = self.buf.get(..filled).ok_or(DecodeError::Internal)?;
            align_bits(src, frame.payload_bit, frame.payload_len, &mut self.shift)?;
            self.shift
                .get(..frame.payload_len)
                .ok_or(DecodeError::Internal)?
        };
        let pcm = self
            .pcm
            .get_mut(..channels * MAX_FRAME_SAMPLES)
            .ok_or(DecodeError::Internal)?;
        let dec = self.dec.as_mut().ok_or(DecodeError::Internal)?;
        let info = dec.decode_block(payload, pcm)?;
        if info.channels != channels {
            return Err(DecodeError::InvalidData);
        }
        if info.samples > 0 {
            self.nominal_samples = info.samples;
            if info.samples == SBR_FRAME_SAMPLES && !self.sbr_rate_applied {
                // 首帧预扫/显式配置都未确认 SBR，解码中途才出现 SBR：按格式跳变拒绝，
                // 不再静默把采样率翻倍（09 C-51 #6 / C-54）。
                return Err(DecodeError::HeAacPsUnsupported);
            }
        }
        self.consume(frame.total_len);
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

    /// 解析起点：判定容器、64KiB 内跳前导垃圾（09 C-30 第 10 项），锁定格式与解码器。
    fn parse_open(&mut self) -> Result<(), DecodeError> {
        self.pull(LEAD_IN_SCAN)?;
        self.latm = None;
        // 重开/回退重解析时清掉上一轮的 SBR 标称帧长与翻倍标记，否则 restart 后采样率不再翻倍。
        self.nominal_samples = FRAME_SAMPLES;
        self.sbr_rate_applied = false;
        self.container = if self.buf.get(..2).is_some_and(|b| latm::is_sync(b, 0)) {
            Container::Latm
        } else {
            Container::Adts
        };
        match self.container {
            Container::Adts => self.parse_open_adts(),
            Container::Latm => self.parse_open_latm(),
        }
    }

    /// ADTS 起点解析：跳前导垃圾后锁定 LC 与声道。
    fn parse_open_adts(&mut self) -> Result<(), DecodeError> {
        let filled = self.filled;
        let buf = self.buf.get(..filled).ok_or(DecodeError::Internal)?;
        let skip = AdtsFrames::new(buf)?.lead_in_skipped();
        self.consume(skip);
        let filled = self.filled;
        let buf = self.buf.get(..filled).ok_or(DecodeError::Internal)?;
        let hdr = parse_header(buf)?;
        if hdr.object_type != 2 {
            // 07 第五编：只做 LC；Main/SSR/LTP 一律拒绝（1.3.0 三档：aac_profile_unsupported）。
            return Err(DecodeError::AacProfileUnsupported);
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
        self.prescan_first_frame(hdr.sampling_index)?;
        Ok(())
    }

    /// 显式配置注入：MP4 的 AOT=5/29 与 syncExt 信令在 `open` 期锁定输出规格，
    /// 后续首帧即使没带可预扫的 SBR 扩展也不会把核心率/声道当成最终值。
    pub(crate) fn apply_explicit_sbr(&mut self, output_rate: u32, force_ps: bool) {
        if self.dec.is_none() {
            return;
        }
        self.fmt.sample_rate = output_rate;
        self.nominal_samples = SBR_FRAME_SAMPLES;
        self.sbr_rate_applied = true;
        if force_ps || self.fmt.channels == 1 {
            self.fmt.channels = 2;
            if let Some(dec) = self.dec.as_mut() {
                dec.set_ps_mode();
            }
        }
    }

    /// 首帧预扫（09 C-51 v4 方案 (a)）：零信令流（ADTS 无 ASC，或 MP4 的 ASC 无 AOT=5/29、
    /// 无 syncExt 0x2B7/0x548）在 `open` 末尾做一次 best-effort 提前拒收——复用现成 LC
    /// 首帧解析，看 `fill_element` 是否带 `EXT_SBR_DATA`(0x0D)/`EXT_SBR_DATA_CRC`(0x0E)。
    ///
    /// 预扫解析失败（首帧损坏 / 截断 / 非 AAC / sample table 异常）一律**降级放行**，
    /// 不改 `open` 的错误面；只有明确检出 HE-AAC 才在 `open` 拒。
    fn prescan_first_frame(&mut self, sampling_index: u8) -> Result<(), DecodeError> {
        let Ok(Some(frame)) = self.peek_frame() else {
            return Ok(());
        };
        if frame.payload_len == 0 {
            return Ok(());
        }
        // LATM 的 PayloadMux 不做字节对齐（09 C-48）；先按位搬进临时缓冲再复用 LC 解析。
        let mut aligned = Vec::new();
        let payload: &[u8] = if frame.payload_bit.is_multiple_of(8) {
            let at = frame.payload_bit / 8;
            let Some(payload) = self.buf.get(at..at + frame.payload_len) else {
                return Ok(());
            };
            payload
        } else {
            let Some(src) = self.buf.get(..self.filled) else {
                return Ok(());
            };
            if align_bits(src, frame.payload_bit, frame.payload_len, &mut aligned).is_err() {
                return Ok(());
            }
            let Some(payload) = aligned.get(..frame.payload_len) else {
                return Ok(());
            };
            payload
        };
        let mut scratch = Vec::with_capacity(8);
        if ics::parse_block_into(payload, sampling_index, &mut scratch).is_err() {
            return Ok(());
        }
        let Some(ext) = scratch.iter().find_map(|e| e.sbr) else {
            return Ok(());
        };
        let Some(rate) = SAMPLE_RATES.get(usize::from(sampling_index)).copied() else {
            return Ok(());
        };
        let id_aac = if scratch.iter().any(|e| e.id == ElementId::Cpe) {
            ELEM_CPE
        } else {
            ELEM_SCE
        };
        let mut trial = SbrState::new();
        if trial
            .decode_extension(payload, ext.bit, ext.bits, ext.crc, id_aac, rate)
            .is_err()
        {
            return Ok(());
        }
        // 检出 SBR 扩展：标称帧长与输出采样率按 2× 记（解析失败按 turnoff 纯上采样）。
        self.nominal_samples = SBR_FRAME_SAMPLES;
        if !self.sbr_rate_applied {
            self.fmt.sample_rate = self.fmt.sample_rate.saturating_mul(2);
            self.sbr_rate_applied = true;
        }
        if id_aac == ELEM_SCE {
            // 单声道核心 + SBR = 隐含 HE-AACv2（PS）：输出 2 声道。
            self.fmt.channels = 2;
            if let Some(dec) = self.dec.as_mut() {
                dec.set_ps_mode();
            }
        }
        Ok(())
    }

    /// LOAS 起点解析：跳前导垃圾后取首帧 `StreamMuxConfig`，据此锁定量化参数。
    ///
    /// 只认**自带配置**（`useSameStreamMux == 0`）的帧作为起点：`useSameStreamMux == 1`
    /// 的帧没有配置来源，不能当第一帧。
    fn parse_open_latm(&mut self) -> Result<(), DecodeError> {
        let filled = self.filled;
        let buf = self.buf.get(..filled).ok_or(DecodeError::Internal)?;
        let limit = buf.len().min(LEAD_IN_SCAN);
        let mut found = None;
        let mut saw_sync = false;
        let mut profile_unsupported = false;
        for at in 0..limit {
            let Some(rest) = buf.get(at..) else {
                break;
            };
            if !latm::is_sync(rest, 0) {
                continue;
            }
            saw_sync = true;
            let Ok(hdr) = latm::parse_header(rest) else {
                continue;
            };
            let Some(body) = rest.get(latm::HEADER_LEN..hdr.frame_len) else {
                continue;
            };
            let el = match latm::parse_audio_mux_element(body, None) {
                Ok(el) => el,
                Err(DecodeError::AacProfileUnsupported) => {
                    profile_unsupported = true;
                    continue;
                }
                Err(_) => continue,
            };
            if let Some(cfg) = el.config {
                found = Some((at, cfg));
                break;
            }
        }
        // 有同步字但凑不出可用配置 = 是这个容器、但用了本库不支持的形态（如多节目）。
        let (start, cfg) = found.ok_or(if profile_unsupported {
            DecodeError::AacProfileUnsupported
        } else if saw_sync {
            DecodeError::Unsupported
        } else {
            DecodeError::NotAac
        })?;
        self.consume(start);
        self.latm = Some(cfg);
        let mut fmt = PcmFormat {
            sample_rate: cfg.sample_rate,
            channels: cfg.channel_config,
            bits_per_sample: 32,
            valid_bits: 32,
            sample_format: SampleFormat::Float,
            channel_mask: None,
        };
        let mut dec = FrameDecoder::new(cfg.sampling_index);
        if cfg.sbr_signaled {
            // ASC 显式 AOT=5/29：输出规格在 open 期就位，避免首帧先按 LC 输出再跳变。
            fmt.sample_rate = cfg.sample_rate.saturating_mul(2);
            if cfg.ps_signaled || cfg.channel_config == 1 {
                // 与预扫口径一致：单声道核心 + SBR 按 HE-AACv2（PS）输出 2 声道。
                fmt.channels = 2;
                dec.set_ps_mode();
            }
            self.nominal_samples = SBR_FRAME_SAMPLES;
            self.sbr_rate_applied = true;
        }
        self.fmt = fmt;
        if self.shift.capacity() < latm::MAX_PAYLOAD {
            self.shift = vec![0u8; latm::MAX_PAYLOAD];
        }
        self.dec = Some(dec);
        self.frame_start = 0;
        self.frame_frames = 0;
        self.cursor = 0;
        self.pos = 0;
        self.prescan_first_frame(cfg.sampling_index)?;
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
        self.latm = None;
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
        self.container = Container::Adts;
        self.latm = None;
        self.shift = Vec::new();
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
            // 前向：把当前帧剩余部分记为已交付。丢弃已解码帧后 frame_start 同步到 pos，
            // 否则之后回到旧 frame_start..pos 之间会被误判为前向而不触发 restart（源可能已在 EOF）。
            self.pos = self.frame_start + self.frame_frames as u64;
            self.frame_start = self.pos;
            self.frame_frames = 0;
            self.cursor = 0;
        }
        loop {
            if self.pos == frame {
                return Ok(self.pos);
            }
            let Some(cur) = self.peek_frame()? else {
                return Ok(self.pos);
            };
            let n = u64::from(self.nominal_samples as u32);
            // 当前帧与下一帧都整帧落在目标之前：只消费字节，不解码。
            // 每帧采样数固定（LC 1024，SBR 2048），所以留两帧就够补重叠。
            if self.pos + n + n <= frame {
                self.consume(cur.total_len);
                self.pos += n;
                self.frame_start = self.pos;
                continue;
            }
            // 剩下至多两帧：老实解出来。第一帧的输出丢弃，只为了把 IMDCT 重叠
            // 状态补齐——否则落点帧的整帧都少掉前置重叠（07 第五编 ≤1 帧误差的来源）。
            self.decode_current(cur)?;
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
            self.frame_start = self.pos;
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
        self.shift = Vec::new();
        Ok(())
    }
}

/// 把 `src` 里从第 `bit` 位起的 `len` 字节内容按位左移，使首字节 MSB 对齐写入 `dst`。
///
/// LATM 的 `PayloadMux()` 是裸比特串（05 T105），`raw_data_block` 解析器只吃字节对齐输入，
/// 故先重排。`dst` 容量由 `open()` 一次预留，运行期不再分配。
fn align_bits(src: &[u8], bit: usize, len: usize, dst: &mut Vec<u8>) -> Result<(), DecodeError> {
    dst.clear();
    dst.resize(len, 0);
    for i in 0..len {
        let mut byte = 0u8;
        for b in 0..8 {
            let at = bit + i * 8 + b;
            let raw = src.get(at / 8).copied().ok_or(DecodeError::InvalidData)? >> (7 - (at % 8));
            byte = (byte << 1) | (raw & 1);
        }
        if let Some(cell) = dst.get_mut(i) {
            *cell = byte;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BytesSource;

    const LC_22K: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/aac/aac_22050_1_64k.aac"
    ));

    #[test]
    #[allow(clippy::panic)] // 测试夹具失败时直接 panic 报出原因
    fn late_sbr_without_prescan_is_rejected_as_format_change() {
        const HE_MP4: &[u8] = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/mp4/he.mp4"
        ));
        let mut src = BytesSource::new(HE_MP4.to_vec().into());
        let track = match crate::decoders::mp4::parse(&mut src) {
            Ok(track) => track,
            Err(e) => panic!("he.mp4 parse: {e:?}"),
        };
        let loc = match track.sample_loc(0) {
            Some(loc) => loc,
            None => panic!("sample 0"),
        };
        let start = usize::try_from(loc.phys).unwrap_or(usize::MAX);
        let end = start.saturating_add(loc.size as usize);
        let Some(payload) = HE_MP4.get(start..end) else {
            panic!("sample 0 range");
        };
        let Some(total) = 7usize.checked_add(payload.len()) else {
            panic!("frame length overflow");
        };
        let mut dec = AacDecoder::new();
        dec.state = DecoderState::Opened;
        dec.container = Container::Adts;
        dec.fmt = PcmFormat {
            sample_rate: 22_050,
            channels: 2,
            bits_per_sample: 32,
            valid_bits: 32,
            sample_format: SampleFormat::Float,
            channel_mask: None,
        };
        dec.dec = Some(FrameDecoder::new(7));
        // 手工 ADTS 头（无 CRC，13 位帧长），模拟首帧预扫未确认 SBR 的路径。
        let l = total as u16;
        let h = [
            0xFF,
            0xF1,
            0x4C,
            0x80 | ((l >> 11) as u8 & 0x03),
            ((l >> 3) & 0xFF) as u8,
            ((l & 0x07) as u8) << 5 | 0x1F,
            0xFC,
        ];
        let Some(dst) = dec.buf.get_mut(..total) else {
            panic!("buffer range");
        };
        let (hdr, body) = dst.split_at_mut(7);
        hdr.copy_from_slice(&h);
        body.copy_from_slice(payload);
        dec.filled = total;
        dec.eof = true;
        let frame = Frame {
            total_len: total,
            payload_bit: 56,
            payload_len: payload.len(),
        };
        assert_eq!(
            dec.decode_current(frame),
            Err(DecodeError::HeAacPsUnsupported)
        );
    }

    #[test]
    fn restart_clears_sbr_rate_state() {
        let mut dec = AacDecoder::new();
        assert!(dec
            .open(Box::new(BytesSource::new(LC_22K.to_vec().into())))
            .is_ok());
        // 模拟上一轮流为 HE-AAC：采样率已翻倍、标称帧长 2048。
        dec.nominal_samples = SBR_FRAME_SAMPLES;
        dec.sbr_rate_applied = true;
        assert!(dec.restart().is_ok());
        assert_eq!(dec.fmt.sample_rate, 22050);
        assert_eq!(dec.nominal_samples, FRAME_SAMPLES);
        assert!(!dec.sbr_rate_applied);
    }
}
