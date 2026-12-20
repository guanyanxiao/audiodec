//! ADTS 容器层：帧同步与头解析（09 C-30 第 6 项）。
//!
//! 只负责把字节流切成一条条 `raw_data_block`，不解析 payload。
//! 异常帧语义按 09 C-30 第 6 项实测结论：
//! 单帧损坏丢该帧、长度错位重新同步、帧内截断正常结束且不补零、起点无同步字即 `Unsupported`。

use crate::error::DecodeError;

/// 不带 CRC 的头长度。
pub const HEADER_LEN: usize = 7;
/// 带 CRC 的头长度。
const HEADER_LEN_CRC: usize = 9;
/// 每个 `raw_data_block` 的样点数。
pub const SAMPLES_PER_BLOCK: u32 = 1024;
/// 丢帧后重新找同步字的最大扫描距离（09 C-30 第 6 项第 2 条）。
pub const MAX_RESYNC: usize = 64 * 1024;
/// 起点前导垃圾的最大扫描距离（09 C-30 第 6 项第 4 条，2026-12-17 裁定 B）。
///
/// 取值理由：ADTS 帧长上限 8192 字节，现实中的损坏前缀多是"丢了前几帧的头"或
/// 录制工具塞的私有标记，量级在几十字节到几 KB；64 KiB ≈ 8 个最大帧，再大则扫描
/// 成本上升而收益极低。调大/调小只改这一处。
pub const LEAD_IN_SCAN: usize = 64 * 1024;
/// ADTS 头允许的最小整帧长度（裸头 + 0 字节 payload 在规范上也不成立，取头长）。
const MIN_FRAME_LEN: usize = HEADER_LEN;
/// ADTS 头允许的最大整帧长度（`frame_length` 为 13 位）。
const MAX_FRAME_LEN: usize = 1 << 13;

/// 采样率表，索引 0..=12；13/14 保留，15 为 ADTS 禁用（显式频率）。
///
/// LATM 的 `AudioSpecificConfig` 用同一张表（09 C-48），故对 crate 内可见。
pub(crate) const SAMPLE_RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

/// ADTS 头（前 54 bit 的定长部分）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdtsHeader {
    /// MPEG-2 ADTS（`ID == 1`）；否则 MPEG-4。
    pub mpeg2: bool,
    /// 无 CRC。
    pub protection_absent: bool,
    /// object type（`profile + 1`；LC = 2）。
    pub object_type: u8,
    /// 采样率索引。
    pub sampling_index: u8,
    /// 采样率（Hz）。
    pub sample_rate: u32,
    /// 声道配置（0 表示由 PCE 描述）。
    pub channel_config: u8,
    /// 整帧字节数（含头与 CRC）。
    pub frame_len: usize,
    /// `number_of_raw_data_blocks_in_frame`（减一后的原值）。
    pub raw_blocks: u8,
}

impl AdtsHeader {
    /// 全零（未打开时占位）。
    pub const fn zero() -> Self {
        Self {
            mpeg2: false,
            protection_absent: true,
            object_type: 0,
            sampling_index: 0,
            sample_rate: 0,
            channel_config: 0,
            frame_len: 0,
            raw_blocks: 0,
        }
    }

    /// 头长度：7 或 9。
    pub const fn header_len(&self) -> usize {
        if self.protection_absent {
            HEADER_LEN
        } else {
            HEADER_LEN_CRC
        }
    }

    /// payload 字节数。
    pub const fn payload_len(&self) -> usize {
        self.frame_len - self.header_len()
    }

    /// 本帧样点数。
    pub const fn samples(&self) -> u32 {
        (self.raw_blocks as u32 + 1) * SAMPLES_PER_BLOCK
    }
}

/// 解析头；`raw` 至少 7 字节，`raw[..9]` 用于带 CRC 的情况。
#[allow(clippy::indexing_slicing)]
pub fn parse_header(raw: &[u8]) -> Result<AdtsHeader, DecodeError> {
    if raw.len() < HEADER_LEN {
        return Err(DecodeError::InvalidData);
    }
    if raw[0] != 0xFF || (raw[1] & 0xF6) != 0xF0 {
        return Err(DecodeError::InvalidData);
    }
    let protection_absent = (raw[1] & 1) != 0;
    let object_type = (raw[2] >> 6) + 1;
    let sampling_index = (raw[2] >> 2) & 0x0F;
    let sample_rate = SAMPLE_RATES
        .get(usize::from(sampling_index))
        .copied()
        .ok_or(DecodeError::Unsupported)?;
    let channel_config = ((raw[2] & 1) << 2) | (raw[3] >> 6);
    let frame_len =
        (usize::from(raw[3] & 0x03) << 11) | (usize::from(raw[4]) << 3) | usize::from(raw[5] >> 5);
    let header_len = if protection_absent {
        HEADER_LEN
    } else {
        HEADER_LEN_CRC
    };
    if frame_len < header_len {
        return Err(DecodeError::InvalidData);
    }
    Ok(AdtsHeader {
        mpeg2: (raw[1] & 0x08) != 0,
        protection_absent,
        object_type,
        sampling_index,
        sample_rate,
        channel_config,
        frame_len,
        raw_blocks: raw[6] & 0x03,
    })
}

