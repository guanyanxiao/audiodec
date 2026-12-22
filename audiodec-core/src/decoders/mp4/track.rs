//! MP4 语义层（09 C-50）：`moov/trak/mdia/minf/stbl` 走查、`stsd`/`esds`/`alac` 配置、样本表。
//!
//! 只做容器：不碰 `mdat` 里的码流，`AAC` 的 `raw_data_block` 与 `ALAC` 帧都原样交给解码器。
//!
//! 支持范围（超出即 `Unsupported` / `InvalidData`，不做"猜着解"）：
//! - `mp4a` + `esds`：只认 AAC-LC（AOT=2）、`frameLengthFlag==0`、`channel_config ∈ {1,2}`；
//! - `alac`：24 字节 `ALACSpecificConfig`（magic cookie）；
//! - `stsc` 多段、多 chunk、`stco`/`co64`、`stts` 多段、`elst` 首项 `media_time`；
//! - `mdhd.timescale` 必须等于采样率（否则拼接不出整数帧，见 09 C-50 实现期收窄）；
//! - fragmented MP4（09 C-56）：`moov/mvex` + 单个音轨的可 seek 自包含 `moof` 分片；
//!   CAF 里的 ALAC、ALAC 多声道/20/32 bit 仍不在本轮。

use alloc::vec::Vec;

use crate::decoders::aac::adts::SAMPLE_RATES;
use crate::decoders::aac::bits::BitReader;
use crate::error::DecodeError;
use crate::source::AudioSource;

use super::boxes::{
    be_i32, be_u16, be_u32, be_u64, for_each_child, BoxHead, Cursor, FourCC, MAX_LEAF,
};

/// 样本数上限（防御：`stsz` 一项 4 字节，2M 样本 = 8 MiB）。
const MAX_SAMPLES: u32 = 1 << 21;
/// chunk 数上限。
const MAX_CHUNKS: u32 = 1 << 21;
/// `stts` / `stsc` 表项上限。
const MAX_ENTRIES: u32 = 1 << 16;
/// `AudioSampleEntry` 定长前缀长度（含 8 字节盒头）。
const SAMPLE_ENTRY_PREFIX: usize = 36;
/// `ALACSpecificConfig` 长度。
pub const ALAC_COOKIE_LEN: usize = 24;
/// fMP4 `mvex` 里的 `trex` 条目上限。
const MAX_TREX: usize = 64;

/// `ftyp` 允许的 major brand（容器认得即可，编解码另判）。
const BRANDS: [FourCC; 10] = [
    *b"isom", *b"iso2", *b"iso5", *b"iso6", *b"mp41", *b"mp42", *b"M4A ", *b"M4B ", *b"qt  ",
    *b"dash",
];

/// ALAC 的 `ALACSpecificConfig`（magic cookie，24 字节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlacConfig {
    /// 每帧样点数（恒为 4096 的常见值，允许别的）。
    pub frame_length: u32,
    /// 位深（本轮只接 16/24）。
    pub bit_depth: u8,
    /// rice 历史乘数（规范字段名 `pb`，常见值 40）。
    pub pb: u8,
    /// rice 历史初值（规范字段名 `mb`，常见值 10）。
    pub mb: u8,
    /// rice 参数上限（规范字段名 `kb`，常见值 14；为 0 时压缩帧不可解）。
    pub kb: u8,
    /// 声道数（本轮只接 1/2）。
    pub channels: u8,
    /// 最大游程。
    pub max_run: u16,
    /// 单帧最大字节数。
    pub max_frame_bytes: u32,
    /// 平均码率（bps）。
    pub avg_bit_rate: u32,
    /// 采样率。
    pub sample_rate: u32,
}

/// MP4 里的解码配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mp4Codec {
    /// `mp4a` + `esds`：AAC-LC（AOT=2）。
    AacLc(AacLcConfig),
    /// `alac`：Apple Lossless。
    Alac(AlacConfig),
}

/// MP4 里 AAC-LC 的定长配置（等价于 ASC 前缀）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AacLcConfig {
    /// 采样率（Hz）。
    pub sample_rate: u32,
    /// 采样率索引（ADTS 头要用）。
    pub sampling_index: u8,
    /// 声道配置（1/2）。
    pub channels: u8,
    /// ASC 配置层带 SBR 信令（AOT=5/29 或 syncExt 0x2B7 → sbrPresentFlag=1）。
    /// 探测层不看它（probe 仍报 MP4），`open` 期据此输出 2× 采样率。
    pub sbr_signaled: bool,
    /// ASC 配置层带 PS 信令（AOT=29 或 syncExt 0x548 → psPresentFlag=1）。
    pub ps_signaled: bool,
}

/// 样本在文件与合成流里的位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleLoc {
    /// 文件里的绝对偏移。
    pub phys: u64,
    /// 合成流里的起点偏移（每样本前插的头长度由编码决定：ADTS 7 字节、ALAC 0）。
    pub virt: u64,
    /// 样本字节数。
    pub size: u32,
}

/// 已解析的 MP4 音轨（容器层产物）。
pub struct Mp4AudioTrack {
    codec: Mp4Codec,
    /// `mdhd.timescale`。
    timescale: u32,
    sample_rate: u32,
    channels: u8,
    /// 输出总帧数（已扣 priming）。
    total_frames: u64,
    /// 输出头部需丢弃的帧数（`elst.media_time`，无 `elst` 为 0）。
    priming_frames: u64,
    sizes: Vec<u32>,
    /// 每个 chunk 的首样本下标，长度 = chunk 数 + 1，末项 = 样本数。
    chunk_first_sample: Vec<u32>,
    /// 每个 chunk 在文件里的起点。
    chunk_offset: Vec<u64>,
    /// 每个 chunk 在合成流里的起点（每样本前插 `ADTS 头长`），长度 = chunk 数 + 1。
    chunk_virt: Vec<u64>,
    /// 每样本前插入的头长度（ADTS 为 7；ALAC 为 0）。
    header_len: u32,
}

impl Mp4AudioTrack {
    /// 解码配置。
    pub fn codec(&self) -> Mp4Codec {
        self.codec
    }

    /// 样本（容器 packet）数。
    pub fn sample_count(&self) -> u32 {
        u32::try_from(self.sizes.len()).unwrap_or(u32::MAX)
    }

    /// 采样率（Hz）。
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// 声道数。
    pub fn channels(&self) -> u8 {
        self.channels
    }

    /// `mdhd.timescale`。
    pub fn timescale(&self) -> u32 {
        self.timescale
    }

    /// 输出总帧数（已扣 priming）。
    pub fn total_frames(&self) -> u64 {
        self.total_frames
    }

    /// 头部需丢弃的帧数（`elst.media_time`）。
    pub fn priming_frames(&self) -> u64 {
        self.priming_frames
    }

