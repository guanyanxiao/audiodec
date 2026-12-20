//! ALAC（09 C-50）：MP4 `alac` 音轨的无损解码器。
//!
//! 位流布局按 ALAC 规范核对（ffmpeg 4.4.2 `libavcodec/alac.c` 仅作格式文档，实现独立重写）：
//! 帧 = 3 bit 元素类型 + 4 bit 标签 + 12 bit 保留 + 1 bit `has_size` + 2 bit 保留
//! + 1 bit `is_compressed`（取反）+（可选 32 bit 样点数）+ 压缩体或裸样本，末接 END 元素。
//!
//! 门禁：`tests/data/mp4/a.s16le`（ffmpeg 解码结果，等于源 PCM）逐字节比对。
//!
//! 不做：20/32 bit、>2 声道、多元素帧、帧样点数超过 cookie 的 `frame_length`。

mod lpc;
mod rice;

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::convert::{CastFrom, PcmS32};
use crate::decoders::mp4::{AlacConfig, Mp4Codec, Mp4FrameReader};
use crate::decoders::Decoder;
use crate::error::DecodeError;
use crate::format::{DecoderState, PcmFormat, SampleFormat};
use crate::source::AudioSource;

/// LPC 系数上限（规范 5 bit 阶数，最大 31）。
const MAX_COEFS: usize = 32;
/// `frame_length` 上限（比常见的 4096 宽，挡畸形 cookie）。
const MAX_FRAME_SAMPLES: u32 = 1 << 16;
/// 元素类型：单声道元素。
const ELEM_SCE: u32 = 0;
/// 元素类型：声道对元素。
const ELEM_CPE: u32 = 1;
/// 元素类型：低频效果声道（按单声道处理）。
const ELEM_LFE: u32 = 3;
/// 元素类型：帧结束。
const ELEM_END: u32 = 7;

/// 帧内大端位读取器。
struct Bits<'a> {
    data: &'a [u8],
    /// 已消耗位数。
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// 剩余位数。
    fn left(&self) -> usize {
        (self.data.len() * 8).saturating_sub(self.pos)
    }

    /// 读 `n`（≤ 32）位无符号。
    fn u32(&mut self, n: u32) -> Result<u32, DecodeError> {
        if n > 32 || self.left() < n as usize {
            return Err(DecodeError::InvalidData);
        }
        let mut v = 0u32;
        let mut rest = n;
        while rest > 0 {
            let byte = *self
                .data
                .get(self.pos >> 3)
                .ok_or(DecodeError::InvalidData)?;
            let off = (self.pos & 7) as u32;
            let take = (8 - off).min(rest);
            let shift = 8 - off - take;
            let mask = ((1u16 << take) - 1) as u8;
            v = (v << take) | u32::from((byte >> shift) & mask);
            self.pos += take as usize;
            rest -= take;
        }
        Ok(v)
    }

    /// 读 `n` 位有符号（补码）。
    fn i32(&mut self, n: u32) -> Result<i32, DecodeError> {
        let v = self.u32(n)?;
        if n >= 32 {
            return Ok(v as i32);
        }
        Ok(((v << (32 - n)) as i32) >> (32 - n))
    }

    /// 预读 `n` 位（不前进）。
    fn peek(&self, n: u32) -> Result<u32, DecodeError> {
        let mut copy = Self {
            data: self.data,
            pos: self.pos,
        };
        copy.u32(n)
    }

    /// 跳过 `n` 位。
    fn skip(&mut self, n: u32) -> Result<(), DecodeError> {
        if self.left() < n as usize {
            return Err(DecodeError::InvalidData);
        }
        self.pos += n as usize;
        Ok(())
    }

    /// 一元码：最多吃 9 个 `1`，遇 `0` 停（`0` 也吃掉）；返回前面 `1` 的个数。
    fn unary9(&mut self) -> Result<u32, DecodeError> {
        let mut i = 0u32;
        while i < 9 {
            if self.u32(1)? == 0 {
                return Ok(i);
            }
            i += 1;
        }
        Ok(9)
    }
}

