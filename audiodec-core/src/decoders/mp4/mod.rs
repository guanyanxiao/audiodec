//! MP4 容器（09 C-50）：`mp4a`（AAC-LC）与 `alac` 两种音轨。
//!
//! 分工：
//! - [`boxes`]：盒游标与定长解码，不碰 `mdat`；
//! - `track`：`moov` 语义、`stsd`/`esds`/`alac` 配置、样本表与校验；
//! - 本文件：[`Mp4AacSource`] 把样本拼成一条 **ADTS 字节流**交给 [`AacDecoder`]（解码零复制：
//!   payload 直接从底层源读进调用方缓冲，只在样本前插 7 字节头）、
//!   [`Mp4AacDecoder`] 按 `elst.media_time` 丢掉输出头部（priming），以及
//!   [`Mp4FrameReader`] 按样本表逐帧取原始字节（ALAC 用，见 `decoders/alac`）。
//!
//! 不做：fragmented MP4、多音轨混流、`mdat` 内非样本数据。

pub mod boxes;
mod track;

pub use track::{parse, probe_codec, AacLcConfig, AlacConfig, Mp4AudioTrack, Mp4Codec};

use alloc::boxed::Box;

use crate::decoders::aac::AacDecoder;
use crate::decoders::Decoder;
use crate::error::{DecodeError, SourceError};
use crate::format::{DecoderState, PcmFormat};
use crate::source::{AudioSource, SeekFrom};
use alloc::vec::Vec;

/// ADTS 头长度（无 CRC）。
const ADTS_HEADER: usize = 7;
/// 单帧字节上限（挡畸形 `stsz`）。
const MAX_FRAME_BYTES: u32 = 1 << 20;
/// ADTS 13 位帧长上限。
const ADTS_MAX_FRAME: u64 = (1 << 13) - 1;

/// 把底层源定位到 `target`（前进用读丢弃，后退只有可 seek 的源才允许）。
///
/// `phys` 是调用方维护的"底层源当前绝对偏移"，成功后更新为目标值。
pub fn ensure_phys(
    src: &mut dyn AudioSource,
    phys: &mut u64,
    target: u64,
) -> Result<(), SourceError> {
    if *phys == target {
        return Ok(());
    }
    if src.is_seekable() {
        let got = src.seek(SeekFrom::Start(target))?;
        if got != target {
            return Err(SourceError::InvalidPos);
        }
    } else if target > *phys {
        let mut left = target - *phys;
        let mut tmp = [0u8; 4096];
        while left > 0 {
            let want = usize::try_from(left.min(4096)).map_err(|_| SourceError::InvalidPos)?;
            let dst = tmp.get_mut(..want).ok_or(SourceError::InvalidPos)?;
            let n = src.read(dst)?;
            if n == 0 {
                return Err(SourceError::Malformed);
            }
            left -= n as u64;
        }
    } else {
        // 不可 seek 的源不能回退（02 3.3）。
        return Err(SourceError::Unsupported);
    }
    *phys = target;
    Ok(())
}

/// MP4 AAC 数据源：对外表现为一条 ADTS 字节流。
///
/// 虚拟偏移 = 每样本 `7 + size` 累加；payload 由底层源直接读进调用方缓冲。
pub struct Mp4AacSource {
    src: Box<dyn AudioSource + Send>,
    track: Mp4AudioTrack,
    config: AacLcConfig,
    /// 当前样本下标。
    sample: u32,
    /// 当前样本内已发出的字节数（`0..=7+size`）。
    off: u64,
    /// 当前样本的 ADTS 头（`off == 0` 时重建）。
    header: [u8; ADTS_HEADER],
    /// 底层源当前绝对偏移。
    phys: u64,
    /// 合成流偏移。
    virt: u64,
    /// 合成流总长。
    total: u64,
}

