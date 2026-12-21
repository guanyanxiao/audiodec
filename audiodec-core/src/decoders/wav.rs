//! WAV 解码（07 第二编）。
//!
//! 支持 PCM 8/16/24/32、IEEE float 32/64、EXTENSIBLE、A-law/µ-law（G.711，09 C-43）、
//! MS ADPCM（tag 0x0002）与 IMA ADPCM（tag 0x0011）4-bit（单声道/立体声）；
//! 拒绝 MP3-in-WAV 与其余 ADPCM 变体（C-14）。

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::bitstream::BlockBuffer;
use crate::convert::{
    BigEndian, CastFrom, PcmALaw, PcmF32, PcmF64, PcmMuLaw, PcmS16, PcmS24, PcmS32, PcmU8,
    RawSample,
};
use crate::decoders::{read_exact, skip, Decoder};
use crate::error::DecodeError;
use crate::format::{DecoderState, PcmFormat, SampleFormat};
use crate::source::{AudioSource, SeekFrom};

/// 预读缓冲 32KB（02 3.3）。
const BUF_CAP: usize = 32 * 1024;
/// `fmt ` 块最大可接受字节数；WAVEFORMATEXTENSIBLE 为 40。
const FMT_MAX: usize = 64;
/// chunk 数量上限（T10：循环必须有迭代上限）。
const MAX_CHUNKS: u32 = 4096;
/// `ds64` 块最大可接受字节数：28 字节头 + 8 个 12 字节表项（C-45）。
const DS64_MAX: usize = 28 + 8 * 12;
/// `ds64` 长度表的表项数上限（超出即拒，不无限读）。
const DS64_MAX_ENTRIES: u32 = 8;
/// WAVE_FORMAT_ADPCM（MS ADPCM，4-bit）。
const TAG_MS_ADPCM: u16 = 0x0002;
/// WAVE_FORMAT_IMA_ADPCM（IMA ADPCM，4-bit）。
const TAG_IMA_ADPCM: u16 = 0x0011;

/// ADPCM 变体（均为 4-bit、16-bit 线性输出）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Adpcm {
    Ms,
    Ima,
}