/// ALAC 解码器（`Decoder` 实现）。
pub struct AlacDecoder {
    reader: Option<Mp4FrameReader>,
    /// 规范 cookie。
    cfg: AlacConfig,
    /// 每声道当前帧样本（左对齐到 32 bit，`fill` 里交织）。
    out: [Vec<i32>; 2],
    /// 每声道残差缓冲。
    err: [Vec<i32>; 2],
    /// 每声道 `extra_bits` 尾数。
    extra: [Vec<u32>; 2],
    /// 当前帧内游标（样点）。
    cursor: usize,
    /// 当前帧样点数。
    frame_samples: usize,
    /// 当前帧首样点的绝对帧号（含 priming）。
    frame_start: u64,
    /// 待解帧的绝对帧号。
    stream_frame: u64,
    /// seek 落在帧内时要先跳过的样点数。
    skip: usize,
    /// 头部要丢弃的帧数（`elst.media_time`）。
    priming: u64,
    /// 输出总帧数（已扣 priming）。
    total: u64,
    /// 已交付帧数（输出域）。
    delivered: u64,
    state: DecoderState,
}

impl Default for AlacDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl AlacDecoder {
    /// 建空解码器（`Closed`）。
    pub fn new() -> Self {
        Self {
            reader: None,
            cfg: AlacConfig {
                frame_length: 0,
                bit_depth: 0,
                pb: 0,
                mb: 0,
                kb: 0,
                channels: 0,
                max_run: 0,
                max_frame_bytes: 0,
                avg_bit_rate: 0,
                sample_rate: 0,
            },
            out: [Vec::new(), Vec::new()],
            err: [Vec::new(), Vec::new()],
            extra: [Vec::new(), Vec::new()],
            cursor: 0,
            frame_samples: 0,
            frame_start: 0,
            stream_frame: 0,
            skip: 0,
            priming: 0,
            total: 0,
            delivered: 0,
            state: DecoderState::Closed,
        }
    }