    /// 合成流总字节数。
    pub fn stream_len(&self) -> u64 {
        self.chunk_virt.last().copied().unwrap_or(0)
    }

    /// 第 `chunk` 个 chunk 的首样本下标。
    fn chunk_of(&self, sample: u32) -> usize {
        // chunk_first_sample 升序且末项 = 样本数；找到最后一个首样本 ≤ sample 的 chunk。
        let idx = self
            .chunk_first_sample
            .partition_point(|&s| s <= sample)
            .saturating_sub(1);
        idx.min(self.chunk_first_sample.len().saturating_sub(1))
    }

    /// 第 `i` 个样本的位置；越界返回 `None`。
    pub fn sample_loc(&self, i: u32) -> Option<SampleLoc> {
        if usize::try_from(i).ok()? >= self.sizes.len() {
            return None;
        }
        let chunk = self.chunk_of(i);
        let first = *self.chunk_first_sample.get(chunk)?;
        let mut phys = *self.chunk_offset.get(chunk)?;
        let mut virt = *self.chunk_virt.get(chunk)?;
        let mut at = first;
        while at < i {
            let size = *self.sizes.get(usize::try_from(at).ok()?)?;
            phys = phys.checked_add(u64::from(size))?;
            virt = virt.checked_add(u64::from(size) + u64::from(self.header_len))?;
            at += 1;
        }
        let size = *self.sizes.get(usize::try_from(i).ok()?)?;
        Some(SampleLoc { phys, virt, size })
    }

    /// 把合成流偏移换算成 `(样本下标, 该样本起点偏移)`；越界返回 `None`。
    pub fn virt_to_sample(&self, virt: u64) -> Option<(u32, u64)> {
        let chunk = self
            .chunk_virt
            .partition_point(|&v| v <= virt)
            .saturating_sub(1);
        let first = *self.chunk_first_sample.get(chunk)?;
        let chunk_end = *self.chunk_first_sample.get(chunk + 1)?;
        let mut cur = *self.chunk_virt.get(chunk)?;
        let mut i = first;
        while i < chunk_end {
            let size = *self.sizes.get(usize::try_from(i).ok()?)?;
            let next = cur.checked_add(u64::from(size) + u64::from(self.header_len))?;
            if virt < next {
                return Some((i, cur));
            }
            cur = next;
            i += 1;
        }
        None
    }

    /// 第 `i` 个样本的字节数；越界返回 `None`。
    pub fn sample_size(&self, i: u32) -> Option<u32> {
        self.sizes.get(usize::try_from(i).ok()?).copied()
    }
}

/// `mvex/trex` 默认值（09 C-56）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct TrexDefaults {
    track_id: u32,
    duration: u32,
    size: u32,
}

/// `tfhd` 解析结果（09 C-56）。
struct Tfhd {
    track_id: u32,
    base_data_offset: Option<u64>,
    default_duration: Option<u32>,
    default_size: Option<u32>,
}

/// 解析期收集的原始表（`Probe` 模式下除 `codec` 外全为空）。
#[derive(Default)]
pub(crate) struct RawTrack {
    pub(crate) codec: Option<Mp4Codec>,
    pub(crate) timescale: u32,
    pub(crate) handler: Option<FourCC>,
    pub(crate) track_id: u32,
    pub(crate) sample_count: u32,
    pub(crate) sizes: Vec<u32>,
    pub(crate) stts: Vec<(u32, u32)>,
    pub(crate) stsc: Vec<(u32, u32)>,
    pub(crate) chunks: Vec<u64>,
    pub(crate) media_time: i64,
    /// `moov/mvex` 存在，按 fragmented MP4 解析。
    pub(crate) fragmented: bool,
    /// 当前音轨在 `mvex/trex` 中的默认值。
    pub(crate) trex: Option<TrexDefaults>,
    /// 已累计的分片样本时长（用于 `tfdt` 连续性校验，不扣 `elst` priming）。
    pub(crate) frag_units: u64,
    /// 上次见到的 `tfdt` 及其出现时的累计样本时长。
    pub(crate) tfdt_last: Option<(u64, u64)>,
}

/// 解一个 MP4 文件，产出容器层音轨。
///
/// 不可 seek 的源：`moov` 必须出现在 `mdat` 之前（否则 `Unsupported`），
/// 且拿到 `moov` 即结束（不读 `mdat`，不做边下边解析）。
pub fn parse(src: &mut dyn AudioSource) -> Result<Mp4AudioTrack, DecodeError> {
    let raw = walk_file(src, true)?;
    Mp4AudioTrack::build(raw)
}

/// 探测用：只走到 `moov/stsd` 拿编解码，不解析样本表。
pub fn probe_codec(src: &mut dyn AudioSource) -> Result<Mp4Codec, DecodeError> {
    let raw = walk_file(src, false)?;
    raw.codec.ok_or(DecodeError::Unsupported)
}