/// IMA ADPCM 4-bit 步长表（89 项，09 C-53）。
const IMA_STEP: [i16; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
/// IMA ADPCM 4-bit 步长索引增量表。
const IMA_INDEX: [i8; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
/// MS ADPCM 差分量化步长自适应表。
const MS_ADAPT: [i32; 16] = [
    230, 230, 230, 230, 307, 409, 512, 614, 768, 614, 512, 409, 307, 230, 230, 230,
];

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
    /// ADPCM 变体；PCM/G.711 为 `None`。
    adpcm: Option<Adpcm>,
    /// `wSamplesPerBlock`；仅 ADPCM 使用。
    samples_per_block: u16,
    /// MS ADPCM 系数表（`fmt ` 尾部 `wNumCoef` 对 `(coeff1, coeff2)`）。
    coeffs: Vec<(i16, i16)>,
}

/// 容器存储类型。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    U8,
    S16,
    S24,
    S32,
    F32,
    F64,
    /// G.711 A-law：1 字节压缩码 → 16-bit 线性。
    ALaw,
    /// G.711 µ-law：1 字节压缩码 → 16-bit 线性。
    MuLaw,
    /// MS ADPCM 4-bit。
    MsAdpcm,
    /// IMA ADPCM 4-bit。
    ImaAdpcm,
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
    /// RIFX：块头与采样一律大端（C-44）。
    big_endian: bool,
    pos: u64,
    buf: Option<BlockBuffer>,
    /// ADPCM 变体；PCM/G.711 为 `None`，走 `fill<T, S>` 零拷贝路径。
    adpcm: Option<Adpcm>,
    /// ADPCM 每块输出帧数（`wSamplesPerBlock`）。
    samples_per_block: usize,
    /// MS ADPCM 系数表。
    coeffs: Vec<(i16, i16)>,
    /// 当前 ADPCM 块解码出的交错 i16 PCM。
    pcm_block: Vec<i16>,
    /// 当前块内已消费帧数。
    pcm_index: usize,
    /// 当前块内已解码帧数（0 表示需要加载下一块）。
    pcm_frames: usize,
    /// seek 后首块需要跳过的块内帧数。
    adpcm_skip: usize,
    /// 总输出帧数（ADPCM 为 fact/块估算，PCM 为 data_len/block_align）。
    total_frames: Option<u64>,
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
            big_endian: false,
            pos: 0,
            buf: None,
            adpcm: None,
            samples_per_block: 0,
            coeffs: Vec::new(),
            pcm_block: Vec::new(),
            pcm_index: 0,
            pcm_frames: 0,
            adpcm_skip: 0,
            total_frames: None,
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
        self.big_endian = false;
        self.pos = 0;
        self.buf = None;
        self.adpcm = None;
        self.samples_per_block = 0;
        self.coeffs = Vec::new();
        self.pcm_block = Vec::new();
        self.pcm_index = 0;
        self.pcm_frames = 0;
        self.adpcm_skip = 0;
        self.total_frames = None;
    }

    /// 解析头并把结果写入 `self`；失败由调用方负责回滚状态。
    fn parse_open(&mut self, src: &mut dyn AudioSource) -> Result<(), DecodeError> {
        let mut riff = [0u8; 12];
        read_exact(src, &mut riff)?;

        let mut big_endian = false;
        let mut rf64 = false;
        match riff.get(0..4) {
            Some(b"RIFF") => {}
            // RIFX 是同一套 WAVE 结构的大端变体（C-44）。
            Some(b"RIFX") => big_endian = true,
            // RF64/BW64 超 4GB：真实长度在 `ds64` 块里（C-45）。
            Some(b"RF64") | Some(b"BW64") => rf64 = true,
            _ => return Err(DecodeError::Unsupported),
        }
        if riff.get(8..12) != Some(b"WAVE") {
            return Err(DecodeError::InvalidData);
        }

        let file_len = src.len_hint();
        let mut parsed_fmt: Option<WavFmt> = None;
        let mut data: Option<(u64, u64)> = None;
        // RF64：`ds64` 给出的真实 data 字节数（C-45）。
        let mut ds64_data: Option<u64> = None;
        // `fact` 块的 dwSampleLength（每声道样本数）；ADPCM 用它裁掉块尾填充。
        let mut fact_frames: Option<u32> = None;
        let mut chunks: u32 = 0;

        loop {
            if chunks >= MAX_CHUNKS {
                return Err(DecodeError::LimitExceeded);
            }
            chunks += 1;

            let mut head = [0u8; 8];
            read_exact(src, &mut head)?;
            let id = head.get(0..4).ok_or(DecodeError::Internal)?;
            let size = u32_ord(&head, 4, big_endian).ok_or(DecodeError::Internal)?;
            let size64 = u64::from(size);

            // T17：size 不得超过实际剩余字节。`data` 块例外（09 C-36）：流式录音
            // 常写 0xFFFFFFFF 或超出文件，按"到文件尾"钳制，与 ffmpeg/libsndfile 一致。
            if id != b"data" {
                if let Some(total) = file_len {
                    let here = src.position();
                    let remaining = total.saturating_sub(here);
                    if size64 > remaining {
                        return Err(DecodeError::InvalidData);
                    }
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
                parsed_fmt = Some(parse_fmt(slice, big_endian)?);
                if data.is_some() {
                    break;
                }
                continue;
            }

            if id == b"fact" {
                // dwSampleLength 为 32-bit；允许 4–64 字节（部分写入器带额外 0）。
                if !(4..=64).contains(&size64) {
                    return Err(if size64 < 4 {
                        DecodeError::InvalidData
                    } else {
                        DecodeError::LimitExceeded
                    });
                }
                let mut raw = [0u8; 64];
                let want = size64 as usize;
                let slice = raw.get_mut(..want).ok_or(DecodeError::Internal)?;
                read_exact(src, slice)?;
                if padded > size64 {
                    skip(src, 1)?;
                }
                fact_frames = u32_ord(slice, 0, big_endian);
                continue;
            }

            if id == b"ds64" {
                // RF64 的 64 位长度表：riffSize(8) dataSize(8) sampleCount(8) tableLen(4) + 表项（C-45）。
                if !rf64 || size64 < 28 {
                    return Err(DecodeError::InvalidData);
                }
                if size64 > DS64_MAX as u64 {
                    return Err(DecodeError::LimitExceeded);
                }
                let mut raw = [0u8; DS64_MAX];
                let want = size64 as usize;
                let slice = raw.get_mut(..want).ok_or(DecodeError::Internal)?;
                read_exact(src, slice)?;
                let table_len = u32_ord(slice, 24, big_endian).ok_or(DecodeError::InvalidData)?;
                if table_len > DS64_MAX_ENTRIES {
                    return Err(DecodeError::LimitExceeded);
                }
                ds64_data = Some(u64_ord(slice, 8, big_endian).ok_or(DecodeError::InvalidData)?);
                if padded > size64 {
                    skip(src, 1)?;
                }
                continue;
            }

            if id == b"data" {
                // 流式源拿不到可靠长度，长度按"未知"处理（07 2.2 第 6 步）。
                // RF64 把 `data` 的 32 位长度写成 0xFFFFFFFF，真实值在 `ds64`。
                let off = src.position();
                let len = if rf64 && size == u32::MAX {
                    ds64_data.unwrap_or(size64)
                } else {
                    size64
                };
                data = Some((off, len));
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

        let mut fmt = parsed_fmt.ok_or(DecodeError::InvalidData)?;
        let (data_offset, data_size) = data.ok_or(DecodeError::InvalidData)?;

        if fmt.channels == 0 || fmt.block_align == 0 {
            return Err(DecodeError::InvalidData);
        }
        let channels = usize::from(fmt.channels);
        let block_align = usize::from(fmt.block_align);
        if let Some(adpcm) = fmt.adpcm {
            // RIFX 的 ADPCM 头字节序无真实样本可对拍，明确拒绝。
            if big_endian {
                return Err(DecodeError::Unsupported);
            }
            if block_align > BUF_CAP {
                return Err(DecodeError::LimitExceeded);
            }
            let expected =
                adpcm_block_frames(adpcm, channels, block_align).ok_or(DecodeError::InvalidData)?;
            if usize::from(fmt.samples_per_block) != expected {
                return Err(DecodeError::InvalidData);
            }
        } else {
            let expect_align = channels
                .checked_mul(usize::from(fmt.bits).div_ceil(8))
                .ok_or(DecodeError::LimitExceeded)?;
            if expect_align != block_align {
                return Err(DecodeError::InvalidData);
            }
        }

        let buffer = BlockBuffer::new(BUF_CAP).map_err(DecodeError::from_source)?;

        let data_len = if src.is_seekable() {
            let len = data_size.min(
                src.len_hint()
                    .unwrap_or(data_size)
                    .saturating_sub(data_offset),
            );
            Some(len)
        } else {
            None
        };

        let total_frames = if let Some(adpcm) = fmt.adpcm {
            let spb = u64::from(fmt.samples_per_block);
            let computed = data_len.map(|len| {
                let full = len / block_align as u64;
                let rem = (len % block_align as u64) as usize;
                full.saturating_mul(spb)
                    .saturating_add(adpcm_partial_frames(adpcm, channels, block_align, rem) as u64)
            });
            match fact_frames {
                Some(n) => {
                    let n64 = u64::from(n);
                    if let Some(cap) = computed {
                        if n64 > cap {
                            return Err(DecodeError::InvalidData);
                        }
                    }
                    Some(n64)
                }
                None => computed,
            }
        } else {
            data_len.map(|len| len / block_align as u64)
        };

        let mut pcm_block = Vec::new();
        if fmt.adpcm.is_some() {
            let cap_samples = usize::from(fmt.samples_per_block)
                .checked_mul(channels)
                .ok_or(DecodeError::LimitExceeded)?;
            pcm_block
                .try_reserve_exact(cap_samples)
                .map_err(|_| DecodeError::OutOfMemory)?;
            pcm_block.resize(cap_samples, 0);
        }

        // G.711 是"8-bit 存储、16-bit 线性"；ADPCM 是"4-bit 压缩、16-bit 线性"：
        // 对外位深按解码后的口径报 16（C-43 / C-53）。
        let linear16 = matches!(
            fmt.kind,
            Kind::ALaw | Kind::MuLaw | Kind::MsAdpcm | Kind::ImaAdpcm
        );
        let report_bits = if linear16 { 16 } else { fmt.bits };
        let report_valid = if linear16 { 16 } else { fmt.valid_bits };

        self.fmt = PcmFormat {
            sample_rate: fmt.sample_rate,
            channels: fmt.channels,
            bits_per_sample: report_bits,
            valid_bits: report_valid,
            sample_format: fmt.sample_format,
            channel_mask: fmt.channel_mask,
        };
        self.kind = fmt.kind;
        self.big_endian = big_endian;
        self.block_align = block_align;
        self.data_offset = data_offset;
        self.data_len = data_len;
        self.pos = 0;
        self.buf = Some(buffer);
        self.adpcm = fmt.adpcm;
        self.samples_per_block = usize::from(fmt.samples_per_block);
        self.coeffs = core::mem::take(&mut fmt.coeffs);
        self.pcm_block = pcm_block;
        self.pcm_index = 0;
        self.pcm_frames = 0;
        self.adpcm_skip = 0;
        self.total_frames = total_frames;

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

    /// ADPCM 路径：按块解码为 16-bit 线性，再按请求格式转换输出。
    fn fill_adpcm<T>(&mut self, out: &mut [T]) -> Result<usize, DecodeError>
    where
        T: CastFrom<PcmS16> + Copy,
    {
        let channels = usize::from(self.fmt.channels);
        if channels == 0 || self.adpcm.is_none() {
            return Err(DecodeError::Internal);
        }
        let cap_frames = out.len() / channels;
        if cap_frames == 0 {
            return Err(DecodeError::InvalidArg);
        }
        let remaining = self
            .total_frames
            .map_or(u64::MAX, |total| total.saturating_sub(self.pos));
        let want = usize::try_from((cap_frames as u64).min(remaining))
            .map_err(|_| DecodeError::Internal)?;
        if want == 0 {
            return Ok(0);
        }

        let mut done = 0usize;
        while done < want {
            if self.pcm_index >= self.pcm_frames {
                if !self.load_adpcm_block()? {
                    break;
                }
                let skip = self.adpcm_skip;
                self.adpcm_skip = 0;
                self.pcm_index = skip.min(self.pcm_frames);
                if self.pcm_index >= self.pcm_frames {
                    continue;
                }
            }
            let avail = self.pcm_frames - self.pcm_index;
            let take = (want - done).min(avail);
            let base = self
                .pcm_index
                .checked_mul(channels)
                .ok_or(DecodeError::Internal)?;
            let end = base
                .checked_add(take.checked_mul(channels).ok_or(DecodeError::Internal)?)
                .ok_or(DecodeError::Internal)?;
            let src = self.pcm_block.get(base..end).ok_or(DecodeError::Internal)?;
            let out_base = done.checked_mul(channels).ok_or(DecodeError::Internal)?;
            let out_end = out_base
                .checked_add(take.checked_mul(channels).ok_or(DecodeError::Internal)?)
                .ok_or(DecodeError::Internal)?;
            let dst = out
                .get_mut(out_base..out_end)
                .ok_or(DecodeError::Internal)?;
            for (cell, sample) in dst.iter_mut().zip(src.iter()) {
                *cell = T::cast(PcmS16(*sample));
            }
            self.pcm_index += take;
            done += take;
        }
        self.pos = self.pos.saturating_add(done as u64);
        Ok(done * channels)
    }

    /// 从当前块缓冲读入并解码一个 ADPCM 块；返回 `false` 表示已到 EOF。
    fn load_adpcm_block(&mut self) -> Result<bool, DecodeError> {
        let adpcm = self.adpcm.ok_or(DecodeError::Internal)?;
        let channels = usize::from(self.fmt.channels);
        let block = self.block_align;
        let spb = self.samples_per_block;
        let header = adpcm_header_len(adpcm, channels)?;
        let Self {
            buf,
            src,
            coeffs,
            pcm_block,
            pcm_frames,
            pcm_index,
            ..
        } = self;
        let buf = buf.as_mut().ok_or(DecodeError::Internal)?;
        let src = src.as_mut().ok_or(DecodeError::Internal)?;
        let avail = buf.ensure(&mut **src, block)?;
        let n = avail.min(block);
        if n < header {
            if n > 0 {
                let _ = buf.take(n);
            }
            *pcm_frames = 0;
            *pcm_index = 0;
            return Ok(false);
        }
        let chunk = buf.take(n).ok_or(DecodeError::Internal)?;
        let frames = decode_adpcm_block(adpcm, channels, coeffs, chunk, pcm_block, spb)?;
        *pcm_frames = frames;
        *pcm_index = 0;
        Ok(frames > 0)
    }

    fn ensure_open(&self) -> Result<(), DecodeError> {
        match self.state {
            DecoderState::Opened => Ok(()),
            DecoderState::Poisoned => Err(DecodeError::Internal),
            DecoderState::Closed => Err(DecodeError::NotOpen),
        }
    }
}

/// 按 `kind` × 字节序单态化选择源类型（RIFX 只换字节序，不复制解码逻辑）。
macro_rules! dispatch_fill {
    ($s:ident, $buf:expr, $t:ty) => {
        match ($s.kind, $s.big_endian) {
            (Kind::U8, false) => $s.fill::<$t, PcmU8>($buf),
            (Kind::U8, true) => $s.fill::<$t, BigEndian<PcmU8>>($buf),
            (Kind::S16, false) => $s.fill::<$t, PcmS16>($buf),
            (Kind::S16, true) => $s.fill::<$t, BigEndian<PcmS16>>($buf),
            (Kind::S24, false) => $s.fill::<$t, PcmS24>($buf),
            (Kind::S24, true) => $s.fill::<$t, BigEndian<PcmS24>>($buf),
            (Kind::S32, false) => $s.fill::<$t, PcmS32>($buf),
            (Kind::S32, true) => $s.fill::<$t, BigEndian<PcmS32>>($buf),
            (Kind::F32, false) => $s.fill::<$t, PcmF32>($buf),
            (Kind::F32, true) => $s.fill::<$t, BigEndian<PcmF32>>($buf),
            (Kind::F64, false) => $s.fill::<$t, PcmF64>($buf),
            (Kind::F64, true) => $s.fill::<$t, BigEndian<PcmF64>>($buf),
            // G.711 是 1 字节码，没有字节序问题（C-43）。
            (Kind::ALaw, _) => $s.fill::<$t, PcmALaw>($buf),
            (Kind::MuLaw, _) => $s.fill::<$t, PcmMuLaw>($buf),
            // ADPCM 已在内部解码为 16-bit 线性，RIFX 变体在 open 时拒绝。
            (Kind::MsAdpcm, _) => $s.fill_adpcm::<$t>($buf),
            (Kind::ImaAdpcm, _) => $s.fill_adpcm::<$t>($buf),
        }
    };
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
        dispatch_fill!(self, buffer, i16)
    }

    fn read_i32(&mut self, buffer: &mut [i32]) -> Result<usize, DecodeError> {
        self.ensure_open()?;
        dispatch_fill!(self, buffer, i32)
    }

    fn read_f32(&mut self, buffer: &mut [f32]) -> Result<usize, DecodeError> {
        self.ensure_open()?;
        dispatch_fill!(self, buffer, f32)
    }

    fn seek(&mut self, frame: u64) -> Result<u64, DecodeError> {
        self.ensure_open()?;
        let block = self.block_align as u64;
        let total = self.total_frames;
        let seekable = self
            .src
            .as_ref()
            .ok_or(DecodeError::Internal)?
            .is_seekable();
        if !seekable {
            return Err(DecodeError::Unsupported);
        }
        // 超过末尾钳到末尾，不报错（便于"拖到末尾"，02 4.4）。
        let target = match total {
            Some(t) => frame.min(t),
            None => frame,
        };

        if self.adpcm.is_some() {
            let spb = self.samples_per_block as u64;
            if spb == 0 {
                return Err(DecodeError::Internal);
            }
            // ADPCM 的块内包含多帧：定位到目标所在块，解码后跳过块内偏移。
            let block_index = target / spb;
            let intra = usize::try_from(target % spb).map_err(|_| DecodeError::InvalidArg)?;
            let offset = block_index
                .checked_mul(block)
                .ok_or(DecodeError::InvalidArg)?;
            let abs = self
                .data_offset
                .checked_add(offset)
                .ok_or(DecodeError::InvalidArg)?;
            let src = self.src.as_mut().ok_or(DecodeError::Internal)?;
            src.seek(SeekFrom::Start(abs))
                .map_err(DecodeError::from_source)?;
            if let Some(buf) = self.buf.as_mut() {
                buf.reset();
            }
            self.pcm_frames = 0;
            self.pcm_index = 0;
            self.adpcm_skip = intra;
            self.pos = target;
            return Ok(target);
        }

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
        self.total_frames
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

fn i16_le(bytes: &[u8], off: usize) -> Option<i16> {
    let end = off.checked_add(2)?;
    let s = bytes.get(off..end)?;
    Some(i16::from_le_bytes([*s.first()?, *s.get(1)?]))
}

fn u16_ord(bytes: &[u8], off: usize, be: bool) -> Option<u16> {
    let end = off.checked_add(2)?;
    let s = bytes.get(off..end)?;
    let raw = [*s.first()?, *s.get(1)?];
    Some(if be {
        u16::from_be_bytes(raw)
    } else {
        u16::from_le_bytes(raw)
    })
}

fn u32_ord(bytes: &[u8], off: usize, be: bool) -> Option<u32> {
    let end = off.checked_add(4)?;
    let s = bytes.get(off..end)?;
    let raw = [*s.first()?, *s.get(1)?, *s.get(2)?, *s.get(3)?];
    Some(if be {
        u32::from_be_bytes(raw)
    } else {
        u32::from_le_bytes(raw)
    })
}

fn u64_ord(bytes: &[u8], off: usize, be: bool) -> Option<u64> {
    let end = off.checked_add(8)?;
    let s = bytes.get(off..end)?;
    let raw = [
        *s.first()?,
        *s.get(1)?,
        *s.get(2)?,
        *s.get(3)?,
        *s.get(4)?,
        *s.get(5)?,
        *s.get(6)?,
        *s.get(7)?,
    ];
    Some(if be {
        u64::from_be_bytes(raw)
    } else {
        u64::from_le_bytes(raw)
    })
}

/// KSDATAFORMAT_SUBTYPE_PCM。
const GUID_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];
/// KSDATAFORMAT_SUBTYPE_IEEE_FLOAT。
const GUID_FLOAT: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// 解析 WAVEFORMATEX / WAVEFORMATEXTENSIBLE；`be` 为真按 RIFX 大端读（C-44）。
fn parse_fmt(bytes: &[u8], be: bool) -> Result<WavFmt, DecodeError> {
    let tag = u16_ord(bytes, 0, be).ok_or(DecodeError::InvalidData)?;
    let channels = u16_ord(bytes, 2, be).ok_or(DecodeError::InvalidData)?;
    let sample_rate = u32_ord(bytes, 4, be).ok_or(DecodeError::InvalidData)?;
    let block_align = u16_ord(bytes, 12, be).ok_or(DecodeError::InvalidData)?;
    let bits = u16_ord(bytes, 14, be).ok_or(DecodeError::InvalidData)?;
    let cb_size = u16_ord(bytes, 16, be).unwrap_or(0);

    if !(1..=8).contains(&channels) {
        return Err(DecodeError::Unsupported);
    }
    if sample_rate == 0 {
        return Err(DecodeError::InvalidData);
    }

    // ADPCM 4-bit：只支持 MS / IMA、单声道/立体声、小端 WAV（C-53）。
    if matches!(tag, TAG_MS_ADPCM | TAG_IMA_ADPCM) {
        if be || bits != 4 || channels > 2 {
            return Err(DecodeError::Unsupported);
        }
        if cb_size < 2 || bytes.len() < 20 {
            return Err(DecodeError::InvalidData);
        }
        let spb = u16_ord(bytes, 18, false).ok_or(DecodeError::InvalidData)?;
        if spb == 0 {
            return Err(DecodeError::InvalidData);
        }
        let (adpcm, kind, coeffs) = if tag == TAG_MS_ADPCM {
            if cb_size < 4 || bytes.len() < 22 {
                return Err(DecodeError::InvalidData);
            }
            let num = usize::from(u16_ord(bytes, 20, false).ok_or(DecodeError::InvalidData)?);
            if num == 0 {
                return Err(DecodeError::InvalidData);
            }
            let need = num
                .checked_mul(4)
                .and_then(|n| n.checked_add(22))
                .ok_or(DecodeError::LimitExceeded)?;
            if need > bytes.len() {
                return Err(DecodeError::InvalidData);
            }
            let mut coeffs = Vec::new();
            coeffs
                .try_reserve_exact(num)
                .map_err(|_| DecodeError::OutOfMemory)?;
            for i in 0..num {
                let off = i
                    .checked_mul(4)
                    .and_then(|o| o.checked_add(22))
                    .ok_or(DecodeError::Internal)?;
                let c1 = i16_le(bytes, off).ok_or(DecodeError::InvalidData)?;
                let c2 = i16_le(bytes, off + 2).ok_or(DecodeError::InvalidData)?;
                coeffs.push((c1, c2));
            }
            (Adpcm::Ms, Kind::MsAdpcm, coeffs)
        } else {
            (Adpcm::Ima, Kind::ImaAdpcm, Vec::new())
        };
        return Ok(WavFmt {
            channels: channels as u8,
            sample_rate,
            block_align,
            bits: 4,
            valid_bits: 4,
            channel_mask: None,
            kind,
            sample_format: SampleFormat::Int,
            adpcm: Some(adpcm),
            samples_per_block: spb,
            coeffs,
        });
    }

    if !matches!(bits, 8 | 16 | 24 | 32 | 64) {
        return Err(DecodeError::Unsupported);
    }
    let bits = bits as u8;

    let mut valid_bits = bits;
    let mut channel_mask = None;
    let sample_format;
    // G.711 的 8-bit 容器在 `kind` 上与 PCM u8 区分（C-43）。
    let mut companded = None;

    match tag {
        1 => {
            // 64-bit 定点 PCM 不在 1.0 范围。
            if bits == 64 {
                return Err(DecodeError::Unsupported);
            }
            sample_format = SampleFormat::Int;
        }
        6 | 7 => {
            // A-law / µ-law 规范固定 8-bit 容器（G.711 全表对拍见 C-43）。
            if bits != 8 {
                return Err(DecodeError::Unsupported);
            }
            companded = Some(if tag == 6 { Kind::ALaw } else { Kind::MuLaw });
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
            // RIFX 下的 EXTENSIBLE 无真实样本可对拍，明确拒绝而不是猜字段字节序。
            if be {
                return Err(DecodeError::Unsupported);
            }
            if cb_size < 22 || bytes.len() < 40 {
                return Err(DecodeError::InvalidData);
            }
            let vb = u16_ord(bytes, 18, be).ok_or(DecodeError::InvalidData)?;
            let mask = u32_ord(bytes, 20, be).ok_or(DecodeError::InvalidData)?;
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
        // MP3-in-WAV 等其余压缩 tag 一律能力外（C-14）。
        _ => return Err(DecodeError::Unsupported),
    }

    let kind = match (sample_format, bits) {
        (SampleFormat::Int, 8) => companded.unwrap_or(Kind::U8),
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
        adpcm: None,
        samples_per_block: 0,
        coeffs: Vec::new(),
    })
}

/// ADPCM 每块头字节数（已确保 `channels` 为 1 或 2）。
fn adpcm_header_len(adpcm: Adpcm, channels: usize) -> Result<usize, DecodeError> {
    let per = match adpcm {
        Adpcm::Ms => 7usize,
        Adpcm::Ima => 4usize,
    };
    per.checked_mul(channels).ok_or(DecodeError::Internal)
}

/// 完整块应输出的帧数（与 `wSamplesPerBlock` 校验）。
fn adpcm_block_frames(adpcm: Adpcm, channels: usize, block: usize) -> Option<usize> {
    let header = adpcm_header_len(adpcm, channels).ok()?;
    if channels == 0 || block < header {
        return None;
    }
    let body = block - header;
    match adpcm {
        // 先乘后除，避免立体声奇数数据字节先除后乘丢 1 帧。
        Adpcm::Ms => 2usize.checked_add(body.checked_mul(2)? / channels),
        Adpcm::Ima => {
            let group = channels.checked_mul(4)?;
            1usize.checked_add((body / group).checked_mul(8)?)
        }
    }
}

/// 不完整尾块（`rem < block_align`）可输出的帧数。
fn adpcm_partial_frames(adpcm: Adpcm, channels: usize, block: usize, rem: usize) -> usize {
    if rem > block {
        return 0;
    }
    let header = match adpcm_header_len(adpcm, channels) {
        Ok(h) => h,
        Err(_) => return 0,
    };
    if rem < header || channels == 0 {
        return 0;
    }
    let body = rem - header;
    match adpcm {
        Adpcm::Ms => {
            let frames = body.saturating_mul(2) / channels;
            2usize.saturating_add(frames)
        }
        Adpcm::Ima => {
            let group = channels.saturating_mul(4);
            let groups = body.checked_div(group).unwrap_or(0);
            1usize.saturating_add(groups.saturating_mul(8))
        }
    }
}

#[derive(Clone, Copy)]
struct MsState {
    c1: i32,
    c2: i32,
    idelta: i32,
    s1: i16,
    s2: i16,
}

#[derive(Clone, Copy)]
struct ImaState {
    predictor: i16,
    index: u8,
}

fn put_sample(out: &mut [i16], idx: usize, value: i16) -> Result<(), DecodeError> {
    *out.get_mut(idx).ok_or(DecodeError::Internal)? = value;
    Ok(())
}

fn put_frame(
    out: &mut [i16],
    frame: usize,
    channels: usize,
    ch: usize,
    value: i16,
) -> Result<(), DecodeError> {
    let idx = frame
        .checked_mul(channels)
        .and_then(|base| base.checked_add(ch))
        .ok_or(DecodeError::Internal)?;
    put_sample(out, idx, value)
}

fn expand_ms(st: &mut MsState, nibble: u8) -> i16 {
    let n = if nibble & 0x08 != 0 {
        i32::from(nibble) - 16
    } else {
        i32::from(nibble)
    };
    // MS ADPCM 系数按 256 缩放（fmt 中给出的即为 Q8 标准系数）。
    let base = (i64::from(st.s1) * i64::from(st.c1) + i64::from(st.s2) * i64::from(st.c2)) / 256;
    let pred = base + i64::from(n) * i64::from(st.idelta);
    let clipped = pred.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
    st.s2 = st.s1;
    st.s1 = clipped;
    let scale = MS_ADAPT.get(usize::from(nibble)).copied().unwrap_or(230);
    let delta = (i64::from(scale) * i64::from(st.idelta)) >> 8;
    st.idelta = delta.clamp(16, i64::from(i32::MAX / 768)) as i32;
    st.s1
}

fn expand_ima(st: &mut ImaState, nibble: u8) -> i16 {
    let idx = usize::from(nibble & 0x0F);
    let step = IMA_STEP
        .get(usize::from(st.index))
        .copied()
        .map(i32::from)
        .unwrap_or(0);
    let delta_idx = IMA_INDEX.get(idx).copied().map(i32::from).unwrap_or(-1);
    let next_idx = (i32::from(st.index) + delta_idx).clamp(0, 88) as u8;
    let delta = i32::from(nibble & 0x07);
    let diff = ((2 * delta + 1) * step) >> 3;
    let pred = i32::from(st.predictor) + if nibble & 0x08 != 0 { -diff } else { diff };
    st.predictor = pred.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    st.index = next_idx;
    st.predictor
}

/// 解码 MS ADPCM 块（单声道/立体声），返回输出的交错帧数。
fn decode_ms_block(
    channels: usize,
    coeffs: &[(i16, i16)],
    data: &[u8],
    out: &mut [i16],
) -> Result<usize, DecodeError> {
    if channels == 0 || channels > 2 || data.len() < 7 * channels {
        return Ok(0);
    }
    let mut states = [MsState {
        c1: 0,
        c2: 0,
        idelta: 0,
        s1: 0,
        s2: 0,
    }; 2];
    let mut off;
    if channels == 1 {
        let predictor = usize::from(*data.first().ok_or(DecodeError::InvalidData)?);
        let (c1, c2) = *coeffs.get(predictor).ok_or(DecodeError::InvalidData)?;
        let idelta = i32::from(i16_le(data, 1).ok_or(DecodeError::InvalidData)?);
        let sample1 = i16_le(data, 3).ok_or(DecodeError::InvalidData)?;
        let sample2 = i16_le(data, 5).ok_or(DecodeError::InvalidData)?;
        let st = states.first_mut().ok_or(DecodeError::Internal)?;
        *st = MsState {
            c1: i32::from(c1),
            c2: i32::from(c2),
            idelta,
            s1: sample1,
            s2: sample2,
        };
        put_frame(out, 0, 1, 0, sample2)?;
        put_frame(out, 1, 1, 0, sample1)?;
        off = 7;
    } else {
        // 立体声块头按字段分声道排列（predictor[2], idelta[2], sample1[2], sample2[2]）。
        let p0 = usize::from(*data.first().ok_or(DecodeError::InvalidData)?);
        let p1 = usize::from(*data.get(1).ok_or(DecodeError::InvalidData)?);
        let (c1_0, c2_0) = *coeffs.get(p0).ok_or(DecodeError::InvalidData)?;
        let (c1_1, c2_1) = *coeffs.get(p1).ok_or(DecodeError::InvalidData)?;
        let d0 = i32::from(i16_le(data, 2).ok_or(DecodeError::InvalidData)?);
        let d1 = i32::from(i16_le(data, 4).ok_or(DecodeError::InvalidData)?);
        let s1_0 = i16_le(data, 6).ok_or(DecodeError::InvalidData)?;
        let s1_1 = i16_le(data, 8).ok_or(DecodeError::InvalidData)?;
        let s2_0 = i16_le(data, 10).ok_or(DecodeError::InvalidData)?;
        let s2_1 = i16_le(data, 12).ok_or(DecodeError::InvalidData)?;
        let st0 = states.first_mut().ok_or(DecodeError::Internal)?;
        *st0 = MsState {
            c1: i32::from(c1_0),
            c2: i32::from(c2_0),
            idelta: d0,
            s1: s1_0,
            s2: s2_0,
        };
        let st1 = states.get_mut(1).ok_or(DecodeError::Internal)?;
        *st1 = MsState {
            c1: i32::from(c1_1),
            c2: i32::from(c2_1),
            idelta: d1,
            s1: s1_1,
            s2: s2_1,
        };
        put_frame(out, 0, 2, 0, s2_0)?;
        put_frame(out, 0, 2, 1, s2_1)?;
        put_frame(out, 1, 2, 0, s1_0)?;
        put_frame(out, 1, 2, 1, s1_1)?;
        off = 14;
    }

    let mut frame = 2usize;
    while let Some(&byte) = data.get(off) {
        off += 1;
        if channels == 1 {
            let st = states.first_mut().ok_or(DecodeError::Internal)?;
            let hi = expand_ms(st, byte >> 4);
            put_frame(out, frame, 1, 0, hi)?;
            frame += 1;
            let lo = expand_ms(st, byte & 0x0F);
            put_frame(out, frame, 1, 0, lo)?;
            frame += 1;
        } else {
            let st0 = states.first_mut().ok_or(DecodeError::Internal)?;
            let hi = expand_ms(st0, byte >> 4);
            let st1 = states.get_mut(1).ok_or(DecodeError::Internal)?;
            let lo = expand_ms(st1, byte & 0x0F);
            put_frame(out, frame, 2, 0, hi)?;
            put_frame(out, frame, 2, 1, lo)?;
            frame += 1;
        }
    }
    Ok(frame)
}

/// 解码 IMA ADPCM WAV 块（单声道/立体声），返回输出的交错帧数。
fn decode_ima_block(channels: usize, data: &[u8], out: &mut [i16]) -> Result<usize, DecodeError> {
    let header = 4usize.checked_mul(channels).ok_or(DecodeError::Internal)?;
    if channels == 0 || channels > 2 || data.len() < header {
        return Ok(0);
    }
    let mut states = [ImaState {
        predictor: 0,
        index: 0,
    }; 2];
    for c in 0..channels {
        let off = c.checked_mul(4).ok_or(DecodeError::Internal)?;
        let predictor = i16_le(data, off).ok_or(DecodeError::InvalidData)?;
        let step_index = u16_ord(data, off + 2, false).ok_or(DecodeError::InvalidData)?;
        if step_index > 88 {
            return Err(DecodeError::InvalidData);
        }
        let st = states.get_mut(c).ok_or(DecodeError::Internal)?;
        *st = ImaState {
            predictor,
            index: step_index as u8,
        };
        put_frame(out, 0, channels, c, predictor)?;
    }

    let group_bytes = header;
    let mut off = header;
    let mut frame_base = 1usize;
    while data.len().saturating_sub(off) >= group_bytes {
        for c in 0..channels {
            let ch_off = off
                .checked_add(c.checked_mul(4).ok_or(DecodeError::Internal)?)
                .ok_or(DecodeError::Internal)?;
            let st = states.get_mut(c).ok_or(DecodeError::Internal)?;
            for b in 0..4usize {
                let byte = *data
                    .get(ch_off.checked_add(b).ok_or(DecodeError::Internal)?)
                    .ok_or(DecodeError::InvalidData)?;
                let lo = expand_ima(st, byte & 0x0F);
                let hi = expand_ima(st, byte >> 4);
                let f0 = frame_base
                    .checked_add(b.checked_mul(2).ok_or(DecodeError::Internal)?)
                    .ok_or(DecodeError::Internal)?;
                put_frame(out, f0, channels, c, lo)?;
                put_frame(out, f0 + 1, channels, c, hi)?;
            }
        }
        frame_base += 8;
        off += group_bytes;
    }
    Ok(frame_base)
}

fn decode_adpcm_block(
    adpcm: Adpcm,
    channels: usize,
    coeffs: &[(i16, i16)],
    data: &[u8],
    out: &mut [i16],
    spb: usize,
) -> Result<usize, DecodeError> {
    let frames = match adpcm {
        Adpcm::Ms => decode_ms_block(channels, coeffs, data, out)?,
        Adpcm::Ima => decode_ima_block(channels, data, out)?,
    };
    if frames > spb {
        return Err(DecodeError::Internal);
    }
    Ok(frames)
}