    /// 解一帧：`data` 为整帧字节，结果落在 `out[ch][0..n]`，返回样点数。
    fn decode_frame(
        data: &[u8],
        cfg: &AlacConfig,
        out: &mut [Vec<i32>; 2],
        err: &mut [Vec<i32>; 2],
        extra: &mut [Vec<u32>; 2],
    ) -> Result<usize, DecodeError> {
        let bit_depth = u32::from(cfg.bit_depth);
        let mut bits = Bits::new(data);
        if bits.left() < 3 {
            return Err(DecodeError::InvalidData);
        }
        let element = bits.u32(3)?;
        let channels = match element {
            ELEM_SCE | ELEM_LFE => 1usize,
            ELEM_CPE => 2usize,
            ELEM_END => return Err(DecodeError::InvalidData),
            // 5.1 等多元素帧本轮不做。
            _ => return Err(DecodeError::Unsupported),
        };
        if channels != usize::from(cfg.channels) {
            return Err(DecodeError::Unsupported);
        }
        bits.skip(4)?; // 元素标签
        bits.skip(12)?; // 保留位

        let has_size = bits.u32(1)? != 0;
        let mut extra_bits = bits.u32(2)? << 3;
        let base = bit_depth + channels as u32 - 1;
        let bps = match base.checked_sub(extra_bits) {
            Some(b) if (1..=32).contains(&b) => b,
            _ => return Err(DecodeError::InvalidData),
        };
        let is_compressed = bits.u32(1)? == 0;
        let samples = if has_size {
            bits.u32(32)?
        } else {
            cfg.frame_length
        };
        let samples = samples as usize;
        if samples == 0 || samples as u32 > cfg.frame_length {
            return Err(DecodeError::InvalidData);
        }
        for ch in 0..channels {
            for slot in [
                out.get_mut(ch).ok_or(DecodeError::Internal)?,
                err.get_mut(ch).ok_or(DecodeError::Internal)?,
            ] {
                slot.clear();
                slot.resize(samples, 0);
            }
            let slot = extra.get_mut(ch).ok_or(DecodeError::Internal)?;
            slot.clear();
            slot.resize(samples, 0);
        }

        let mut decorr = (0u32, 0u32);
        if is_compressed {
            if cfg.kb == 0 {
                // 规范要求压缩帧的 rice 上限非零。
                return Err(DecodeError::Unsupported);
            }
            let shift = bits.u32(8)?;
            let weight = bits.u32(8)?;
            if channels == 2 && weight != 0 && shift > 31 {
                return Err(DecodeError::InvalidData);
            }
            decorr = (shift, weight);
            let mut coefs = [[0i16; MAX_COEFS]; 2];
            let mut order = [0usize; 2];
            let mut quant = [0u32; 2];
            let mut mult = [0u32; 2];
            for ch in 0..channels {
                bits.u32(4)?; // prediction_type：15 是"跑两遍"的特例，参考编码器不用
                let q = bits.u32(4)?;
                let m = bits.u32(3)?;
                let o = bits.u32(5)? as usize;
                if o >= cfg.frame_length as usize || q == 0 {
                    return Err(DecodeError::InvalidData);
                }
                if let Some(slot) = order.get_mut(ch) {
                    *slot = o;
                }
                if let Some(slot) = quant.get_mut(ch) {
                    *slot = q;
                }
                if let Some(slot) = mult.get_mut(ch) {
                    *slot = m;
                }
                // 系数按逆序写在位流里。
                let mut k = o;
                while k > 0 {
                    k -= 1;
                    let c = bits.i32(16)? as i16;
                    if let Some(row) = coefs.get_mut(ch).and_then(|r| r.get_mut(k)) {
                        *row = c;
                    }
                }
            }
            if extra_bits > 0 {
                for i in 0..samples {
                    for ch in 0..channels {
                        let v = bits.u32(extra_bits)?;
                        if let Some(slot) = extra.get_mut(ch).and_then(|x| x.get_mut(i)) {
                            *slot = v;
                        }
                    }
                }
            }
            for ch in 0..channels {
                let m = mult.get(ch).copied().unwrap_or(0);
                let history_mult = m.wrapping_mul(u32::from(cfg.pb)) / 4;
                if let Some(e) = err.get_mut(ch) {
                    rice::decompress(
                        &mut bits,
                        e,
                        bps,
                        u32::from(cfg.mb),
                        history_mult,
                        u32::from(cfg.kb),
                    )?;
                }
                let coef = coefs.get_mut(ch).ok_or(DecodeError::Internal)?;
                let o = order.get(ch).copied().unwrap_or(0);
                let q = quant.get(ch).copied().unwrap_or(1);
                let e = err.get(ch).ok_or(DecodeError::Internal)?;
                let dst = out.get_mut(ch).ok_or(DecodeError::Internal)?;
                lpc::predict(e, dst, bps, coef, o, q)?;
            }
        } else {
            // 裸帧按满位深存样本，规范里这一支不带尾数。
            extra_bits = 0;
            for i in 0..samples {
                for ch in 0..channels {
                    let v = bits.i32(bit_depth)?;
                    if let Some(slot) = out.get_mut(ch).and_then(|x| x.get_mut(i)) {
                        *slot = v;
                    }
                }
            }
        }

        if channels == 2 && decorr.1 != 0 {
            lpc::decorrelate(out, samples, decorr.0, decorr.1)?;
        }
        if extra_bits > 0 {
            lpc::append_extra_bits(out, extra, samples, extra_bits)?;
        }

        // 左对齐到 32 bit（与 FLAC 一致：16 bit → <<16，24 bit → <<8）。
        let shift = 32 - bit_depth;
        for ch in 0..channels {
            if let Some(row) = out.get_mut(ch) {
                for v in row.iter_mut() {
                    *v = v.wrapping_shl(shift);
                }
            }
        }

        // 末尾不足 3 bit 视作填充；够 3 bit 必须是 END 元素。
        if bits.left() >= 3 && bits.u32(3)? != ELEM_END {
            return Err(DecodeError::Unsupported);
        }
        Ok(samples)
    }