impl Mp4AacSource {
    /// 用已解析的音轨构造；音轨必须是 AAC-LC。
    fn new(src: Box<dyn AudioSource + Send>, track: Mp4AudioTrack) -> Result<Self, DecodeError> {
        let config = match track.codec() {
            Mp4Codec::AacLc(cfg) => cfg,
            Mp4Codec::Alac(_) => return Err(DecodeError::Unsupported),
        };
        let total = track.stream_len();
        Ok(Self {
            src,
            track,
            config,
            sample: 0,
            off: 0,
            header: [0u8; ADTS_HEADER],
            phys: 0,
            virt: 0,
            total,
        })
    }

    /// 解析 `src` 并构造；容器层错误原样上抛。
    pub fn open(mut src: Box<dyn AudioSource + Send>) -> Result<Self, DecodeError> {
        let track = parse(&mut *src)?;
        // 解析把源读到了 moov 之后；交给 ADTS 路径前复位到起点（不可 seek 的源从 0 起顺序读）。
        if src.is_seekable() {
            src.seek(SeekFrom::Start(0))
                .map_err(DecodeError::from_source)?;
        }
        Self::new(src, track)
    }

    /// 输出总帧数（已扣 priming）。
    pub fn total_frames(&self) -> u64 {
        self.track.total_frames()
    }

    /// ASC 是否有显式 SBR/PS 信令（用于把配置注入解码器，避免首帧规格跳变）。
    fn explicit_he_aac(&self) -> (bool, bool) {
        let AacLcConfig {
            sbr_signaled,
            ps_signaled,
            ..
        } = self.config;
        (sbr_signaled, ps_signaled)
    }

    /// 头部需丢弃的帧数（`elst.media_time`）。
    pub fn priming_frames(&self) -> u64 {
        self.track.priming_frames()
    }

    /// 音轨声道数。
    pub fn track_channels(&self) -> u8 {
        self.track.channels()
    }

    /// 容器层标称采样率（含 syncExt/AOT=29 的 2× 换算；零信令隐含 SBR 待解码器预扫确认）。
    pub fn track_sample_rate(&self) -> u32 {
        self.track.sample_rate()
    }

    /// 当前样本的 ADTS 头（按 13 位帧长上限校验）。
    fn build_header(&mut self) -> Result<(), SourceError> {
        let size = self
            .track
            .sample_size(self.sample)
            .ok_or(SourceError::Malformed)?;
        let frame_len = u64::from(size) + ADTS_HEADER as u64;
        if frame_len > ADTS_MAX_FRAME {
            return Err(SourceError::Unsupported);
        }
        let frame_len = frame_len as u16;
        let ch = self.config.channels;
        let mut h = [0u8; ADTS_HEADER];
        let [a, b, c, d, e, f, g] = &mut h;
        *a = 0xFF;
        // MPEG-4、layer 0、无 CRC。
        *b = 0xF1;
        // profile = AOT-1 = 1（LC），采样率索引，private = 0，声道配置高 1 位。
        *c = (1 << 6) | ((self.config.sampling_index & 0x0F) << 2) | (ch >> 2);
        *d = ((ch & 0x03) << 6) | ((frame_len >> 11) as u8 & 0x03);
        *e = ((frame_len >> 3) & 0xFF) as u8;
        *f = (((frame_len & 0x07) as u8) << 5) | 0x1F;
        *g = 0xFC;
        self.header = h;
        Ok(())
    }

    /// 把底层源定位到 `target`（前进用读丢弃，后退只有可 seek 的源才允许）。
    fn ensure_phys(&mut self, target: u64) -> Result<(), SourceError> {
        ensure_phys(&mut *self.src, &mut self.phys, target)
    }
}