impl Mp4AudioTrack {
    /// 由原始表构造并校验（`stsz`/`stts`/`stsc` 三方对不上即 `InvalidData`）。
    fn build(raw: RawTrack) -> Result<Self, DecodeError> {
        let codec = raw.codec.ok_or(DecodeError::Unsupported)?;
        let sample_count = raw.sample_count;
        if sample_count == 0 || raw.sizes.len() != usize::try_from(sample_count).unwrap_or(0) {
            return Err(DecodeError::InvalidData);
        }
        // stts：累加时长必须覆盖同一样本数。
        let mut total_units = 0u64;
        let mut timed = 0u64;
        for &(count, delta) in &raw.stts {
            timed += u64::from(count);
            total_units = total_units
                .checked_add(u64::from(count) * u64::from(delta))
                .ok_or(DecodeError::InvalidData)?;
        }
        if timed != u64::from(sample_count) {
            return Err(DecodeError::InvalidData);
        }
        // stsc：按段展开成"每 chunk 多少个样本"，并核对总样本数。
        if raw.stsc.is_empty() || raw.chunks.is_empty() {
            return Err(DecodeError::InvalidData);
        }
        let chunk_count =
            u32::try_from(raw.chunks.len()).map_err(|_| DecodeError::LimitExceeded)?;
        let mut per_chunk = Vec::with_capacity(raw.chunks.len());
        for (i, &(first_chunk, spc)) in raw.stsc.iter().enumerate() {
            if first_chunk == 0 || spc == 0 {
                return Err(DecodeError::InvalidData);
            }
            let next_first = raw
                .stsc
                .get(i + 1)
                .map(|&(f, _)| f)
                .unwrap_or(chunk_count + 1);
            if next_first <= first_chunk {
                return Err(DecodeError::InvalidData);
            }
            for _ in first_chunk..next_first.min(chunk_count + 1) {
                per_chunk.push(spc);
            }
        }
        if per_chunk.len() != raw.chunks.len() {
            return Err(DecodeError::InvalidData);
        }
        let mut chunk_first_sample = Vec::with_capacity(raw.chunks.len() + 1);
        let mut chunk_virt = Vec::with_capacity(raw.chunks.len() + 1);
        let header_len = match codec {
            // ADTS 头 7 字节，且整帧长度必须能塞进 13 位。
            Mp4Codec::AacLc(_) => 7u32,
            Mp4Codec::Alac(_) => 0u32,
        };
        let mut sample = 0u32;
        let mut virt = 0u64;
        for (ci, &spc) in per_chunk.iter().enumerate() {
            chunk_first_sample.push(sample);
            chunk_virt.push(virt);
            let end = sample.checked_add(spc).ok_or(DecodeError::InvalidData)?;
            if end > sample_count {
                return Err(DecodeError::InvalidData);
            }
            for i in sample..end {
                let size = *raw
                    .sizes
                    .get(usize::try_from(i).map_err(|_| DecodeError::InvalidData)?)
                    .ok_or(DecodeError::InvalidData)?;
                let total = size
                    .checked_add(header_len)
                    .ok_or(DecodeError::InvalidData)?;
                virt = virt
                    .checked_add(u64::from(total))
                    .ok_or(DecodeError::InvalidData)?;
            }
            sample = end;
            let _ = ci;
        }
        if sample != sample_count {
            return Err(DecodeError::InvalidData);
        }
        chunk_first_sample.push(sample_count);
        chunk_virt.push(virt);

        let (sample_rate, channels) = match codec {
            // SBR 信令（syncExt sbrPresent=1）下输出采样率为核心 2×（09 C-51 v4）；
            // 解码仍按 ASC 核心采样率/采样索引喂 ADTS（音频内部走 SBR 上采样）。
            Mp4Codec::AacLc(cfg) => (
                if cfg.sbr_signaled {
                    cfg.sample_rate.saturating_mul(2)
                } else {
                    cfg.sample_rate
                },
                cfg.channels,
            ),
            Mp4Codec::Alac(cfg) => (cfg.sample_rate, cfg.channels),
        };
        if raw.timescale == 0 {
            return Err(DecodeError::Unsupported);
        }
        // 09 C-51 v4 #3：`mdhd.timescale == 2 × ASC 采样率` 不再单独判 HE-AAC（T115 假阳性）。
        // AAC-LC 允许 timescale 与采样率不同，只要时长能整除换算成采样帧
        // （如 LC 22,050 + timescale 44,100）；换算不整除仍拒（C-50 收窄不变）。
        let (total_frames, priming) = if raw.timescale == sample_rate {
            (total_units, u64::try_from(raw.media_time).unwrap_or(0))
        } else if matches!(codec, Mp4Codec::AacLc(_)) {
            let ts = u128::from(raw.timescale);
            let sr = u128::from(sample_rate);
            let to_frames = |units: u128| -> Option<u64> {
                let n = units.checked_mul(sr)?;
                if n % ts != 0 {
                    return None;
                }
                u64::try_from(n / ts).ok()
            };
            let media_time =
                u128::try_from(raw.media_time).map_err(|_| DecodeError::InvalidData)?;
            let total = to_frames(u128::from(total_units)).ok_or(DecodeError::Unsupported)?;
            let priming = to_frames(media_time).ok_or(DecodeError::Unsupported)?;
            (total, priming)
        } else {
            return Err(DecodeError::Unsupported);
        };
        if priming >= total_frames {
            return Err(DecodeError::InvalidData);
        }
        Ok(Self {
            codec,
            timescale: raw.timescale,
            sample_rate,
            channels,
            total_frames: total_frames - priming,
            priming_frames: priming,
            sizes: raw.sizes,
            chunk_first_sample,
            chunk_offset: raw.chunks,
            chunk_virt,
            header_len,
        })
    }
}

/// 顶层走查：`ftyp` → `moov`（→ `mdat` / `moof` 记录区间，09 C-56）。
fn walk_file(src: &mut dyn AudioSource, want_tables: bool) -> Result<RawTrack, DecodeError> {
    let seekable = src.is_seekable();
    let end = if seekable {
        src.seek(crate::source::SeekFrom::Start(0))
            .map_err(DecodeError::from_source)?
    } else {
        0
    };
    let end = if seekable {
        src.len_hint().unwrap_or(end)
    } else {
        u64::MAX
    };
    let mut cur = Cursor::new(src, 0, end);
    let mut raw = RawTrack::default();
    let mut mdats: Vec<(u64, u64)> = Vec::new();
    let mut seen_ftyp = false;
    let mut seen_moov = false;
    let mut seen_moof = false;
    while let Some(head) = cur.next_box(end)? {
        match &head.typ {
            b"ftyp" => {
                let body = cur.read_body(&head, MAX_LEAF)?;
                check_brand(&body)?;
                seen_ftyp = true;
            }
            b"moov" => {
                if seen_moov || !seen_ftyp {
                    return Err(DecodeError::InvalidData);
                }
                parse_moov(&mut cur, &head, &mut raw, want_tables)?;
                seen_moov = true;
                if !seekable {
                    // 不可 seek：非分片拿到 moov 就结束；fMP4 求索引需要整文件，直接拒。
                    if raw.fragmented && want_tables {
                        return Err(DecodeError::Unsupported);
                    }
                    break;
                }
            }
            b"mdat" => {
                if !seen_moov && !seekable {
                    // moov 在 mdat 之后且源不可 seek（09 C-50 第 5 项）。
                    return Err(DecodeError::Unsupported);
                }
                mdats.push((head.body_start, head.end()));
                cur.skip_body(&head)?;
            }
            b"moof" => {
                if !seen_moov {
                    return Err(DecodeError::Unsupported);
                }
                if !want_tables {
                    cur.skip_body(&head)?;
                } else {
                    if !seekable || !raw.fragmented {
                        return Err(DecodeError::Unsupported);
                    }
                    parse_moof(&mut cur, &head, &mut raw)?;
                    seen_moof = true;
                }
            }
            b"mvex" => {
                // 顶层 mvex 不是合法布局（应位于 moov 内）。
                return Err(DecodeError::Unsupported);
            }
            b"styp" => cur.skip_body(&head)?,
            _ => cur.skip_body(&head)?,
        }
        if head.end() >= end {
            break;
        }
    }
    if !seen_moov {
        return Err(DecodeError::InvalidData);
    }
    if raw.fragmented && want_tables {
        if !seekable || !seen_moof {
            return Err(DecodeError::Unsupported);
        }
        raw.sample_count =
            u32::try_from(raw.sizes.len()).map_err(|_| DecodeError::LimitExceeded)?;
        if raw.sample_count == 0 {
            return Err(DecodeError::InvalidData);
        }
    }
    // chunk 起点及其样本总长必须落在同一个 mdat 内（09 C-56 第 5 项）。
    let mut sample_idx = 0usize;
    for (ci, &off) in raw.chunks.iter().enumerate() {
        let chunk_no = u32::try_from(ci + 1).map_err(|_| DecodeError::LimitExceeded)?;
        let spc = raw
            .stsc
            .iter()
            .rev()
            .find(|&&(first, _)| first <= chunk_no)
            .map(|&(_, spc)| spc)
            .unwrap_or(0);
        let Some(&(_, stop)) = mdats.iter().find(|&&(s, e)| off >= s && off < e) else {
            return Err(DecodeError::InvalidData);
        };
        let mut end = off;
        for _ in 0..spc {
            let size = *raw.sizes.get(sample_idx).ok_or(DecodeError::InvalidData)?;
            end = end
                .checked_add(u64::from(size))
                .ok_or(DecodeError::InvalidData)?;
            sample_idx += 1;
        }
        if end > stop {
            return Err(DecodeError::InvalidData);
        }
    }
    Ok(raw)
}