    /// 解下一帧；到末尾返回 `false`。
    fn load_frame(&mut self) -> Result<bool, DecodeError> {
        let Self {
            reader,
            cfg,
            out,
            err,
            extra,
            ..
        } = self;
        let reader = reader.as_mut().ok_or(DecodeError::Internal)?;
        let n = {
            let data = match reader.next_frame()? {
                Some(d) => d,
                None => return Ok(false),
            };
            Self::decode_frame(data, cfg, out, err, extra)?
        };
        self.frame_start = self.stream_frame;
        self.stream_frame = self.stream_frame.saturating_add(n as u64);
        self.frame_samples = n;
        self.cursor = self.skip.min(n);
        self.skip = 0;
        Ok(true)
    }

    /// 三路共用的读取。
    fn fill<T: CastFrom<PcmS32> + Copy>(&mut self, buf: &mut [T]) -> Result<usize, DecodeError> {
        let channels = usize::from(self.cfg.channels);
        if channels == 0 || channels > 2 {
            return Err(DecodeError::Internal);
        }
        let cap = buf.len() / channels;
        if cap == 0 {
            return Err(DecodeError::InvalidArg);
        }
        let end = self.priming.saturating_add(self.total);
        let mut done = 0usize;
        while done < cap {
            if self.cursor >= self.frame_samples {
                self.frame_samples = 0;
                self.cursor = 0;
                if !self.load_frame()? {
                    break;
                }
            }
            let mut abs = self.frame_start.saturating_add(self.cursor as u64);
            let mut avail = self.frame_samples.saturating_sub(self.cursor);
            if abs < self.priming {
                // 头部裁剪（`elst.media_time`）。
                let cut = (self.priming - abs).min(avail as u64) as usize;
                self.cursor += cut;
                avail -= cut;
                abs = self.frame_start.saturating_add(self.cursor as u64);
                if avail == 0 {
                    continue;
                }
            }
            if abs >= end {
                break;
            }
            let take = avail.min((end - abs) as usize).min(cap - done);
            for ch in 0..channels {
                let src = self
                    .out
                    .get(ch)
                    .and_then(|row| row.get(self.cursor..self.cursor + take))
                    .ok_or(DecodeError::Internal)?;
                for (k, s) in src.iter().enumerate() {
                    let idx = (done + k) * channels + ch;
                    *buf.get_mut(idx).ok_or(DecodeError::Internal)? = T::cast(PcmS32(*s));
                }
            }
            self.cursor += take;
            done += take;
        }
        self.delivered = self.delivered.saturating_add(done as u64);
        Ok(done * channels)
    }
}

impl Decoder for AlacDecoder {
    fn open(&mut self, source: Box<dyn AudioSource + Send>) -> Result<(), DecodeError> {
        self.close()?;
        let reader = Mp4FrameReader::open(source)?;
        let cfg = match reader.codec() {
            Mp4Codec::Alac(cfg) => cfg,
            Mp4Codec::AacLc(_) => return Err(DecodeError::Unsupported),
        };
        if !(1..=2).contains(&cfg.channels) {
            return Err(DecodeError::Unsupported);
        }
        if cfg.bit_depth != 16 && cfg.bit_depth != 24 {
            return Err(DecodeError::Unsupported);
        }
        if cfg.frame_length == 0 || cfg.frame_length > MAX_FRAME_SAMPLES {
            return Err(DecodeError::InvalidData);
        }
        self.priming = reader.priming_frames();
        self.total = reader.total_frames();
        self.cfg = cfg;
        self.stream_frame = 0;
        self.reader = Some(reader);
        self.state = DecoderState::Opened;
        Ok(())
    }