impl AudioSource for Mp4AacSource {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        let mut out = 0usize;
        while out < buf.len() {
            let dst_len = buf.len() - out;
            let count = self.track.sample_count();
            if self.sample >= count {
                break;
            }
            let loc = self
                .track
                .sample_loc(self.sample)
                .ok_or(SourceError::Malformed)?;
            let total = u64::from(loc.size) + ADTS_HEADER as u64;
            if self.off == 0 {
                self.build_header()?;
            }
            if self.off < ADTS_HEADER as u64 {
                let from = usize::try_from(self.off).map_err(|_| SourceError::InvalidPos)?;
                let n = (ADTS_HEADER - from).min(dst_len);
                let head = self
                    .header
                    .get(from..from + n)
                    .ok_or(SourceError::InvalidPos)?;
                buf.get_mut(out..out + n)
                    .ok_or(SourceError::InvalidPos)?
                    .copy_from_slice(head);
                self.off += n as u64;
                self.virt += n as u64;
                out += n;
                continue;
            }
            let payload_off = self.off - ADTS_HEADER as u64;
            let want = (u64::from(loc.size) - payload_off).min(dst_len as u64);
            let want = usize::try_from(want).map_err(|_| SourceError::InvalidPos)?;
            self.ensure_phys(loc.phys + payload_off)?;
            let dst = buf
                .get_mut(out..out + want)
                .ok_or(SourceError::InvalidPos)?;
            let n = self.src.read(dst)?;
            if n == 0 {
                // 文件截断：样本声明了长度却读不到。
                return Err(SourceError::Malformed);
            }
            self.phys += n as u64;
            self.off += n as u64;
            self.virt += n as u64;
            out += n;
            if self.off == total {
                self.sample += 1;
                self.off = 0;
            }
        }
        Ok(out)
    }

    fn seek(&mut self, pos: SeekFrom) -> Result<u64, SourceError> {
        if !self.src.is_seekable() {
            return Err(SourceError::Unsupported);
        }
        let target: i128 = match pos {
            SeekFrom::Start(p) => i128::from(p),
            SeekFrom::Current(d) => i128::from(self.virt) + i128::from(d),
            SeekFrom::End(d) => i128::from(self.total) + i128::from(d),
        };
        if target < 0 {
            return Err(SourceError::InvalidPos);
        }
        let target = u64::try_from(target).map_err(|_| SourceError::InvalidPos)?;
        if target > self.total {
            return Err(SourceError::InvalidPos);
        }
        if target == self.total {
            self.sample = self.track.sample_count();
            self.off = 0;
            self.virt = target;
            return Ok(target);
        }
        let (sample, start) = self
            .track
            .virt_to_sample(target)
            .ok_or(SourceError::Malformed)?;
        self.sample = sample;
        self.off = target - start;
        self.virt = target;
        Ok(target)
    }

    fn position(&self) -> u64 {
        self.virt
    }

    fn len_hint(&self) -> Option<u64> {
        Some(self.total)
    }

    fn is_seekable(&self) -> bool {
        self.src.is_seekable()
    }

    fn peek(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        let saved = (self.sample, self.off, self.virt, self.phys);
        let out = self.read(buf);
        self.sample = saved.0;
        self.off = saved.1;
        self.virt = saved.2;
        if self.src.is_seekable() {
            self.src.seek(SeekFrom::Start(saved.3))?;
            self.phys = saved.3;
        }
        out
    }
}

/// 单帧读取器：按样本表把 MP4 里的编解码帧逐块取出（供 ALAC 等自带帧长的解码器用）。
pub struct Mp4FrameReader {
    src: Box<dyn AudioSource + Send>,
    track: Mp4AudioTrack,
    /// 下一个待读样本下标。
    sample: u32,
    /// 底层源当前绝对偏移。
    phys: u64,
    buf: Vec<u8>,
}

impl Mp4FrameReader {
    /// 解析容器并定位到首样本。
    pub fn open(mut src: Box<dyn AudioSource + Send>) -> Result<Self, DecodeError> {
        let track = parse(&mut *src)?;
        if src.is_seekable() {
            src.seek(SeekFrom::Start(0))
                .map_err(DecodeError::from_source)?;
        }
        Ok(Self {
            src,
            track,
            sample: 0,
            phys: 0,
            buf: Vec::new(),
        })
    }

    /// 音轨编解码配置。
    pub fn codec(&self) -> Mp4Codec {
        self.track.codec()
    }

    /// 样点数。
    pub fn sample_count(&self) -> u32 {
        self.track.sample_count()
    }