/// `ftyp`：major brand 必须在白名单内（容器认得；编解码另判）。
fn check_brand(body: &[u8]) -> Result<(), DecodeError> {
    let major = body.get(..4).ok_or(DecodeError::InvalidData)?;
    if BRANDS.iter().any(|b| b.as_slice() == major) {
        Ok(())
    } else {
        Err(DecodeError::Unsupported)
    }
}

/// `moov`：`mvhd`（跳过）、`mvex`（09 C-56 默认值）、`trak`（找 `soun` 轨）。
fn parse_moov(
    cur: &mut Cursor<'_>,
    head: &BoxHead,
    raw: &mut RawTrack,
    want_tables: bool,
) -> Result<(), DecodeError> {
    let found = core::cell::Cell::new(false);
    let mut track = RawTrack::default();
    let mut has_mvex = false;
    let mut trex: Vec<TrexDefaults> = Vec::new();
    for_each_child(cur, head, |cur, child| match &child.typ {
        b"trak" => {
            let mut one = RawTrack::default();
            parse_trak(cur, &child, &mut one, want_tables)?;
            if one.handler == Some(*b"soun") && one.codec.is_some() && !found.get() {
                found.set(true);
                track = one;
            }
            Ok(())
        }
        b"mvex" => {
            has_mvex = true;
            parse_mvex(cur, &child, &mut trex)
        }
        _ => cur.skip_body(&child),
    })?;
    if !found.get() {
        return Err(DecodeError::Unsupported);
    }
    if has_mvex {
        track.fragmented = true;
        if want_tables {
            let t = trex
                .iter()
                .copied()
                .find(|t| t.track_id == track.track_id)
                .ok_or(DecodeError::Unsupported)?;
            // fMP4 的初始化 moov 里不应已有样本表；混排视为不支持。
            if track.sample_count != 0
                || !track.sizes.is_empty()
                || !track.stts.is_empty()
                || !track.stsc.is_empty()
                || !track.chunks.is_empty()
            {
                return Err(DecodeError::Unsupported);
            }
            track.trex = Some(t);
        }
    }
    *raw = track;
    Ok(())
}

/// `mvex`：读 `trex` 默认值（只用于 09 C-56 的 fMP4）。
fn parse_mvex(
    cur: &mut Cursor<'_>,
    head: &BoxHead,
    out: &mut Vec<TrexDefaults>,
) -> Result<(), DecodeError> {
    for_each_child(cur, head, |cur, child| match &child.typ {
        b"trex" => {
            let body = cur.read_body(&child, 32)?;
            if body.len() < 24 {
                return Err(DecodeError::InvalidData);
            }
            if out.len() >= MAX_TREX {
                return Err(DecodeError::LimitExceeded);
            }
            out.push(TrexDefaults {
                track_id: be_u32(&body, 4)?,
                duration: be_u32(&body, 12)?,
                size: be_u32(&body, 16)?,
            });
            Ok(())
        }
        _ => cur.skip_body(&child),
    })
}

/// `trak`：`edts/elst`（priming）、`mdia`。
fn parse_trak(
    cur: &mut Cursor<'_>,
    head: &BoxHead,
    raw: &mut RawTrack,
    want_tables: bool,
) -> Result<(), DecodeError> {
    for_each_child(cur, head, |cur, child| match &child.typ {
        b"tkhd" => {
            let body = cur.read_body(&child, MAX_LEAF)?;
            raw.track_id = parse_tkhd(&body)?;
            Ok(())
        }
        b"edts" => for_each_child(cur, &child, |cur, inner| match &inner.typ {
            b"elst" => {
                let body = cur.read_body(&inner, MAX_LEAF)?;
                raw.media_time = parse_elst(&body)?;
                Ok(())
            }
            _ => cur.skip_body(&inner),
        }),
        b"mdia" => {
            for_each_child(cur, &child, |cur, inner| match &inner.typ {
                b"mdhd" => {
                    let body = cur.read_body(&inner, MAX_LEAF)?;
                    raw.timescale = parse_mdhd(&body)?;
                    Ok(())
                }
                b"hdlr" => {
                    let body = cur.read_body(&inner, MAX_LEAF)?;
                    // version/flags(4) + pre_defined(4) + handler_type(4)
                    raw.handler = Some(fourcc_at(&body, 8)?);
                    Ok(())
                }
                b"minf" => for_each_child(cur, &inner, |cur, minf| match &minf.typ {
                    // 非音频轨（`odsm` 等）的 `stsd` 不是本库认的编解码，
                    // 解析它会让整条 `moov` 失败（he.mp4 实测），这里直接跳过。
                    b"stbl" if raw.handler == Some(*b"soun") => {
                        parse_stbl(cur, &minf, raw, want_tables)
                    }
                    _ => cur.skip_body(&minf),
                }),
                _ => cur.skip_body(&inner),
            })
        }
        _ => cur.skip_body(&child),
    })
}