    fn read_i16(&mut self, buffer: &mut [i16]) -> Result<usize, DecodeError> {
        self.fill(buffer)
    }

    fn read_i32(&mut self, buffer: &mut [i32]) -> Result<usize, DecodeError> {
        self.fill(buffer)
    }

    fn read_f32(&mut self, buffer: &mut [f32]) -> Result<usize, DecodeError> {
        self.fill(buffer)
    }

    fn seek(&mut self, frame: u64) -> Result<u64, DecodeError> {
        let fl = u64::from(self.cfg.frame_length);
        if fl == 0 || self.reader.is_none() {
            return Err(DecodeError::NotOpen);
        }
        let target = frame.min(self.total);
        let abs = target.saturating_add(self.priming);
        let count = u64::from(self.reader.as_ref().map_or(0, Mp4FrameReader::sample_count));
        let sample = if count == 0 {
            0
        } else {
            (abs / fl).min(count - 1)
        };
        let reader = self.reader.as_mut().ok_or(DecodeError::Internal)?;
        reader.seek_sample(sample as u32)?;
        self.stream_frame = sample.saturating_mul(fl);
        self.skip = usize::try_from(abs.saturating_sub(self.stream_frame))
            .map_err(|_| DecodeError::LimitExceeded)?;
        self.frame_samples = 0;
        self.cursor = 0;
        self.delivered = target;
        Ok(target)
    }

    fn get_position(&self) -> u64 {
        self.delivered
    }

    fn get_total_frames(&self) -> Option<u64> {
        if self.state == DecoderState::Opened {
            Some(self.total)
        } else {
            None
        }
    }

    fn get_pcm_format(&self) -> PcmFormat {
        if self.state != DecoderState::Opened {
            return PcmFormat::EMPTY;
        }
        PcmFormat {
            sample_rate: self.cfg.sample_rate,
            channels: self.cfg.channels,
            bits_per_sample: self.cfg.bit_depth,
            valid_bits: self.cfg.bit_depth,
            sample_format: SampleFormat::Int,
            channel_mask: None,
        }
    }

    fn get_state(&self) -> DecoderState {
        self.state
    }

    fn close(&mut self) -> Result<(), DecodeError> {
        self.reader = None;
        for row in [&mut self.out, &mut self.err] {
            for v in row.iter_mut() {
                *v = Vec::new();
            }
        }
        for v in self.extra.iter_mut() {
            *v = Vec::new();
        }
        self.cursor = 0;
        self.frame_samples = 0;
        self.frame_start = 0;
        self.stream_frame = 0;
        self.skip = 0;
        self.priming = 0;
        self.total = 0;
        self.delivered = 0;
        self.state = DecoderState::Closed;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// 位写入器（MSB 在前），供合成帧用。
    struct Writer {
        bytes: Vec<u8>,
        bits: usize,
    }

    impl Writer {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                bits: 0,
            }
        }

        fn put(&mut self, v: u32, width: u32) {
            for i in (0..width).rev() {
                if self.bits.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                if (v >> i) & 1 == 1 {
                    let shift = 7 - (self.bits % 8);
                    if let Some(b) = self.bytes.last_mut() {
                        *b |= 1 << shift;
                    }
                }
                self.bits += 1;
            }
        }

        fn put_i(&mut self, v: i32, width: u32) {
            self.put((v as u32) & ((1u32 << width) - 1), width);
        }