    /// 输出总帧数（已扣 priming）。
    pub fn total_frames(&self) -> u64 {
        self.track.total_frames()
    }

    /// 头部需丢弃的帧数（`elst.media_time`）。
    pub fn priming_frames(&self) -> u64 {
        self.track.priming_frames()
    }

    /// 定位到第 `sample` 个样本（解码器据此重排帧号）。
    pub fn seek_sample(&mut self, sample: u32) -> Result<(), DecodeError> {
        let loc = self
            .track
            .sample_loc(sample)
            .ok_or(DecodeError::InvalidData)?;
        ensure_phys(&mut *self.src, &mut self.phys, loc.phys).map_err(DecodeError::from_source)?;
        self.sample = sample;
        Ok(())
    }

    /// 取下一帧原始字节；到末尾返回 `None`。
    pub fn next_frame(&mut self) -> Result<Option<&[u8]>, DecodeError> {
        if self.sample >= self.track.sample_count() {
            return Ok(None);
        }
        let loc = self
            .track
            .sample_loc(self.sample)
            .ok_or(DecodeError::InvalidData)?;
        let size = loc.size as usize;
        if size == 0 || loc.size > MAX_FRAME_BYTES {
            return Err(DecodeError::InvalidData);
        }
        let Self { src, phys, buf, .. } = self;
        ensure_phys(&mut **src, phys, loc.phys).map_err(DecodeError::from_source)?;
        buf.clear();
        buf.resize(size, 0);
        crate::decoders::read_exact(&mut **src, buf)?;
        *phys = phys.saturating_add(size as u64);
        self.sample += 1;
        Ok(Some(&self.buf))
    }
}

/// MP4 AAC 解码器：ADTS 复用 [`AacDecoder`]，只在输出头部按 `elst.media_time` 裁剪。
pub struct Mp4AacDecoder {
    inner: AacDecoder,
    /// 头部仍需丢弃的采样帧数。
    left: u64,
    /// 已裁剪的总帧数（`elst.media_time`）。
    trim: u64,
    /// 输出总帧数（MP4 的 `stts` 给的准数，不依赖 ADTS 猜）。
    total: u64,
    /// 已交付帧数（尾部按 `total` 裁剪要数它）。
    produced: u64,
    /// 声道数（裁剪时换算元素数）。
    channels: usize,
}

impl Default for Mp4AacDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Mp4AacDecoder {
    /// 建空解码器（`Closed`）。
    pub fn new() -> Self {
        Self {
            inner: AacDecoder::new(),
            left: 0,
            trim: 0,
            total: 0,
            produced: 0,
            channels: 0,
        }
    }

    /// 丢掉输出头部的 `left` 帧（可能跨多次 `read`）。
    fn drop_head<T: Copy>(
        inner: &mut AacDecoder,
        left: &mut u64,
        channels: usize,
        read: fn(&mut AacDecoder, &mut [T]) -> Result<usize, DecodeError>,
        buf: &mut [T],
    ) -> Result<usize, DecodeError> {
        if channels == 0 {
            return Err(DecodeError::Internal);
        }
        let mut skip = *left;
        loop {
            let n = read(inner, buf)?;
            if n == 0 {
                *left = skip;
                return Ok(0);
            }
            let frames = n / channels;
            if frames == 0 {
                // 缓冲不足一帧：上层违约。
                return Err(DecodeError::InvalidArg);
            }
            let frames = frames as u64;
            if frames <= skip {
                skip -= frames;
                *left = skip;
                // 恰好裁完：继续读下一段，别把"0 字节"当成 EOF 交给上层。
                continue;
            }
            let drop = usize::try_from(skip).map_err(|_| DecodeError::LimitExceeded)? * channels;
            buf.copy_within(drop..n, 0);
            *left = 0;
            return Ok(n - drop);
        }
    }
}

