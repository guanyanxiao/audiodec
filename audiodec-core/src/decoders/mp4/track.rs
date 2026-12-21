//! MP4 语义层（09 C-50）：`moov/trak/mdia/minf/stbl` 走查、`stsd`/`esds`/`alac` 配置、样本表。
//!
//! 只做容器：不碰 `mdat` 里的码流，`AAC` 的 `raw_data_block` 与 `ALAC` 帧都原样交给解码器。
//!
//! 支持范围（超出即 `Unsupported` / `InvalidData`，不做"猜着解"）：
//! - `mp4a` + `esds`：只认 AAC-LC（AOT=2）、`frameLengthFlag==0`、`channel_config ∈ {1,2}`；
//! - `alac`：24 字节 `ALACSpecificConfig`（magic cookie）；
//! - `stsc` 多段、多 chunk、`stco`/`co64`、`stts` 多段、`elst` 首项 `media_time`；
//! - `mdhd.timescale` 必须等于采样率（否则拼接不出整数帧，见 09 C-50 实现期收窄）；
//! - fragmented MP4（`moof`/`mvex`）先拒；CAF 里的 ALAC 不在本轮。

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

/// `ftyp` 允许的 major brand（容器认得即可，编解码另判）。
const BRANDS: [FourCC; 8] = [
    *b"isom", *b"iso2", *b"mp41", *b"mp42", *b"M4A ", *b"M4B ", *b"qt  ", *b"dash",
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
    /// ASC 配置层带 SBR 信令（syncExt 0x2B7 → AOT 5 → sbrPresentFlag=1，09 C-51 v4）。
    /// 探测层不看它（probe 仍报 MP4），`open` 期据此拒收。
    pub sbr_signaled: bool,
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

/// 解析期收集的原始表（`Probe` 模式下除 `codec` 外全为空）。
#[derive(Default)]
pub(crate) struct RawTrack {
    pub(crate) codec: Option<Mp4Codec>,
    pub(crate) timescale: u32,
    pub(crate) handler: Option<FourCC>,
    pub(crate) sample_count: u32,
    pub(crate) sizes: Vec<u32>,
    pub(crate) stts: Vec<(u32, u32)>,
    pub(crate) stsc: Vec<(u32, u32)>,
    pub(crate) chunks: Vec<u64>,
    pub(crate) media_time: i64,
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

/// 顶层走查：`ftyp` → `moov`（→ `mdat` 记录区间）。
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
    let mut mdat: Option<(u64, u64)> = None;
    let mut seen_ftyp = false;
    let mut seen_moov = false;
    while let Some(head) = cur.next_box(end)? {
        match &head.typ {
            b"ftyp" => {
                let body = cur.read_body(&head, MAX_LEAF)?;
                check_brand(&body)?;
                seen_ftyp = true;
            }
            b"moov" => {
                if !seen_ftyp {
                    // moov 之前没有 ftyp：不是本库认的 MP4 布局。
                    return Err(DecodeError::InvalidData);
                }
                parse_moov(&mut cur, &head, &mut raw, want_tables)?;
                seen_moov = true;
                if !seekable {
                    // 不可 seek：拿到 moov 就结束，不读 mdat（不做边下边解析）。
                    break;
                }
            }
            b"mdat" => {
                if !seen_moov && !seekable {
                    // moov 在 mdat 之后且源不可 seek（09 C-50 第 5 项）。
                    return Err(DecodeError::Unsupported);
                }
                mdat = Some((head.body_start, head.end()));
                cur.skip_body(&head)?;
            }
            b"moof" | b"mvex" | b"styp" => {
                // fragmented MP4：先拒（09 C-50 第 5 项）。
                return Err(DecodeError::Unsupported);
            }
            _ => cur.skip_body(&head)?,
        }
        if head.end() >= end {
            break;
        }
    }
    if !seen_moov {
        return Err(DecodeError::InvalidData);
    }
    // chunk 偏移必须落在 mdat 内（mdat 未读到时不校验，见 docs 口径）。
    if let Some((start, stop)) = mdat {
        for &off in &raw.chunks {
            if off < start || off >= stop {
                return Err(DecodeError::InvalidData);
            }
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

/// `moov`：`mvhd`（跳过）、`mvex`（拒）、`trak`（找 `soun` 轨）。
fn parse_moov(
    cur: &mut Cursor<'_>,
    head: &BoxHead,
    raw: &mut RawTrack,
    want_tables: bool,
) -> Result<(), DecodeError> {
    let found = core::cell::Cell::new(false);
    let mut track = RawTrack::default();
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
        b"mvex" => Err(DecodeError::Unsupported),
        _ => cur.skip_body(&child),
    })?;
    if !found.get() {
        return Err(DecodeError::Unsupported);
    }
    *raw = track;
    Ok(())
}

/// `trak`：`edts/elst`（priming）、`mdia`。
fn parse_trak(
    cur: &mut Cursor<'_>,
    head: &BoxHead,
    raw: &mut RawTrack,
    want_tables: bool,
) -> Result<(), DecodeError> {
    for_each_child(cur, head, |cur, child| match &child.typ {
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

/// `AudioSpecificConfig`：LC 核心（AOT=2），以及 AOT=29（HE-AACv2：外层扩展采样率 +
/// 内嵌 LC 核心配置，PS 由 AOT 显式信令）。AOT=5 维持 `he_aac_sbr_unsupported`；
/// 其他 AOT（Main/SSR/LTP 等）仍 `aac_profile_unsupported`。`frameLengthFlag==0`，
/// `channel_config ∈ {1,2}`（AOT=29 时为内嵌核心声道数，通常是 1）。
fn parse_asc(asc: &[u8]) -> Result<Mp4Codec, DecodeError> {
    let mut br = BitReader::new(asc);
    let object_type = br.read(5)? as u8;
    if object_type == 31 {
        return Err(DecodeError::AacProfileUnsupported);
    }
    if object_type == 5 {
        // 显式 SBR 配置（AOT=5）：当前 SBR 仅走 LC 核心 + syncExt/带内路径（09 C-51 v4 §五）。
        return Err(DecodeError::HeAacSbrUnsupported);
    }
    if object_type == 29 {
        // HE-AACv2（AOT=29）：extensionSamplingFrequencyIndex（4 位；15 → 24 位显式率），
        // 然后内嵌核心 audioObjectType（应为 2=LC），再走 GASpecificConfig。
        if br.read(4)? == 15 {
            br.read(24)?;
        }
        let nested = br.read(5)? as u8;
        if nested != 2 {
            return Err(DecodeError::AacProfileUnsupported);
        }
        return parse_ga_lc_tail(&mut br, true);
    }
    if object_type != 2 {
        return Err(DecodeError::AacProfileUnsupported);
    }
    parse_ga_lc_tail(&mut br, false)
}

/// GASpecificConfig（LC 核心）：采样率索引/声道配置/三个 flag，随后可选 syncExt。
fn parse_ga_lc_tail(br: &mut BitReader<'_>, force_sbr: bool) -> Result<Mp4Codec, DecodeError> {
    let sampling_index = br.read(4)? as u8;
    let sample_rate = SAMPLE_RATES
        .get(usize::from(sampling_index))
        .copied()
        .ok_or(DecodeError::Unsupported)?;
    let channels = br.read(4)? as u8;
    if channels != 1 && channels != 2 {
        return Err(DecodeError::Unsupported);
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
    // 配置层信令（09 C-51 v4 §四 #4/#5）：GASpecificConfig 之后的 syncExtensionType
    // 0x2B7 → extensionAudioObjectType=5 → sbrPresentFlag=1；0x548 + psPresent=1 同属 PS 信令。
    // 1.4.0 起 PS 正常解码：配置层只记 SBR 是否显式（决定链路采样率），不再据此拒收。
    let mut ps_signaled = false;
    let sync_sbr = asc_sync_ext_signals_sbr(br, &mut ps_signaled);
    let sbr_signaled = force_sbr || sync_sbr;
    Ok(Mp4Codec::AacLc(AacLcConfig {
        sample_rate,
        sampling_index,
        channels,
        sbr_signaled,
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
