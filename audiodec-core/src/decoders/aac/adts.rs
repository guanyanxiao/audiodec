//! ADTS 容器层：帧同步与头解析（09 C-30 第 6 项）。
//!
//! 只负责把字节流切成一条条 `raw_data_block`，不解析 payload。
//! 异常帧语义按 09 C-30 第 6 项实测结论：
//! 单帧损坏丢该帧、长度错位重新同步、帧内截断正常结束且不补零、起点无同步字即 `Unsupported`。

use crate::error::DecodeError;

/// 不带 CRC 的头长度。
const HEADER_LEN: usize = 7;
/// 带 CRC 的头长度。
const HEADER_LEN_CRC: usize = 9;
/// 每个 `raw_data_block` 的样点数。
pub const SAMPLES_PER_BLOCK: u32 = 1024;
/// 丢帧后重新找同步字的最大扫描距离（09 C-30 第 6 项第 2 条）。
pub const MAX_RESYNC: usize = 64 * 1024;

/// 采样率表，索引 0..=12；13/14 保留，15 为 ADTS 禁用（显式频率）。
const SAMPLE_RATES: [u32; 13] = [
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

/// ADTS 帧迭代器：产出 `(帧起点, 头)`。
///
/// 起点必须是合法头（09 C-30 第 6 项第 4 条），否则构造失败；
/// 之后逐帧推进，帧长越界则丢该帧并按同步字重对齐，剩余不足一帧则结束。
pub struct AdtsFrames<'a> {
    buf: &'a [u8],
    pos: usize,
    first: bool,
}

impl<'a> AdtsFrames<'a> {
    /// 在 `buf` 起点必须能解析出头。
    pub fn new(buf: &'a [u8]) -> Result<Self, DecodeError> {
        parse_header(buf).map_err(|_| DecodeError::Unsupported)?;
        Ok(Self {
            buf,
            pos: 0,
            first: true,
        })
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