/// `stbl`：`stsd`/`stts`/`stsc`/`stsz`/`stco`/`co64`。
fn parse_stbl(
    cur: &mut Cursor<'_>,
    head: &BoxHead,
    raw: &mut RawTrack,
    want_tables: bool,
) -> Result<(), DecodeError> {
    for_each_child(cur, head, |cur, child| match &child.typ {
        b"stsd" => {
            let body = cur.read_body(&child, MAX_LEAF)?;
            raw.codec = Some(parse_stsd(&body)?);
            Ok(())
        }
        b"stts" if want_tables => {
            let body = cur.read_body(&child, MAX_LEAF.max(8 + 8 * u64::from(MAX_ENTRIES)))?;
            raw.stts = parse_stts(&body)?;
            Ok(())
        }
        b"stsc" if want_tables => {
            let body = cur.read_body(&child, MAX_LEAF.max(8 + 12 * u64::from(MAX_ENTRIES)))?;
            raw.stsc = parse_stsc(&body)?;
            Ok(())
        }
        b"stsz" if want_tables => {
            let body = cur.read_body(&child, 12 + 4 * u64::from(MAX_SAMPLES))?;
            let (count, sizes) = parse_stsz(&body)?;
            raw.sample_count = count;
            raw.sizes = sizes;
            Ok(())
        }
        b"stco" if want_tables => {
            let body = cur.read_body(&child, 8 + 4 * u64::from(MAX_CHUNKS))?;
            raw.chunks = parse_chunks(&body, false)?;
            Ok(())
        }
        b"co64" if want_tables => {
            let body = cur.read_body(&child, 8 + 8 * u64::from(MAX_CHUNKS))?;
            raw.chunks = parse_chunks(&body, true)?;
            Ok(())
        }
        _ => cur.skip_body(&child),
    })
}

/// `elst` 首项的 `media_time`（无 `elst` 或条目为 0 时返回 0）。
fn parse_elst(body: &[u8]) -> Result<i64, DecodeError> {
    let version = body.first().copied().ok_or(DecodeError::InvalidData)?;
    let count = be_u32(body, 4)?;
    if count == 0 {
        return Ok(0);
    }
    if count > MAX_ENTRIES {
        return Err(DecodeError::LimitExceeded);
    }
    // version 0：u32 duration + i32 media_time + i16 rate + i16 fraction；
    // version 1：u64 duration + i64 media_time + 同上。
    let at = 8usize;
    let media_time = match version {
        0 => {
            let _duration = be_u32(body, at)?;
            i64::from(be_i32(body, at + 4)?)
        }
        1 => {
            let _duration = be_u64(body, at)?;
            let rest = body.get(at + 8..).ok_or(DecodeError::InvalidData)?;
            let [a, b, c, d, e, f, g, h] =
                <[u8; 8]>::try_from(rest.get(..8).ok_or(DecodeError::InvalidData)?)
                    .map_err(|_| DecodeError::InvalidData)?;
            i64::from_be_bytes([a, b, c, d, e, f, g, h])
        }
        _ => return Err(DecodeError::InvalidData),
    };
    // 负数表示空编辑（只延时，不含媒体数据）；本库不裁。
    Ok(media_time.max(0))
}

/// `moof`：仅接受匹配当前音轨的单个 `traf`；其余 `traf` 按 C-56 拒绝。
fn parse_moof(cur: &mut Cursor<'_>, head: &BoxHead, raw: &mut RawTrack) -> Result<(), DecodeError> {
    let mut matched = false;
    for_each_child(cur, head, |cur, child| match &child.typ {
        b"traf" => {
            if matched {
                return Err(DecodeError::InvalidData);
            }
            parse_traf(cur, &child, raw, head.start)?;
            matched = true;
            Ok(())
        }
        _ => cur.skip_body(&child),
    })?;
    if !matched {
        return Err(DecodeError::Unsupported);
    }
    Ok(())
}

/// `traf`：`tfhd`/`tfdt`/`trun`；多个 `trun` 各当作一个 chunk 写入 `RawTrack`。
fn parse_traf(
    cur: &mut Cursor<'_>,
    head: &BoxHead,
    raw: &mut RawTrack,
    moof_start: u64,
) -> Result<(), DecodeError> {
    let mut tfhd: Option<Tfhd> = None;
    let mut tfdt: Option<(u64, u64)> = None;
    let mut data_cursor: Option<u64> = None;
    for_each_child(cur, head, |cur, child| match &child.typ {
        b"tfhd" => {
            if tfhd.is_some() {
                return Err(DecodeError::InvalidData);
            }
            let body = cur.read_body(&child, 64)?;
            let h = parse_tfhd(&body)?;
            if h.track_id != raw.track_id {
                return Err(DecodeError::Unsupported);
            }
            tfhd = Some(h);
            Ok(())
        }
        b"tfdt" => {
            if tfdt.is_some() {
                return Err(DecodeError::InvalidData);
            }
            let body = cur.read_body(&child, 32)?;
            let t = parse_tfdt(&body)?;
            if let Some((last_t, last_units)) = raw.tfdt_last {
                let delta = raw
                    .frag_units
                    .checked_sub(last_units)
                    .ok_or(DecodeError::InvalidData)?;
                let expected = last_t.checked_add(delta).ok_or(DecodeError::InvalidData)?;
                if t != expected {
                    return Err(DecodeError::InvalidData);
                }
            }
            tfdt = Some((t, raw.frag_units));
            Ok(())
        }
        b"trun" => {
            let h = tfhd.as_ref().ok_or(DecodeError::InvalidData)?;
            let trex = raw.trex.ok_or(DecodeError::Unsupported)?;
            parse_trun(cur, h, &trex, raw, moof_start, &mut data_cursor)
        }
        _ => cur.skip_body(&child),
    })?;
    if let Some((t, units)) = tfdt {
        raw.tfdt_last = Some((t, units));
    }
    Ok(())
}

/// `tfhd` 定长字段。
fn parse_tfhd(body: &[u8]) -> Result<Tfhd, DecodeError> {
    let flags = be_u32(body, 0)? & 0x00FF_FFFF;
    let track_id = be_u32(body, 4)?;
    let mut at = 8usize;
    let mut out = Tfhd {
        track_id,
        base_data_offset: None,
        default_duration: None,
        default_size: None,
    };
    if flags & 0x1 != 0 {
        out.base_data_offset = Some(be_u64(body, at)?);
        at += 8;
    }
    if flags & 0x2 != 0 {
        let _ = be_u32(body, at)?;
        at += 4;
    }
    if flags & 0x8 != 0 {
        out.default_duration = Some(be_u32(body, at)?);
        at += 4;
    }
    if flags & 0x10 != 0 {
        out.default_size = Some(be_u32(body, at)?);
        at += 4;
    }
    if flags & 0x20 != 0 {
        let _ = be_u32(body, at)?;
    }
    Ok(out)
}

/// `tfdt`（v0/v1）。
fn parse_tfdt(body: &[u8]) -> Result<u64, DecodeError> {
    match body.first().copied().ok_or(DecodeError::InvalidData)? {
        0 => Ok(u64::from(be_u32(body, 4)?)),
        1 => be_u64(body, 4),
        _ => Err(DecodeError::InvalidData),
    }
}