/// `at` 处是否是同步字（含 layer 必须为 00 的校验）。
fn is_sync(buf: &[u8], at: usize) -> bool {
    match (buf.get(at), buf.get(at + 1)) {
        (Some(0xFF), Some(b)) => b & 0xF6 == 0xF0,
        _ => false,
    }
}

/// 该位置的头是否"首尾自洽"：帧长合法，且按其帧长定位到的下一位置
/// 要么是合法头，要么正好是流尾（单帧/截断到帧尾的文件）。
/// 只用来确认"跳过的前导垃圾后面确实是一帧"，不是解码判据。
fn head_is_self_consistent(buf: &[u8], at: usize, hdr: &AdtsHeader) -> bool {
    if hdr.frame_len < MIN_FRAME_LEN || hdr.frame_len > MAX_FRAME_LEN {
        return false;
    }
    let Some(next) = at.checked_add(hdr.frame_len) else {
        return false;
    };
    if next == buf.len() {
        return true;
    }
    if !is_sync(buf, next) {
        return false;
    }
    match buf.get(next..).map(parse_header) {
        Some(Ok(hdr2)) => (MIN_FRAME_LEN..=MAX_FRAME_LEN).contains(&hdr2.frame_len),
        _ => false,
    }
}

/// ADTS 帧迭代器：产出 `(帧起点, 头)`。
///
/// 构造时先在起点找合法头；起点不是头时，在 [`LEAD_IN_SCAN`] 内扫描首个
/// **首尾自洽**的头（09 C-30 第 6 项第 4 条，2026-12-17 裁定 B）：帧长 ∈ 头长..=8192，
/// 且按其帧长定位到的下一位置要么是合法头、要么正好是流尾。跳过的字节数可由
/// [`AdtsFrames::lead_in_skipped`] 取到，供上层记日志——不许静默跳过。
/// 之后逐帧推进，帧长越界则丢该帧并按同步字重对齐，剩余不足一帧则结束。
pub struct AdtsFrames<'a> {
    buf: &'a [u8],
    pos: usize,
    first: bool,
}

impl<'a> AdtsFrames<'a> {
    /// 起点通常是合法头；不是时在 `LEAD_IN_SCAN` 内跳过前导垃圾。
    ///
    /// 返回 `NotAac`：整条流（扫描窗口内）连同步字都没有；返回 `HeaderNotFound`：
    /// 有同步字但凑不出自洽的头。
    pub fn new(buf: &'a [u8]) -> Result<Self, DecodeError> {
        if parse_header(buf).is_ok() {
            return Ok(Self {
                buf,
                pos: 0,
                first: true,
            });
        }
        let limit = buf.len().min(LEAD_IN_SCAN);
        let mut saw_sync = false;
        let mut start = None;
        for at in 0..limit {
            if !is_sync(buf, at) {
                continue;
            }
            saw_sync = true;
            let Some(rest) = buf.get(at..) else { break };
            let Ok(hdr) = parse_header(rest) else {
                continue;
            };
            if head_is_self_consistent(buf, at, &hdr) {
                start = Some(at);
                break;
            }
        }
        let pos = match start {
            Some(at) => at,
            None if saw_sync => return Err(DecodeError::HeaderNotFound),
            None => return Err(DecodeError::NotAac),
        };
        Ok(Self {
            buf,
            pos,
            first: true,
        })
    }

    /// 起点被跳过的前导字节数（0 表示正常起点）。
    pub const fn lead_in_skipped(&self) -> usize {
        self.pos
    }

    /// 从 `pos` 起找下一个能解析的头。
    fn resync(&mut self) -> Option<usize> {
        let limit = self.pos.saturating_add(MAX_RESYNC).min(self.buf.len());
        for at in self.pos..limit {
            if is_sync(self.buf, at) && parse_header(self.buf.get(at..)?).is_ok() {
                self.pos = at;
                return Some(at);
            }
        }
        None
    }
}

impl Iterator for AdtsFrames<'_> {
    type Item = (usize, AdtsHeader);

    fn next(&mut self) -> Option<Self::Item> {
        let at = if self.first {
            self.first = false;
            self.pos
        } else {
            self.resync()?
        };
        let hdr = parse_header(self.buf.get(at..)?).ok()?;
        let end = at.checked_add(hdr.frame_len)?;
        if end > self.buf.len() {
            // 帧内截断：丢掉该帧，不补零、不输出静音（09 C-30 第 6 项第 3 条）。
            return None;
        }
        self.pos = end;
        Some((at, hdr))
    }
}
