//! WAV 解码（07 第二编）。
//!
//! 支持 PCM 8/16/24/32、IEEE float 32/64、EXTENSIBLE；明确拒绝 RF64/BW64/RIFX、
//! A-law/µ-law、ADPCM、MP3-in-WAV（C-14）。

use alloc::boxed::Box;

use crate::bitstream::BlockBuffer;
use crate::convert::{CastFrom, PcmF32, PcmF64, PcmS16, PcmS24, PcmS32, PcmU8, RawSample};
use crate::decoders::Decoder;
use crate::error::DecodeError;
use crate::format::{DecoderState, PcmFormat, SampleFormat};
use crate::source::{AudioSource, SeekFrom};

/// 预读缓冲 32KB（02 3.3）。
const BUF_CAP: usize = 32 * 1024;
/// `fmt ` 块最大可接受字节数；WAVEFORMATEXTENSIBLE 为 40。
const FMT_MAX: usize = 64;
/// chunk 数量上限（T10：循环必须有迭代上限）。
const MAX_CHUNKS: u32 = 4096;

/// 容器存储类型。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    U8,
    S16,
    S24,
    S32,
    F32,
    F64,
}

/// `fmt ` 块的解析结果（内部形态，不是对外 `PcmFormat`）。
struct WavFmt {
    channels: u8,
    sample_rate: u32,
    block_align: u16,
    bits: u8,
    valid_bits: u8,
    channel_mask: Option<u32>,
    kind: Kind,
    sample_format: SampleFormat,
}

/// WAV 解码器。
pub struct WavDecoder {
    state: DecoderState,
    src: Option<Box<dyn AudioSource + Send>>,
    fmt: PcmFormat,
    kind: Kind,
    block_align: usize,
    data_offset: u64,
    data_len: Option<u64>,
    pos: u64,
    buf: Option<BlockBuffer>,
}

impl Default for WavDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl WavDecoder {
    /// 构造空解码器（`Closed` 状态）。
    pub fn new() -> Self {
        Self {
            state: DecoderState::Closed,
            src: None,
            fmt: PcmFormat::EMPTY,
            kind: Kind::S16,
            block_align: 1,
            data_offset: 0,
            data_len: None,
            pos: 0,
            buf: None,
        }
    }

    fn reset_all(&mut self) {
        self.state = DecoderState::Closed;
        self.src = None;
        self.fmt = PcmFormat::EMPTY;
        self.kind = Kind::S16;
        self.block_align = 1;
        self.data_offset = 0;
        self.data_len = None;
        self.pos = 0;
        self.buf = None;
    }