/// `trun`：流式读样本字段（不整段分配），追加 `sizes`/`stts`/`chunks`/`stsc`。
fn parse_trun(
    cur: &mut Cursor<'_>,
    tfhd: &Tfhd,
    trex: &TrexDefaults,
    raw: &mut RawTrack,
    moof_start: u64,
    data_cursor: &mut Option<u64>,
) -> Result<(), DecodeError> {
    let mut hdr = [0u8; 8];
    cur.read_bytes(&mut hdr)?;
    let version = hdr[0];
    if version > 1 {
        return Err(DecodeError::InvalidData);
    }
    let flags = be_u32(&hdr, 0)? & 0x00FF_FFFF;
    let count = be_u32(&hdr, 4)?;
    if count == 0 {
        return Err(DecodeError::InvalidData);
    }
    let count_usize = usize::try_from(count).map_err(|_| DecodeError::LimitExceeded)?;
    if count_usize > MAX_SAMPLES as usize
        || raw.sizes.len().saturating_add(count_usize) > MAX_SAMPLES as usize
    {
        return Err(DecodeError::LimitExceeded);
    }
    let mut data_offset: Option<i64> = None;
    if flags & 0x1 != 0 {
        let mut b = [0u8; 4];
        cur.read_bytes(&mut b)?;
        data_offset = Some(i64::from(be_i32(&b, 0)?));
    }
    if flags & 0x4 != 0 {
        let mut b = [0u8; 4];
        cur.read_bytes(&mut b)?;
    }
    let default_duration = tfhd
        .default_duration
        .filter(|&d| d != 0)
        .or(if trex.duration != 0 {
            Some(trex.duration)
        } else {
            None
        });
    let default_size = tfhd.default_size.filter(|&s| s != 0).or(if trex.size != 0 {
        Some(trex.size)
    } else {
        None
    });
    let base = tfhd.base_data_offset.unwrap_or(moof_start);
    let start = match data_offset {
        Some(off) => {
            let v = i128::from(base) + i128::from(off);
            if v < 0 || v > i128::from(u64::MAX) {
                return Err(DecodeError::InvalidData);
            }
            u64::try_from(v).map_err(|_| DecodeError::InvalidData)?
        }
        // 首 trun 必须给 data_offset；后续 trun 可顺序衔接（09 C-56）。
        None => (*data_cursor).ok_or(DecodeError::Unsupported)?,
    };
    let chunk_no = u32::try_from(raw.chunks.len().saturating_add(1))
        .map_err(|_| DecodeError::LimitExceeded)?;
    raw.chunks.push(start);
    raw.stsc.push((chunk_no, count));
    let mut end = start;
    let mut added_units = 0u64;
    for _ in 0..count {
        let duration = if flags & 0x100 != 0 {
            read_u32(cur)?
        } else {
            default_duration.ok_or(DecodeError::InvalidData)?
        };
        let size = if flags & 0x200 != 0 {
            read_u32(cur)?
        } else {
            default_size.ok_or(DecodeError::InvalidData)?
        };
        if flags & 0x400 != 0 {
            let _ = read_u32(cur)?;
        }
        if flags & 0x800 != 0 {
            let _ = read_u32(cur)?;
        }
        push_stts(raw, duration)?;
        raw.sizes.push(size);
        end = end
            .checked_add(u64::from(size))
            .ok_or(DecodeError::LimitExceeded)?;
        added_units = added_units
            .checked_add(u64::from(duration))
            .ok_or(DecodeError::LimitExceeded)?;
    }
    raw.frag_units = raw
        .frag_units
        .checked_add(added_units)
        .ok_or(DecodeError::LimitExceeded)?;
    *data_cursor = Some(end);
    Ok(())
}

/// 从游标读 4 字节大端 `u32`。
fn read_u32(cur: &mut Cursor<'_>) -> Result<u32, DecodeError> {
    let mut b = [0u8; 4];
    cur.read_bytes(&mut b)?;
    be_u32(&b, 0)
}

/// 追加 `stts` 段；相邻相同 delta 合并，避免每样本一项。
fn push_stts(raw: &mut RawTrack, delta: u32) -> Result<(), DecodeError> {
    if let Some(last) = raw.stts.last_mut() {
        if last.1 == delta {
            last.0 = last.0.checked_add(1).ok_or(DecodeError::InvalidData)?;
            return Ok(());
        }
    }
    if raw.stts.len() >= MAX_ENTRIES as usize {
        return Err(DecodeError::LimitExceeded);
    }
    raw.stts.push((1, delta));
    Ok(())
}

/// `tkhd` 的 `track_ID`（fMP4 用它匹配 `trex` 与 `tfhd`）。
fn parse_tkhd(body: &[u8]) -> Result<u32, DecodeError> {
    let version = body.first().copied().ok_or(DecodeError::InvalidData)?;
    match version {
        0 => be_u32(body, 12),
        1 => be_u32(body, 20),
        _ => Err(DecodeError::InvalidData),
    }
}

/// `mdhd` 的 `timescale`。
fn parse_mdhd(body: &[u8]) -> Result<u32, DecodeError> {
    let version = body.first().copied().ok_or(DecodeError::InvalidData)?;
    match version {
        0 => be_u32(body, 12),
        1 => be_u32(body, 20),
        _ => Err(DecodeError::InvalidData),
    }
}

/// `stsd`：条目必须恰好一个，且是 `mp4a` 或 `alac`。
fn parse_stsd(body: &[u8]) -> Result<Mp4Codec, DecodeError> {
    let count = be_u32(body, 4)?;
    if count != 1 {
        // 多条目（多编解码配置）本轮不做（09 C-50 第 3 项）。
        return Err(DecodeError::Unsupported);
    }
    let entry_at = 8usize;
    let entry_size =
        usize::try_from(be_u32(body, entry_at)?).map_err(|_| DecodeError::InvalidData)?;
    if entry_size < SAMPLE_ENTRY_PREFIX {
        return Err(DecodeError::InvalidData);
    }
    let entry_end = entry_at
        .checked_add(entry_size)
        .ok_or(DecodeError::InvalidData)?;
    let entry = body
        .get(entry_at..entry_end)
        .ok_or(DecodeError::InvalidData)?;
    let typ = entry.get(4..8).ok_or(DecodeError::InvalidData)?;
    // channelcount / samplesize 在定长前缀里，`alac` 以 cookie 为准。
    match typ {
        b"mp4a" => parse_mp4a_entry(entry),
        b"alac" => parse_alac_entry(entry),
        _ => Err(DecodeError::Unsupported),
    }
}