impl Mp4AacDecoder {
    /// 三路共用的读取：先丢头部 `left` 帧，再按 `total` 裁尾。
    fn pump<T: Copy>(
        &mut self,
        buf: &mut [T],
        read: fn(&mut AacDecoder, &mut [T]) -> Result<usize, DecodeError>,
    ) -> Result<usize, DecodeError> {
        let ch = self.channels;
        if ch == 0 {
            return Err(DecodeError::Internal);
        }
        let left_frames = self.total.saturating_sub(self.produced);
        let cap = usize::try_from(left_frames.saturating_mul(ch as u64))
            .unwrap_or(usize::MAX)
            .min(buf.len());
        if cap == 0 {
            return Ok(0);
        }
        let dst = buf.get_mut(..cap).ok_or(DecodeError::Internal)?;
        let n = if self.left > 0 {
            let mut l = self.left;
            let n = Self::drop_head(&mut self.inner, &mut l, ch, read, dst)?;
            self.left = l;
            n
        } else {
            read(&mut self.inner, dst)?
        };
        self.produced += (n / ch) as u64;
        Ok(n)
    }
}

impl Decoder for Mp4AacDecoder {
    fn open(&mut self, source: Box<dyn AudioSource + Send>) -> Result<(), DecodeError> {
        let src = Mp4AacSource::open(source)?;
        let mut trim = src.priming_frames();
        let mut total = src.total_frames();
        let track_rate = src.track_sample_rate();
        let (sbr_signaled, ps_signaled) = src.explicit_he_aac();
        self.inner.open(Box::new(src))?;
        if sbr_signaled {
            // 显式 AOT=5/29 或 syncExt：输出规格在 open 期落定（与 LATM 口径一致）。
            self.inner.apply_explicit_sbr(
                track_rate,
                ps_signaled || { self.inner.get_pcm_format().channels == 1 },
            );
        }
        let fmt = self.inner.get_pcm_format();
        let channels = usize::from(fmt.channels);
        // 零信令隐含 SBR/PS（如 File2：ASC 无 0x2B7，mdhd timescale=核心率 22050）：
        // 轨道时长按核心率计，解码器预扫后输出率翻倍 → 输出帧数/裁剪帧数同步按比例换算。
        if track_rate != 0 && fmt.sample_rate > track_rate {
            let scale = |v: u64| -> u64 {
                let n = u128::from(v) * u128::from(fmt.sample_rate);
                u64::try_from(n / u128::from(track_rate)).unwrap_or(u64::MAX)
            };
            trim = scale(trim);
            total = scale(total);
        }
        self.trim = trim;
        self.left = trim;
        self.total = total;
        self.channels = channels;
        Ok(())
    }

    fn read_i16(&mut self, buffer: &mut [i16]) -> Result<usize, DecodeError> {
        self.pump(buffer, AacDecoder::read_i16)
    }

    fn read_i32(&mut self, buffer: &mut [i32]) -> Result<usize, DecodeError> {
        self.pump(buffer, AacDecoder::read_i32)
    }

    fn read_f32(&mut self, buffer: &mut [f32]) -> Result<usize, DecodeError> {
        self.pump(buffer, AacDecoder::read_f32)
    }

    fn seek(&mut self, frame: u64) -> Result<u64, DecodeError> {
        let target = frame.saturating_add(self.trim);
        let landed = self.inner.seek(target)?;
        self.left = target.saturating_sub(landed);
        self.produced = landed.saturating_sub(self.trim);
        Ok(landed.saturating_sub(self.trim))
    }

    fn get_position(&self) -> u64 {
        self.inner.get_position().saturating_sub(self.trim)
    }

    fn get_total_frames(&self) -> Option<u64> {
        Some(self.total)
    }

    fn get_pcm_format(&self) -> PcmFormat {
        self.inner.get_pcm_format()
    }

    fn get_state(&self) -> DecoderState {
        self.inner.get_state()
    }

    fn close(&mut self) -> Result<(), DecodeError> {
        self.left = 0;
        self.trim = 0;
        self.total = 0;
        self.produced = 0;
        self.channels = 0;
        self.inner.close()
    }
}