    /// 解析头并把结果写入 `self`；失败由调用方负责回滚状态。
    fn parse_open(&mut self, src: &mut dyn AudioSource) -> Result<(), DecodeError> {
        let mut riff = [0u8; 12];
        read_exact(src, &mut riff)?;

        match riff.get(0..4) {
            Some(b"RIFF") => {}
            // RF64/BW64/RIFX 检出即拒绝，不得当成 RIFF 继续（C-14）。
            Some(b"RF64") | Some(b"BW64") | Some(b"RIFX") => return Err(DecodeError::Unsupported),
            _ => return Err(DecodeError::Unsupported),
        }
        if riff.get(8..12) != Some(b"WAVE") {
            return Err(DecodeError::InvalidData);
        }

        let file_len = src.len_hint();
        let mut parsed_fmt: Option<WavFmt> = None;
        let mut data: Option<(u64, u64)> = None;
        let mut chunks: u32 = 0;

        loop {
            if chunks >= MAX_CHUNKS {
                return Err(DecodeError::LimitExceeded);
            }
            chunks += 1;

            let mut head = [0u8; 8];
            read_exact(src, &mut head)?;
            let id = head.get(0..4).ok_or(DecodeError::Internal)?;
            let size = u32::from_le_bytes([
                *head.get(4).ok_or(DecodeError::Internal)?,
                *head.get(5).ok_or(DecodeError::Internal)?,
                *head.get(6).ok_or(DecodeError::Internal)?,
                *head.get(7).ok_or(DecodeError::Internal)?,
            ]);
            let size64 = u64::from(size);

            // T17：size 不得超过实际剩余字节。
            if let Some(total) = file_len {
                let here = src.position();
                let remaining = total.saturating_sub(here);
                if size64 > remaining {
                    return Err(DecodeError::InvalidData);
                }
            }
            let padded = size64.saturating_add(size64 & 1);

            if id == b"fmt " {
                if size == 0 || size as usize > FMT_MAX {
                    return Err(DecodeError::LimitExceeded);
                }
                let mut raw = [0u8; FMT_MAX];
                let want = size as usize;
                let slice = raw.get_mut(..want).ok_or(DecodeError::Internal)?;
                read_exact(src, slice)?;
                if padded > size64 {
                    skip(src, 1)?;
                }
                parsed_fmt = Some(parse_fmt(slice)?);
                if data.is_some() {
                    break;
                }
                continue;
            }

            if id == b"data" {
                // 流式源拿不到可靠长度，长度按"未知"处理（07 2.2 第 6 步）。
                let off = src.position();
                data = Some((off, size64));
                if parsed_fmt.is_some() {
                    break;
                }
                // data 先于 fmt：只有可 seek 才能回读，否则明确拒绝。
                if !src.is_seekable() {
                    return Err(DecodeError::Unsupported);
                }
                skip(src, padded)?;
                continue;
            }

            skip(src, padded)?;
        }

        let fmt = parsed_fmt.ok_or(DecodeError::InvalidData)?;
        let (data_offset, data_size) = data.ok_or(DecodeError::InvalidData)?;

        if fmt.channels == 0 || fmt.block_align == 0 {
            return Err(DecodeError::InvalidData);
        }
        let expect_align = usize::from(fmt.channels)
            .checked_mul(usize::from(fmt.bits).div_ceil(8))
            .ok_or(DecodeError::LimitExceeded)?;
        if expect_align != usize::from(fmt.block_align) {
            return Err(DecodeError::InvalidData);
        }

        let buffer = BlockBuffer::new(BUF_CAP).map_err(DecodeError::from_source)?;

        self.fmt = PcmFormat {
            sample_rate: fmt.sample_rate,
            channels: fmt.channels,
            bits_per_sample: fmt.bits,
            valid_bits: fmt.valid_bits,
            sample_format: fmt.sample_format,
            channel_mask: fmt.channel_mask,
        };
        self.kind = fmt.kind;
        self.block_align = usize::from(fmt.block_align);
        self.data_offset = data_offset;
        self.data_len = if src.is_seekable() {
            let len = data_size.min(
                src.len_hint()
                    .unwrap_or(data_size)
                    .saturating_sub(data_offset),
            );
            Some(len)
        } else {
            None
        };
        self.pos = 0;
        self.buf = Some(buffer);

        // 回到 data 起点；data 先于 fmt 的情形已在前文跳读过。
        if src.is_seekable() {
            src.seek(SeekFrom::Start(data_offset))
                .map_err(DecodeError::from_source)?;
        } else if src.position() != data_offset {
            // 流式源无法回读；只有当游标恰好停在 data 起点时才能继续。
            return Err(DecodeError::Unsupported);
        }
        Ok(())
    }

    /// 三路共用的一次解码循环：`S` 为源样本类型，`T` 为载体类型。
    fn fill<T, S>(&mut self, out: &mut [T]) -> Result<usize, DecodeError>
    where
        T: CastFrom<S> + Copy,
        S: RawSample,
    {
        let channels = usize::from(self.fmt.channels);
        let block = self.block_align;
        if channels == 0 || block == 0 {
            return Err(DecodeError::Internal);
        }
        if S::BYTES.checked_mul(channels) != Some(block) {
            return Err(DecodeError::Internal);
        }
        let cap_frames = out.len() / channels;
        if cap_frames == 0 {
            // 容量不足一帧：不写任何字节（02 4.3）。
            return Err(DecodeError::InvalidArg);
        }

        // 已知总长时按剩余帧数截断，避免多读一次。
        let remaining = match self.data_len {
            Some(len) => {
                let consumed = self.pos.saturating_mul(block as u64);
                len.saturating_sub(consumed) / block as u64
            }
            None => u64::MAX,
        };
        let want = usize::try_from((cap_frames as u64).min(remaining))
            .map_err(|_| DecodeError::Internal)?;
        if want == 0 {
            return Ok(0);
        }

        let mut frames = 0usize;
        {
            let buf = self.buf.as_mut().ok_or(DecodeError::Internal)?;
            let src = self.src.as_mut().ok_or(DecodeError::Internal)?;
            for slot in out.chunks_exact_mut(channels).take(want) {
                if buf.ensure(&mut **src, block)? < block {
                    break;
                }
                let chunk = buf.take(block).ok_or(DecodeError::Internal)?;
                for (idx, cell) in slot.iter_mut().enumerate() {
                    let off = idx.checked_mul(S::BYTES).ok_or(DecodeError::Internal)?;
                    let bytes = chunk
                        .get(off..)
                        .and_then(|rest| rest.get(..S::BYTES))
                        .ok_or(DecodeError::InvalidData)?;
                    let sample = S::parse(bytes).ok_or(DecodeError::InvalidData)?;
                    *cell = T::cast(sample);
                }
                frames += 1;
            }
        }
        self.pos = self.pos.saturating_add(frames as u64);
        Ok(frames * channels)
    }