/// `mp4a` 条目：子盒里找 `esds`，解析出 `AudioSpecificConfig`。
fn parse_mp4a_entry(entry: &[u8]) -> Result<Mp4Codec, DecodeError> {
    let mut at = SAMPLE_ENTRY_PREFIX;
    while at + 8 <= entry.len() {
        let size = usize::try_from(be_u32(entry, at)?).map_err(|_| DecodeError::InvalidData)?;
        if size < 8 {
            return Err(DecodeError::InvalidData);
        }
        let end = at.checked_add(size).ok_or(DecodeError::InvalidData)?;
        let typ = entry.get(at + 4..at + 8).ok_or(DecodeError::InvalidData)?;
        if typ == b"esds" {
            let body = entry.get(at + 8..end).ok_or(DecodeError::InvalidData)?;
            let asc = parse_esds(body)?;
            return parse_asc(&asc);
        }
        at = end;
    }
    Err(DecodeError::Unsupported)
}

/// `alac` 条目：子盒 `alac` 里 24 字节 cookie（前 4 字节 version/flags）。
fn parse_alac_entry(entry: &[u8]) -> Result<Mp4Codec, DecodeError> {
    let mut at = SAMPLE_ENTRY_PREFIX;
    while at + 8 <= entry.len() {
        let size = usize::try_from(be_u32(entry, at)?).map_err(|_| DecodeError::InvalidData)?;
        if size < 8 {
            return Err(DecodeError::InvalidData);
        }
        let end = at.checked_add(size).ok_or(DecodeError::InvalidData)?;
        let typ = entry.get(at + 4..at + 8).ok_or(DecodeError::InvalidData)?;
        if typ == b"alac" {
            let body = entry.get(at + 12..end).ok_or(DecodeError::InvalidData)?;
            if body.len() < ALAC_COOKIE_LEN {
                return Err(DecodeError::InvalidData);
            }
            let cookie = body
                .get(..ALAC_COOKIE_LEN)
                .ok_or(DecodeError::InvalidData)?;
            return parse_alac_cookie(cookie).map(Mp4Codec::Alac);
        }
        at = end;
    }
    Err(DecodeError::Unsupported)
}

/// `esds` 盒体：跳过 version/flags，按描述符树找 `DecoderSpecificInfo`（tag 0x05）。
fn parse_esds(body: &[u8]) -> Result<Vec<u8>, DecodeError> {
    let mut out = None;
    scan_descs(body, 4, body.len(), 0, &mut out)?;
    out.ok_or(DecodeError::Unsupported)
}

/// 描述符长度（7 位续长，最多 4 字节）。
fn desc_len(buf: &[u8], at: usize) -> Result<(usize, usize), DecodeError> {
    let mut i = at;
    let mut len = 0usize;
    for _ in 0..4 {
        let b = *buf.get(i).ok_or(DecodeError::InvalidData)?;
        i += 1;
        len = (len << 7) | usize::from(b & 0x7F);
        if b & 0x80 == 0 {
            return Ok((len, i));
        }
    }
    Err(DecodeError::InvalidData)
}

/// 顺序扫描述符；`0x03`/`0x04` 递归子描述符，`0x05` 取 payload。
fn scan_descs(
    buf: &[u8],
    start: usize,
    end: usize,
    depth: u8,
    out: &mut Option<Vec<u8>>,
) -> Result<(), DecodeError> {
    if depth > 4 {
        return Err(DecodeError::InvalidData);
    }
    let mut at = start;
    while at < end {
        let tag = *buf.get(at).ok_or(DecodeError::InvalidData)?;
        let (len, payload) = desc_len(buf, at + 1)?;
        let body_end = payload.checked_add(len).ok_or(DecodeError::InvalidData)?;
        if body_end > end {
            return Err(DecodeError::InvalidData);
        }
        match tag {
            0x03 => {
                // ES_Descriptor：ES_ID(2) + flags(1)；flags 高 3 位本库不接。
                let flags = *buf.get(payload + 2).ok_or(DecodeError::InvalidData)?;
                if flags & 0xE0 != 0 {
                    return Err(DecodeError::Unsupported);
                }
                scan_descs(buf, payload + 3, body_end, depth + 1, out)?;
            }
            0x04 => {
                // DecoderConfigDescriptor：13 字节定长前缀，之后是子描述符。
                let oti = *buf.get(payload).ok_or(DecodeError::InvalidData)?;
                if oti != 0x40 {
                    // 只有 MPEG-4 Audio（0x40）在本轮范围内。
                    return Err(DecodeError::Unsupported);
                }
                let sub = payload.checked_add(13).ok_or(DecodeError::InvalidData)?;
                if sub > body_end {
                    return Err(DecodeError::InvalidData);
                }
                scan_descs(buf, sub, body_end, depth + 1, out)?;
            }
            0x05 => {
                let asc = buf.get(payload..body_end).ok_or(DecodeError::InvalidData)?;
                *out = Some(asc.to_vec());
            }
            _ => {}
        }
        at = body_end;
    }
    Ok(())
}

/// `AudioSpecificConfig`（ISO/IEC 14496-3）：LC 核心（AOT=2）、显式 SBR（AOT=5）与
/// HE-AACv2（AOT=29）。核心采样率/声道配置在前，AOT=5/29 随后读扩展采样率与内嵌 LC AOT。
/// `frameLengthFlag==0`、`channel_config ∈ {1,2}`；其他 AOT 仍 `aac_profile_unsupported`。
fn parse_asc(asc: &[u8]) -> Result<Mp4Codec, DecodeError> {
    let mut br = BitReader::new(asc);
    let object_type = br.read(5)? as u8;
    if object_type == 31 {
        return Err(DecodeError::AacProfileUnsupported);
    }
    if !matches!(object_type, 2 | 5 | 29) {
        return Err(DecodeError::AacProfileUnsupported);
    }
    let sampling_index = br.read(4)? as u8;
    let sample_rate = SAMPLE_RATES
        .get(usize::from(sampling_index))
        .copied()
        .ok_or(DecodeError::Unsupported)?;
    let channels = br.read(4)? as u8;
    if channels != 1 && channels != 2 {
        return Err(DecodeError::Unsupported);
    }
    let mut sbr_signaled = false;
    let mut ps_signaled = false;
    if object_type == 5 || object_type == 29 {
        let ext_index = br.read(4)? as u8;
        let ext_rate = SAMPLE_RATES
            .get(usize::from(ext_index))
            .copied()
            .ok_or(DecodeError::Unsupported)?;
        if ext_rate != sample_rate.saturating_mul(2) {
            // 当前 SBR 上采样恒为 2×；扩展率不匹配不做猜测。
            return Err(DecodeError::Unsupported);
        }
        let nested = br.read(5)? as u8;
        if nested != 2 {
            return Err(DecodeError::AacProfileUnsupported);
        }
        sbr_signaled = true;
        ps_signaled = object_type == 29;
    }
    if br.read(1)? != 0 {
        // frameLengthFlag == 1：960 样点帧，本库所有表按 1024 标定。
        return Err(DecodeError::Unsupported);
    }
    if br.read(1)? != 0 {
        // dependsOnCoreCoder == 1。
        return Err(DecodeError::Unsupported);
    }
    if br.read(1)? != 0 {
        // extensionFlag == 1。
        return Err(DecodeError::Unsupported);
    }
    if object_type == 2 {
        // 配置层信令（09 C-51 v4 §四 #4/#5）：GASpecificConfig 之后的 syncExtensionType
        // 0x2B7 → extensionAudioObjectType=5 → sbrPresentFlag=1；0x548 + psPresent=1 同属 PS 信令。
        sbr_signaled = asc_sync_ext_signals_sbr(&mut br, &mut ps_signaled);
    }
    Ok(Mp4Codec::AacLc(AacLcConfig {
        sample_rate,
        sampling_index,
        channels,
        sbr_signaled,
        ps_signaled,
    }))
}