        fn finish(self) -> Vec<u8> {
            self.bytes
        }
    }

    /// 一帧解码要用的三组缓冲。
    struct Bufs {
        out: [Vec<i32>; 2],
        err: [Vec<i32>; 2],
        extra: [Vec<u32>; 2],
    }

    impl Bufs {
        fn new() -> Self {
            Self {
                out: [Vec::new(), Vec::new()],
                err: [Vec::new(), Vec::new()],
                extra: [Vec::new(), Vec::new()],
            }
        }
    }

    fn cfg(channels: u8, bit_depth: u8) -> AlacConfig {
        AlacConfig {
            frame_length: 4096,
            bit_depth,
            pb: 40,
            mb: 10,
            kb: 14,
            channels,
            max_run: 255,
            max_frame_bytes: 16_384,
            avg_bit_rate: 0,
            sample_rate: 44_100,
        }
    }

    /// 裸帧头：`has_size = 1`、`extra = 0`、`is_compressed` 位取反。
    fn put_head(w: &mut Writer, element: u32, samples: u32, compressed_bit: u32) {
        w.put(element, 3);
        w.put(0, 4);
        w.put(0, 12);
        w.put(1, 1);
        w.put(0, 2);
        w.put(compressed_bit, 1);
        w.put(samples, 32);
    }

    #[test]
    fn uncompressed_mono_left_aligns() {
        let values: [i32; 4] = [1, -2, 16_384, -16_384];
        let mut w = Writer::new();
        put_head(&mut w, ELEM_SCE, 4, 1);
        for v in values {
            w.put_i(v, 16);
        }
        w.put(ELEM_END, 3);
        let data = w.finish();

        let mut b = Bufs::new();
        let got =
            AlacDecoder::decode_frame(&data, &cfg(1, 16), &mut b.out, &mut b.err, &mut b.extra);
        assert_eq!(got, Ok(4));
        let want: Vec<i32> = values.iter().map(|v| v << 16).collect();
        assert_eq!(b.out.first(), Some(&want));
    }

    #[test]
    fn uncompressed_stereo_deinterleaves() {
        let mut w = Writer::new();
        put_head(&mut w, ELEM_CPE, 3, 1);
        for (l, r) in [(7i32, -7i32), (0, 100), (-32_768, 32_767)] {
            w.put_i(l, 16);
            w.put_i(r, 16);
        }
        w.put(ELEM_END, 3);
        let data = w.finish();

        let mut b = Bufs::new();
        let got =
            AlacDecoder::decode_frame(&data, &cfg(2, 16), &mut b.out, &mut b.err, &mut b.extra);
        assert_eq!(got, Ok(3));
        assert_eq!(b.out.first(), Some(&vec![7 << 16, 0, -32_768 << 16]));
        assert_eq!(b.out.get(1), Some(&vec![-7 << 16, 100 << 16, 32_767 << 16]));
    }

    #[test]
    fn rejects_element_channel_mismatch() {
        let mut w = Writer::new();
        put_head(&mut w, ELEM_CPE, 2, 1);
        for _ in 0..4 {
            w.put_i(0, 16);
        }
        w.put(ELEM_END, 3);
        let data = w.finish();
        let mut b = Bufs::new();
        let got =
            AlacDecoder::decode_frame(&data, &cfg(1, 16), &mut b.out, &mut b.err, &mut b.extra);
        assert_eq!(got, Err(DecodeError::Unsupported));
    }

    #[test]
    fn rejects_end_first() {
        let mut w = Writer::new();
        w.put(ELEM_END, 3);
        let data = w.finish();
        let mut b = Bufs::new();
        let got =
            AlacDecoder::decode_frame(&data, &cfg(2, 16), &mut b.out, &mut b.err, &mut b.extra);
        assert_eq!(got, Err(DecodeError::InvalidData));
    }

    #[test]
    fn rejects_compressed_with_rice_limit_zero() {
        let mut w = Writer::new();
        put_head(&mut w, ELEM_CPE, 2, 0);
        w.put(0, 8);
        w.put(0, 8);
        let data = w.finish();
        let mut c = cfg(2, 16);
        c.kb = 0;
        let mut b = Bufs::new();
        let got = AlacDecoder::decode_frame(&data, &c, &mut b.out, &mut b.err, &mut b.extra);
        assert_eq!(got, Err(DecodeError::Unsupported));
    }
}