    fn ensure_open(&self) -> Result<(), DecodeError> {
        match self.state {
            DecoderState::Opened => Ok(()),
            DecoderState::Poisoned => Err(DecodeError::Internal),
            DecoderState::Closed => Err(DecodeError::NotOpen),
        }
    }
}

impl Decoder for WavDecoder {
    fn open(&mut self, source: Box<dyn AudioSource + Send>) -> Result<(), DecodeError> {
        match self.state {
            DecoderState::Opened => return Err(DecodeError::InvalidArg),
            DecoderState::Poisoned => return Err(DecodeError::Internal),
            DecoderState::Closed => {}
        }
        let mut src = source;
        match self.parse_open(src.as_mut()) {
            Ok(()) => {
                self.src = Some(src);
                self.state = DecoderState::Opened;
                Ok(())
            }
            Err(err) => {
                // 失败后必须回到 Closed 且内存已释放（02 4.1）。
                self.reset_all();
                Err(err)
            }
        }
    }

    fn read_i16(&mut self, buffer: &mut [i16]) -> Result<usize, DecodeError> {
        self.ensure_open()?;
        match self.kind {
            Kind::U8 => self.fill::<i16, PcmU8>(buffer),
            Kind::S16 => self.fill::<i16, PcmS16>(buffer),
            Kind::S24 => self.fill::<i16, PcmS24>(buffer),
            Kind::S32 => self.fill::<i16, PcmS32>(buffer),
            Kind::F32 => self.fill::<i16, PcmF32>(buffer),
            Kind::F64 => self.fill::<i16, PcmF64>(buffer),
        }
    }

    fn read_i32(&mut self, buffer: &mut [i32]) -> Result<usize, DecodeError> {
        self.ensure_open()?;
        match self.kind {
            Kind::U8 => self.fill::<i32, PcmU8>(buffer),
            Kind::S16 => self.fill::<i32, PcmS16>(buffer),
            Kind::S24 => self.fill::<i32, PcmS24>(buffer),
            Kind::S32 => self.fill::<i32, PcmS32>(buffer),
            Kind::F32 => self.fill::<i32, PcmF32>(buffer),
            Kind::F64 => self.fill::<i32, PcmF64>(buffer),
        }
    }

    fn read_f32(&mut self, buffer: &mut [f32]) -> Result<usize, DecodeError> {
        self.ensure_open()?;
        match self.kind {
            Kind::U8 => self.fill::<f32, PcmU8>(buffer),
            Kind::S16 => self.fill::<f32, PcmS16>(buffer),
            Kind::S24 => self.fill::<f32, PcmS24>(buffer),
            Kind::S32 => self.fill::<f32, PcmS32>(buffer),
            Kind::F32 => self.fill::<f32, PcmF32>(buffer),
            Kind::F64 => self.fill::<f32, PcmF64>(buffer),
        }
    }

    fn seek(&mut self, frame: u64) -> Result<u64, DecodeError> {
        self.ensure_open()?;
        let block = self.block_align as u64;
        let (total, seekable) = {
            let src = self.src.as_ref().ok_or(DecodeError::Internal)?;
            (self.data_len.map(|len| len / block), src.is_seekable())
        };
        if !seekable {
            return Err(DecodeError::Unsupported);
        }
        // 超过末尾钳到末尾，不报错（便于"拖到末尾"，02 4.4）。
        let target = match total {
            Some(t) => frame.min(t),
            None => frame,
        };
        let offset = target.checked_mul(block).ok_or(DecodeError::InvalidArg)?;
        let abs = self
            .data_offset
            .checked_add(offset)
            .ok_or(DecodeError::InvalidArg)?;
        let src = self.src.as_mut().ok_or(DecodeError::Internal)?;
        src.seek(SeekFrom::Start(abs))
            .map_err(DecodeError::from_source)?;
        // seek 必须清空全部残留缓冲（T3）。
        if let Some(buf) = self.buf.as_mut() {
            buf.reset();
        }
        self.pos = target;
        Ok(target)
    }

    fn get_position(&self) -> u64 {
        self.pos
    }

    fn get_total_frames(&self) -> Option<u64> {
        self.data_len.map(|len| len / self.block_align as u64)
    }

    fn get_pcm_format(&self) -> PcmFormat {
        self.fmt
    }

    fn get_state(&self) -> DecoderState {
        self.state
    }

    fn close(&mut self) -> Result<(), DecodeError> {
        self.reset_all();
        Ok(())
    }
}