/// ASC 配置层 SBR 信令：`syncExtensionType == 0x2B7` 且 `extensionAudioObjectType == 5`
/// 且 `sbrPresentFlag == 1`（其后若跟 `0x548` + `psPresentFlag=1` 同属此类；PS 在 SBR 之后）。
/// 位不够读即视为无该信令，不升级成错误。
fn asc_sync_ext_signals_sbr(br: &mut BitReader<'_>, ps_signaled: &mut bool) -> bool {
    if br.read(11) != Ok(0x2B7) {
        return false;
    }
    if br.read(5) != Ok(5) {
        return false;
    }
    if br.read(1) != Ok(1) {
        return false;
    }
    // sbrPresentFlag=1 后跟 4 位 extensionSamplingFrequencyIndex；其后可选 0x548 + psPresentFlag。
    if br.read(4).is_err() {
        return true;
    }
    if br.read(11) == Ok(0x548) && br.read(1) == Ok(1) {
        *ps_signaled = true;
    }
    true
}

/// ALAC magic cookie（24 字节大端）。
fn parse_alac_cookie(c: &[u8]) -> Result<AlacConfig, DecodeError> {
    let frame_length = be_u32(c, 0)?;
    let bit_depth = *c.get(5).ok_or(DecodeError::InvalidData)?;
    let pb = *c.get(6).ok_or(DecodeError::InvalidData)?;
    let mb = *c.get(7).ok_or(DecodeError::InvalidData)?;
    let kb = *c.get(8).ok_or(DecodeError::InvalidData)?;
    let channels = *c.get(9).ok_or(DecodeError::InvalidData)?;
    let max_run = be_u16(c, 10)?;
    let max_frame_bytes = be_u32(c, 12)?;
    let avg_bit_rate = be_u32(c, 16)?;
    let sample_rate = be_u32(c, 20)?;
    if frame_length == 0 || sample_rate == 0 {
        return Err(DecodeError::InvalidData);
    }
    if bit_depth != 16 && bit_depth != 24 {
        // 20/32 bit 先拒（09 C-50 第 6 项）。
        return Err(DecodeError::Unsupported);
    }
    if channels != 1 && channels != 2 {
        return Err(DecodeError::Unsupported);
    }
    Ok(AlacConfig {
        frame_length,
        bit_depth,
        pb,
        mb,
        kb,
        channels,
        max_run,
        max_frame_bytes,
        avg_bit_rate,
        sample_rate,
    })
}

/// `stts`：`(count, delta)` 段表。
fn parse_stts(body: &[u8]) -> Result<Vec<(u32, u32)>, DecodeError> {
    let count = be_u32(body, 4)?;
    if count > MAX_ENTRIES {
        return Err(DecodeError::LimitExceeded);
    }
    let mut out =
        Vec::with_capacity(usize::try_from(count).map_err(|_| DecodeError::LimitExceeded)?);
    for i in 0..count {
        let at = 8 + 8 * usize::try_from(i).map_err(|_| DecodeError::InvalidData)?;
        out.push((be_u32(body, at)?, be_u32(body, at + 4)?));
    }
    Ok(out)
}

/// `stsc`：`(first_chunk, samples_per_chunk)` 段表（1 基）。
fn parse_stsc(body: &[u8]) -> Result<Vec<(u32, u32)>, DecodeError> {
    let count = be_u32(body, 4)?;
    if count > MAX_ENTRIES {
        return Err(DecodeError::LimitExceeded);
    }
    let mut out =
        Vec::with_capacity(usize::try_from(count).map_err(|_| DecodeError::LimitExceeded)?);
    for i in 0..count {
        let at = 8 + 12 * usize::try_from(i).map_err(|_| DecodeError::InvalidData)?;
        out.push((be_u32(body, at)?, be_u32(body, at + 4)?));
    }
    Ok(out)
}

/// `stsz`：`(count, 每样本字节数)`。
fn parse_stsz(body: &[u8]) -> Result<(u32, Vec<u32>), DecodeError> {
    let uniform = be_u32(body, 4)?;
    let count = be_u32(body, 8)?;
    if count > MAX_SAMPLES {
        return Err(DecodeError::LimitExceeded);
    }
    let n = usize::try_from(count).map_err(|_| DecodeError::LimitExceeded)?;
    let mut sizes = Vec::with_capacity(n);
    if uniform != 0 {
        sizes.resize(n, uniform);
        return Ok((count, sizes));
    }
    for i in 0..count {
        let at = 12 + 4 * usize::try_from(i).map_err(|_| DecodeError::InvalidData)?;
        sizes.push(be_u32(body, at)?);
    }
    Ok((count, sizes))
}

/// `stco`/`co64`：chunk 偏移表。
fn parse_chunks(body: &[u8], wide: bool) -> Result<Vec<u64>, DecodeError> {
    let count = be_u32(body, 4)?;
    if count > MAX_CHUNKS {
        return Err(DecodeError::LimitExceeded);
    }
    let mut out =
        Vec::with_capacity(usize::try_from(count).map_err(|_| DecodeError::LimitExceeded)?);
    for i in 0..count {
        let i = usize::try_from(i).map_err(|_| DecodeError::InvalidData)?;
        out.push(if wide {
            be_u64(body, 8 + 8 * i)?
        } else {
            u64::from(be_u32(body, 8 + 4 * i)?)
        });
    }
    Ok(out)
}

/// 4 字节类型码。
fn fourcc_at(buf: &[u8], at: usize) -> Result<FourCC, DecodeError> {
    let s = buf.get(at..).ok_or(DecodeError::InvalidData)?;
    let [a, b, c, d] = <[u8; 4]>::try_from(s.get(..4).ok_or(DecodeError::InvalidData)?)
        .map_err(|_| DecodeError::InvalidData)?;
    Ok([a, b, c, d])
}