/// 读满 `buf`；不足即视为码流截断。
fn read_exact(src: &mut dyn AudioSource, buf: &mut [u8]) -> Result<(), DecodeError> {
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
fn skip(src: &mut dyn AudioSource, n: u64) -> Result<(), DecodeError> {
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

fn u16_at(bytes: &[u8], off: usize) -> Option<u16> {
    let end = off.checked_add(2)?;
    let s = bytes.get(off..end)?;
    Some(u16::from_le_bytes([*s.first()?, *s.get(1)?]))
}

fn u32_at(bytes: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    let s = bytes.get(off..end)?;
    Some(u32::from_le_bytes([
        *s.first()?,
        *s.get(1)?,
        *s.get(2)?,
        *s.get(3)?,
    ]))
}

/// KSDATAFORMAT_SUBTYPE_PCM。
const GUID_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];
/// KSDATAFORMAT_SUBTYPE_IEEE_FLOAT。
const GUID_FLOAT: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// 解析 WAVEFORMATEX / WAVEFORMATEXTENSIBLE。
fn parse_fmt(bytes: &[u8]) -> Result<WavFmt, DecodeError> {
    let tag = u16_at(bytes, 0).ok_or(DecodeError::InvalidData)?;
    let channels = u16_at(bytes, 2).ok_or(DecodeError::InvalidData)?;
    let sample_rate = u32_at(bytes, 4).ok_or(DecodeError::InvalidData)?;
    let block_align = u16_at(bytes, 12).ok_or(DecodeError::InvalidData)?;
    let bits = u16_at(bytes, 14).ok_or(DecodeError::InvalidData)?;
    let cb_size = u16_at(bytes, 16).unwrap_or(0);

    if !(1..=8).contains(&channels) {
        return Err(DecodeError::Unsupported);
    }
    if sample_rate == 0 {
        return Err(DecodeError::InvalidData);
    }
    if !matches!(bits, 8 | 16 | 24 | 32 | 64) {
        return Err(DecodeError::Unsupported);
    }
    let bits = bits as u8;

    let mut valid_bits = bits;
    let mut channel_mask = None;
    let sample_format;

    match tag {
        1 => {
            // 64-bit 定点 PCM 不在 1.0 范围。
            if bits == 64 {
                return Err(DecodeError::Unsupported);
            }
            sample_format = SampleFormat::Int;
        }
        3 => {
            if !matches!(bits, 32 | 64) {
                return Err(DecodeError::Unsupported);
            }
            sample_format = SampleFormat::Float;
        }
        0xFFFE => {
            // EXTENSIBLE：必须有 cbSize>=22 才能读到有效位深与 GUID（T15）。
            if cb_size < 22 || bytes.len() < 40 {
                return Err(DecodeError::InvalidData);
            }
            let vb = u16_at(bytes, 18).ok_or(DecodeError::InvalidData)?;
            let mask = u32_at(bytes, 20).ok_or(DecodeError::InvalidData)?;
            let guid = bytes.get(24..40).ok_or(DecodeError::InvalidData)?;
            if vb == 0 || u32::from(vb) > u32::from(bits) {
                return Err(DecodeError::InvalidData);
            }
            valid_bits = vb as u8;
            channel_mask = Some(mask);
            if guid == GUID_PCM {
                if bits == 64 {
                    return Err(DecodeError::Unsupported);
                }
                sample_format = SampleFormat::Int;
            } else if guid == GUID_FLOAT {
                if !matches!(bits, 32 | 64) {
                    return Err(DecodeError::Unsupported);
                }
                // 浮点源的"有效位深"概念无意义，要求与容器一致。
                if valid_bits != bits {
                    return Err(DecodeError::Unsupported);
                }
                sample_format = SampleFormat::Float;
            } else {
                return Err(DecodeError::Unsupported);
            }
        }
        // A-law/µ-law/ADPCM/MP3-in-WAV 等一律能力外（C-14）。
        _ => return Err(DecodeError::Unsupported),
    }

    let kind = match (sample_format, bits) {
        (SampleFormat::Int, 8) => Kind::U8,
        (SampleFormat::Int, 16) => Kind::S16,
        (SampleFormat::Int, 24) => Kind::S24,
        (SampleFormat::Int, 32) => Kind::S32,
        (SampleFormat::Float, 32) => Kind::F32,
        (SampleFormat::Float, 64) => Kind::F64,
        _ => return Err(DecodeError::Unsupported),
    };

    Ok(WavFmt {
        channels: channels as u8,
        sample_rate,
        block_align,
        bits,
        valid_bits,
        channel_mask,
        kind,
        sample_format,
    })
}
