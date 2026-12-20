//! FLAC 解码（07 第三编，RFC 9639）。
//!
//! 覆盖：STREAMINFO / SEEKTABLE、固定块与可变块、CONSTANT / VERBATIM / FIXED / LPC 子帧、
//! 左/侧 · 右/侧 · 中/侧声道还原、帧头 CRC-8 与帧尾 CRC-16（C-25）、unary/rice 防御上限。
//! 不做：MD5 全流校验（README 已声明）、`bps > 32`。
//!
//! Ogg 容器里的 FLAC 映射见 [`ogg`]（09 C-49）：容器只负责把字节拼成原生 FLAC 流，
//! 解码仍走本模块，逻辑零复制。

pub mod ogg;

pub use ogg::{OggFlacDecoder, OggFlacSource};

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::convert::{CastFrom, PcmS32};
use crate::decoders::{read_exact, skip, Decoder};
use crate::error::DecodeError;
use crate::format::{DecoderState, PcmFormat, SampleFormat};
use crate::source::{AudioSource, SeekFrom};

/// 元数据块数上限（07 3.1，CVE-2026-132857 教训）。
const MAX_METADATA_BLOCKS: u32 = 128;
/// SEEKTABLE 体积上限（A 账本内）。
const SEEKTABLE_MAX_BYTES: u64 = 256 * 1024;
/// 单次元数据块长度上限（T11：不得按头部声明直接分配）。
const METADATA_MAX_BYTES: u64 = 1 << 20;
/// unary 商上限（T27：位流读越界必须报错而不是补零）。
const MAX_UNARY: u32 = 1 << 20;
/// 单帧连续重同步次数上限（T23 口径：≤64KB 扫描）。
const MAX_RESYNC: u32 = 64 * 1024;
/// 单次位读取上限：32-bit 立体声的侧声道子帧位宽 = bps + 1 = 33（RFC 9639 §9.2.2，
/// 05 T19）；累加器本就是 `u64`，放宽到 33 无副作用。
const MAX_READ_BITS: u32 = 33;
/// 连续 CRC-16 失败丢弃帧上限。
const MAX_DROPPED: u32 = 32;
/// 子帧内 LPC 阶数上限。
const MAX_LPC_ORDER: usize = 32;

/// CRC-8 表（多项式 0x07，初值 0）。
const CRC8_TAB: [u8; 256] = crc8_table();
/// CRC-16 表（多项式 0x8005，初值 0）。
const CRC16_TAB: [u16; 256] = crc16_table();

#[allow(clippy::indexing_slicing)] // 表长固定 256，下标由 0..256 循环给出。
const fn crc8_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u8;
        let mut b = 0;
        while b < 8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
            b += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

#[allow(clippy::indexing_slicing)] // 同上。
const fn crc16_table() -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut b = 0;
        while b < 8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
            b += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

/// 逐字节 CRC-8（帧头）。
fn crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for b in bytes {
        let idx = usize::from(crc ^ *b);
        crc = *CRC8_TAB.get(idx).unwrap_or(&0);
    }
    crc
}

/// 逐字节 CRC-16（整帧，不含 CRC 自身两字节）。
fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for b in bytes {
        let idx = usize::from((crc >> 8) ^ u16::from(*b));
        crc = (crc << 8) ^ *CRC16_TAB.get(idx).unwrap_or(&0);
    }
    crc
}

/// 锚点定位的读窗口：够装下 2–3 帧（192 kHz 立体声约 0.6 秒音频）。
const ANCHOR_WINDOW: usize = 256 << 10;
/// 锚点定位最多校准几轮（割线法）。
const ANCHOR_ROUNDS: usize = 4;
/// 一次探测的结果：窗口内 `≤ target` 的最近锚点、`> target` 的最近锚点。
type ProbeHit = (Option<(u64, u64)>, Option<(u64, u64)>);

/// 字节级解析出来的帧头，只用于定位，不参与解码。
struct RawHeader {
    /// 帧头总字节数（含 CRC-8）。
    len: usize,
    /// 本帧声明的块大小。
    blocksize: u64,
    /// 帧号（固定块大小）或绝对采样号（可变块大小）。
    number: u64,
    /// 帧号字段是不是绝对采样号。
    variable: bool,
}

impl RawHeader {
    /// 本帧起始采样号。
    ///
    /// 固定块大小流的帧号是“第几帧”，要乘块大小；乘数取 STREAMINFO 的 `max_block`，
    /// 不取本帧声明的 blocksize——末帧块大小会变小，用它会把采样号算小。
    fn sample(&self, info: &StreamInfo) -> u64 {
        if self.variable {
            self.number
        } else {
            self.number.saturating_mul(u64::from(info.max_block))
        }
    }
}

/// 只解析帧头：sync + 字段 + 编码的帧号 + CRC-8，且全部与 STREAMINFO 一致才认。
fn parse_raw_header(data: &[u8], info: &StreamInfo) -> Option<RawHeader> {
    if data.len() < 6 || *data.first()? != 0xFF || *data.get(1)? & 0xFE != 0xF8 {
        return None;
    }
    let variable = *data.get(1)? & 1 == 1;
    let bs_code = *data.get(2)? >> 4;
    let sr_code = *data.get(2)? & 0x0F;
    let ch_code = *data.get(3)? >> 4;
    let bps_code = (*data.get(3)? >> 1) & 0x07;
    if *data.get(3)? & 1 != 0 {
        return None;
    }

    // 帧号 / 采样号：UTF-8 变长编码。
    let mut i = 4usize;
    let first = *data.get(i)?;
    i += 1;
    let extra = match first {
        0x00..=0x7F => 0usize,
        0xC0..=0xDF => 1,
        0xE0..=0xEF => 2,
        0xF0..=0xF7 => 3,
        0xF8..=0xFB => 4,
        0xFC..=0xFD => 5,
        0xFE => 6,
        _ => return None,
    };
    let mask = [0x7Fu8, 0x1F, 0x0F, 0x07, 0x03, 0x01, 0x00]
        .get(extra)
        .copied()?;
    let mut number = u64::from(first & mask);
    for _ in 0..extra {
        let b = *data.get(i)?;
        if b & 0xC0 != 0x80 {
            return None;
        }
        number = (number << 6) | u64::from(b & 0x3F);
        i += 1;
    }

    let blocksize = match bs_code {
        0 => return None,
        1 => 192u64,
        2..=5 => 576u64 << (bs_code - 2),
        6 => {
            let b = *data.get(i)?;
            i += 1;
            u64::from(b) + 1
        }
        7 => {
            let b = data.get(i..i + 2)?;
            i += 2;
            u64::from(u16::from_be_bytes([*b.first()?, *b.get(1)?])) + 1
        }
        _ => 256u64 << (bs_code - 8),
    };

    let sample_rate = match sr_code {
        0 => info.sample_rate,
        1 => 88_200,
        2 => 176_400,
        3 => 192_000,
        4 => 8_000,
        5 => 16_000,
        6 => 22_050,
        7 => 24_000,
        8 => 32_000,
        9 => 44_100,
        10 => 48_000,
        11 => 96_000,
        12 => {
            let b = *data.get(i)?;
            i += 1;
            u32::from(b) * 1_000
        }
        13 => {
            let b = data.get(i..i + 2)?;
            i += 2;
            u32::from(u16::from_be_bytes([*b.first()?, *b.get(1)?]))
        }
        14 => {
            let b = data.get(i..i + 2)?;
            i += 2;
            u32::from(u16::from_be_bytes([*b.first()?, *b.get(1)?])) * 10
        }
        _ => return None,
    };
    // T20：帧头采样率必须与 STREAMINFO 相同。
    if sample_rate != info.sample_rate {
        return None;
    }

    let bits = match bps_code {
        0 => info.bits,
        1 => 8,
        2 => 12,
        3 => return None,
        4 => 16,
        5 => 20,
        6 => 24,
        _ => 32,
    };
    // T21：帧头位深必须与 STREAMINFO 相同。
    if bits != info.bits {
        return None;
    }

    let channels = match ch_code {
        0..=7 => ch_code + 1,
        8..=10 => 2,
        _ => return None,
    };
    if channels != info.channels {
        return None;
    }

    // 帧头 CRC-8：覆盖同步码到 CRC 前一字节（T31）。
    let want = *data.get(i)?;
    if crc8(data.get(..i)?) != want {
        return None;
    }
    Some(RawHeader {
        len: i + 1,
        blocksize,
        number,
        variable,
    })
}

/// 用已有锚点插值出 `target` 对应的字节偏移；锚点不足两个时先用整文件比例估。
fn interpolate_offset(anchors: &[(u64, u64)], target: u64, total: u64, audio_len: u64) -> u64 {
    let last = audio_len.saturating_sub(1);
    if anchors.len() < 2 {
        if total == 0 {
            return 0;
        }
        return audio_len
            .saturating_mul(target)
            .saturating_div(total)
            .min(last);
    }

    let mut lower = (0u64, 0u64);
    let mut upper: Option<(u64, u64)> = None;
    for &(sample, offset) in anchors {
        if sample <= target {
            lower = (sample, offset);
        } else {
            upper = Some((sample, offset));
            break;
        }
    }

    let guess = match upper {
        Some((s1, o1)) => {
            let span = s1.saturating_sub(lower.0);
            let num = o1.saturating_sub(lower.1).saturating_mul(target - lower.0);
            match num.checked_div(span) {
                Some(step) => lower.1.saturating_add(step),
                None => lower.1,
            }
        }
        // 目标在所有锚点之后：用最后两点的斜率外推。
        None => {
            let n = anchors.len();
            let (s0, o0) = anchors.get(n - 2).copied().unwrap_or((0, 0));
            let (s1, o1) = anchors.get(n - 1).copied().unwrap_or((0, 0));
            let span = s1.saturating_sub(s0);
            let num = o1
                .saturating_sub(o0)
                .saturating_mul(target.saturating_sub(s1));
            match num.checked_div(span) {
                Some(step) => o1.saturating_add(step),
                None => o1,
            }
        }
    };
    guess.min(last)
}

/// STREAMINFO 的必要字段（其余字段仅用于校验，不落库）。
#[derive(Clone, Copy)]
struct StreamInfo {
    max_block: u16,
    sample_rate: u32,
    channels: u8,
    bits: u8,
    /// `0` 表示未知。
    total: u64,
}

/// SEEKTABLE 中的有效点（占位点已丢弃）。
#[derive(Clone, Copy)]
struct SeekPoint {
    sample: u64,
    /// 相对第一个帧的字节偏移。
    offset: u64,
}

/// 帧级字节缓冲：`pos` 是当前帧起点，`bit` 是相对 `pos` 的比特偏移。
///
/// 不留任何格式知识；`fill` 的容量上界由 open 时按 C-06 预算算出。
struct FrameBuf {
    data: Vec<u8>,
    len: usize,
    pos: usize,
    bit: usize,
}

impl FrameBuf {
    fn new(cap: usize) -> Result<Self, DecodeError> {
        if cap == 0 {
            return Err(DecodeError::Internal);
        }
        let mut data: Vec<u8> = Vec::new();
        data.try_reserve_exact(cap)
            .map_err(|_| DecodeError::OutOfMemory)?;
        data.resize(cap, 0);
        Ok(Self {
            data,
            len: 0,
            pos: 0,
            bit: 0,
        })
    }

    fn reset(&mut self) {
        self.len = 0;
        self.pos = 0;
        self.bit = 0;
    }

    fn available(&self) -> usize {
        self.len.saturating_sub(self.pos)
    }

    fn compact(&mut self) {
        if self.pos == 0 {
            return;
        }
        let rest = self.available();
        if rest > 0 {
            self.data.copy_within(self.pos..self.len, 0);
        }
        self.len = rest;
        self.pos = 0;
    }

    /// 保证当前帧内已有 `need` 字节；`false` 表示源已 EOF。
    fn fill(&mut self, src: &mut dyn AudioSource, need: usize) -> Result<bool, DecodeError> {
        if self.available() >= need {
            return Ok(true);
        }
        // 单帧超过容量上界 → 码流损坏（合法码流不该越过 C-06 预算）。
        if need > self.data.len() {
            return Err(DecodeError::InvalidData);
        }
        // 不变量：帧内 `pos == 0`（帧尾与重同步后立刻 `compact`），
        // 因此这里不需要压缩——否则 `frame_start` 的绝对下标会失效，CRC-16 会算错窗口。
        debug_assert_eq!(self.pos, 0);
        while self.available() < need {
            let room = self.data.len().saturating_sub(self.len);
            if room == 0 {
                return Err(DecodeError::InvalidData);
            }
            let dst = self.data.get_mut(self.len..).ok_or(DecodeError::Internal)?;
            let n = src.read(dst).map_err(DecodeError::from_source)?;
            if n == 0 {
                return Ok(false);
            }
            self.len = self.len.saturating_add(n);
        }
        Ok(true)
    }

    /// 读 `n` 位无符号（`n ≤ MAX_READ_BITS`）。
    fn bits(&mut self, src: &mut dyn AudioSource, n: u32) -> Result<u64, DecodeError> {
        if n == 0 {
            return Ok(0);
        }
        if n > MAX_READ_BITS {
            return Err(DecodeError::Internal);
        }
        let end = self
            .bit
            .checked_add(n as usize)
            .ok_or(DecodeError::Internal)?;
        if !self.fill(src, end.div_ceil(8))? {
            // 帧内 EOF：截断的码流。
            return Err(DecodeError::InvalidData);
        }
        let mut acc: u64 = 0;
        let mut i = self.bit;
        while i < end {
            let idx = self.pos + i / 8;
            let byte = *self.data.get(idx).ok_or(DecodeError::Internal)?;
            let off = i % 8;
            let take = core::cmp::min(8 - off, end - i);
            let shift = 8 - off - take;
            let mask = ((1u16 << take) - 1) as u8;
            acc = (acc << take) | u64::from((byte >> shift) & mask);
            i += take;
        }
        self.bit = end;
        Ok(acc)
    }

    /// 读 `n` 位有符号（二补码）。
    fn signed(&mut self, src: &mut dyn AudioSource, n: u32) -> Result<i64, DecodeError> {
        let v = self.bits(src, n)?;
        if n == 0 {
            return Ok(0);
        }
        Ok(((v << (64 - n)) as i64) >> (64 - n))
    }

    /// 读 unary 码（前置 0 计数，读到 1 为止）。
    fn unary(&mut self, src: &mut dyn AudioSource) -> Result<u32, DecodeError> {
        let mut count: u32 = 0;
        loop {
            let need = self.bit / 8 + 1;
            if !self.fill(src, need)? {
                return Err(DecodeError::InvalidData);
            }
            let idx = self.pos + self.bit / 8;
            let off = self.bit % 8;
            let byte = *self.data.get(idx).ok_or(DecodeError::Internal)?;
            let region = byte & (((1u16 << (8 - off)) - 1) as u8);
            if region != 0 {
                // 区域内最高置位之前还有几个 0：`leading_zeros` 就是从最高位起的 0 计数，
                // 减去本字节已消费的 `off` 位即所求（掩码保证最高置位不低于 `off`）。
                let zeros = region.leading_zeros().saturating_sub(off as u32);
                self.bit += zeros as usize + 1;
                return Ok(count + zeros);
            }
            self.bit += 8 - off;
            count += (8 - off) as u32;
            if count > MAX_UNARY {
                return Err(DecodeError::InvalidData);
            }
        }
    }

    /// 对齐到字节边界（FLAC 用 0 填充，不校验填充值）。
    fn align(&mut self) {
        let rem = self.bit % 8;
        if rem != 0 {
            self.bit += 8 - rem;
        }
    }

    /// 当前比特位置对应的绝对字节下标。
    fn byte_index(&self) -> usize {
        self.pos + self.bit / 8
    }
}

/// 帧头解析结果。
#[derive(Clone, Copy)]
struct FrameHeader {
    blocksize: usize,
    /// 原始声道分配码（0..=10）。
    assignment: u8,
    /// 帧头声明的位深（已与 STREAMINFO 校验一致）。
    bits: u8,
    /// 帧头 CRC-8 是否匹配。
    crc8_ok: bool,
}

/// 解析帧头并校验 CRC-8；任何不自洽一律 `InvalidData`（交由上层重同步）。
fn parse_frame_header(
    src: &mut dyn AudioSource,
    buf: &mut FrameBuf,
    info: &StreamInfo,
    frames_cap: usize,
) -> Result<FrameHeader, DecodeError> {
    let b0 = buf.bits(src, 8)? as u8;
    let b1 = buf.bits(src, 8)? as u8;
    // 14 位同步码 + 保留位必须为 0。
    if b0 != 0xFF || b1 & 0xFE != 0xF8 {
        return Err(DecodeError::InvalidData);
    }
    let bs_code = buf.bits(src, 4)? as u8;
    let sr_code = buf.bits(src, 4)? as u8;
    let ch_code = buf.bits(src, 4)? as u8;
    let bps_code = buf.bits(src, 3)? as u8;
    if buf.bits(src, 1)? != 0 {
        return Err(DecodeError::InvalidData);
    }
    let start = buf.pos;

    // 帧号/样本号：UTF-8 变长编码，只校验结构，不使用其值。
    let first = buf.bits(src, 8)? as u8;
    let extra = match first {
        0x00..=0x7F => 0usize,
        0xC0..=0xDF => 1,
        0xE0..=0xEF => 2,
        0xF0..=0xF7 => 3,
        0xF8..=0xFB => 4,
        0xFC..=0xFD => 5,
        0xFE => 6,
        _ => return Err(DecodeError::InvalidData),
    };
    let mut i = 0usize;
    while i < extra {
        if buf.bits(src, 8)? as u8 & 0xC0 != 0x80 {
            return Err(DecodeError::InvalidData);
        }
        i += 1;
    }

    let blocksize = match bs_code {
        0 => return Err(DecodeError::InvalidData),
        1 => 192usize,
        2..=5 => 576usize << (bs_code - 2),
        6 => buf.bits(src, 8)? as usize + 1,
        7 => buf.bits(src, 16)? as usize + 1,
        _ => 256usize << (bs_code - 8),
    };

    let sample_rate = match sr_code {
        0 => info.sample_rate,
        1 => 88_200,
        2 => 176_400,
        3 => 192_000,
        4 => 8_000,
        5 => 16_000,
        6 => 22_050,
        7 => 24_000,
        8 => 32_000,
        9 => 44_100,
        10 => 48_000,
        11 => 96_000,
        12 => u32::from(buf.bits(src, 8)? as u8) * 1_000,
        13 => buf.bits(src, 16)? as u32,
        14 => buf.bits(src, 16)? as u32 * 10,
        _ => return Err(DecodeError::InvalidData),
    };
    // T20：帧头非零采样率必须与 STREAMINFO 相同。
    if sample_rate != info.sample_rate {
        return Err(DecodeError::InvalidData);
    }

    let bits = match bps_code {
        0 => info.bits,
        1 => 8,
        2 => 12,
        3 => return Err(DecodeError::InvalidData),
        4 => 16,
        5 => 20,
        6 => 24,
        _ => 32,
    };
    // T21：帧头位深必须与 STREAMINFO 相同。
    if bits != info.bits {
        return Err(DecodeError::InvalidData);
    }

    let assignment = ch_code;
    let channels = match ch_code {
        0..=7 => usize::from(ch_code) + 1,
        8..=10 => 2,
        _ => return Err(DecodeError::InvalidData),
    };
    if channels != usize::from(info.channels) {
        return Err(DecodeError::InvalidData);
    }
    if blocksize > frames_cap {
        return Err(DecodeError::InvalidData);
    }

    // 帧头 CRC-8：覆盖同步码到 CRC 前一字节（T31）。
    buf.align();
    let hdr_end = buf.byte_index();
    let want = buf.bits(src, 8)? as u8;
    let crc8_ok = crc8(buf.data.get(start..hdr_end).unwrap_or(&[])) == want;
    Ok(FrameHeader {
        blocksize,
        assignment,
        bits,
        crc8_ok,
    })
}

/// 读一个子帧，写入 `out`（长度 = blocksize）。
fn decode_subframe(
    src: &mut dyn AudioSource,
    buf: &mut FrameBuf,
    out: &mut [i64],
    frame_bits: u8,
    side: bool,
) -> Result<(), DecodeError> {
    let _pad = buf.bits(src, 1)?;
    let stype = buf.bits(src, 6)? as u8;
    let wasted_flag = buf.bits(src, 1)?;
    let wasted = if wasted_flag == 1 {
        buf.unary(src)? + 1
    } else {
        0
    };
    let full = u32::from(frame_bits) + u32::from(side);
    if wasted >= full {
        return Err(DecodeError::InvalidData);
    }
    let bps = full - wasted;
    let n = out.len();

    if stype == 0 {
        let v = buf.signed(src, bps)?;
        for s in out.iter_mut() {
            *s = v;
        }
    } else if stype == 1 {
        for s in out.iter_mut() {
            *s = buf.signed(src, bps)?;
        }
    } else if stype & 0x20 != 0 {
        let order = usize::from(stype & 0x1F) + 1;
        if order > MAX_LPC_ORDER || order > n {
            return Err(DecodeError::InvalidData);
        }
        let mut i = 0usize;
        while i < order {
            let v = buf.signed(src, bps)?;
            *out.get_mut(i).ok_or(DecodeError::Internal)? = v;
            i += 1;
        }
        let precision = buf.bits(src, 4)? as u32;
        if precision == 0b1111 {
            return Err(DecodeError::InvalidData);
        }
        let precision = precision + 1;
        // shift 为 5 位有符号：负值表示左移。
        let shift = buf.signed(src, 5)?;
        let mut coeffs = [0i64; MAX_LPC_ORDER];
        let mut j = 0usize;
        while j < order {
            let v = buf.signed(src, precision)?;
            *coeffs.get_mut(j).ok_or(DecodeError::Internal)? = v;
            j += 1;
        }
        read_residual(src, buf, out, order, n)?;
        let sh = i32::try_from(shift).map_err(|_| DecodeError::InvalidData)?;
        let mut i = order;
        while i < n {
            let mut sum: i64 = 0;
            let mut j = 0usize;
            while j < order {
                let c = *coeffs.get(j).ok_or(DecodeError::Internal)?;
                let s = *out.get(i - 1 - j).ok_or(DecodeError::Internal)?;
                sum = sum.wrapping_add(c.wrapping_mul(s));
                j += 1;
            }
            let pred = if sh >= 0 {
                sum >> sh
            } else {
                let k = (-sh) as u32;
                match sum.checked_shl(k) {
                    Some(v) => v,
                    None => {
                        if sum < 0 {
                            i64::MIN
                        } else {
                            i64::MAX
                        }
                    }
                }
            };
            let cur = *out.get(i).ok_or(DecodeError::Internal)?;
            *out.get_mut(i).ok_or(DecodeError::Internal)? = cur.wrapping_add(pred);
            i += 1;
        }
    } else if stype & 0x08 != 0 {
        let order = usize::from(stype & 0x07);
        if order > 4 || order > n {
            return Err(DecodeError::InvalidData);
        }
        let mut i = 0usize;
        while i < order {
            let v = buf.signed(src, bps)?;
            *out.get_mut(i).ok_or(DecodeError::Internal)? = v;
            i += 1;
        }
        read_residual(src, buf, out, order, n)?;
        let mut i = order;
        while i < n {
            // order 0 没有前值可取，必须先排除，否则 `out[i - 1]` 在 i == 0 时下溢。
            // 预测式按 2 的补码模运算求值（overflow-checks 打开，必须显式 wrapping）。
            let pred = if order == 0 {
                0
            } else {
                let p1 = *out.get(i - 1).ok_or(DecodeError::Internal)?;
                match order {
                    1 => p1,
                    2 => {
                        let p2 = *out.get(i - 2).ok_or(DecodeError::Internal)?;
                        p1.wrapping_mul(2).wrapping_sub(p2)
                    }
                    3 => {
                        let p2 = *out.get(i - 2).ok_or(DecodeError::Internal)?;
                        let p3 = *out.get(i - 3).ok_or(DecodeError::Internal)?;
                        p1.wrapping_mul(3)
                            .wrapping_sub(p2.wrapping_mul(3))
                            .wrapping_add(p3)
                    }
                    _ => {
                        let p2 = *out.get(i - 2).ok_or(DecodeError::Internal)?;
                        let p3 = *out.get(i - 3).ok_or(DecodeError::Internal)?;
                        let p4 = *out.get(i - 4).ok_or(DecodeError::Internal)?;
                        p1.wrapping_mul(4)
                            .wrapping_sub(p2.wrapping_mul(6))
                            .wrapping_add(p3.wrapping_mul(4))
                            .wrapping_sub(p4)
                    }
                }
            };
            let cur = *out.get(i).ok_or(DecodeError::Internal)?;
            *out.get_mut(i).ok_or(DecodeError::Internal)? = cur.wrapping_add(pred);
            i += 1;
        }
    } else {
        return Err(DecodeError::InvalidData);
    }

    if wasted > 0 {
        for s in out.iter_mut() {
            *s = s.wrapping_shl(wasted);
        }
    }
    Ok(())
}

/// 读残差并写入 `out[order..]`（分区的 Rice 编码，method 0/1）。
fn read_residual(
    src: &mut dyn AudioSource,
    buf: &mut FrameBuf,
    out: &mut [i64],
    order: usize,
    n: usize,
) -> Result<(), DecodeError> {
    let method = buf.bits(src, 2)? as u8;
    let (param_bits, escape) = match method {
        0 => (4u32, 0x0Fu32),
        1 => (5u32, 0x1Fu32),
        _ => return Err(DecodeError::InvalidData),
    };
    let po = buf.bits(src, 4)? as u32;
    let partitions = 1usize << po;
    if partitions > n || !n.is_multiple_of(partitions) {
        return Err(DecodeError::InvalidData);
    }
    let per = n / partitions;
    let mut idx = order;
    let mut p = 0usize;
    while p < partitions {
        let count = if p == 0 {
            per.checked_sub(order).ok_or(DecodeError::InvalidData)?
        } else {
            per
        };
        let param = buf.bits(src, param_bits)? as u32;
        if param == escape {
            // 逃逸：5 位原值位宽，按定宽有符号读。
            let raw = buf.bits(src, 5)? as u32;
            let mut i = 0usize;
            while i < count {
                let v = if raw == 0 { 0 } else { buf.signed(src, raw)? };
                *out.get_mut(idx).ok_or(DecodeError::Internal)? = v;
                idx += 1;
                i += 1;
            }
        } else {
            let mut i = 0usize;
            while i < count {
                let q = buf.unary(src)?;
                let r = buf.bits(src, param)?;
                let u = (u64::from(q) << param) | r;
                let v = ((u >> 1) as i64) ^ (-((u & 1) as i64));
                *out.get_mut(idx).ok_or(DecodeError::Internal)? = v;
                idx += 1;
                i += 1;
            }
        }
        p += 1;
    }
    Ok(())
}

/// 按 `blocksize × channels` 给出允许的 blocksize 上限（07 3.6 / C-06）。
const fn block_cap(channels: u8) -> u16 {
    match channels {
        0..=2 => 32_768,
        3..=4 => 16_384,
        5..=6 => 8_192,
        _ => 4_096,
    }
}

/// 单帧解码结果。
enum FrameOutcome {
    /// 成功解出一帧。
    Frame { blocksize: usize },
    /// 帧尾 CRC-16 不匹配，该帧 PCM 丢弃（C-25）。
    Dropped,
    /// 源已到末尾。
    Eof,
}

/// FLAC 解码器。
pub struct FlacDecoder {
    state: DecoderState,
    src: Option<Box<dyn AudioSource + Send>>,
    buf: Option<FrameBuf>,
    info: StreamInfo,
    fmt: PcmFormat,
    seektable: Vec<SeekPoint>,
    frames_cap: usize,
    audio_offset: u64,
    /// 已交付帧数。
    pos: u64,
    /// 当前已解码块的起始帧号。
    block_start: u64,
    /// 当前块帧数（0 表示没有已解码块）。
    block_frames: usize,
    /// 当前块内下一个待交付的帧下标。
    cursor: usize,
    /// 子帧解码工作区（声道优先，`channels × frames_cap`）。
    work: Vec<i64>,
    /// 交织输出（`frames_cap × channels`，已左对齐到 32 bit）。
    out: Vec<i32>,
    /// 帧 CRC 严格模式（T31，默认开）。
    strict_crc: bool,
    /// CRC 失败计数（仅诊断，不阻断）。
    crc_errors: u64,
}

impl Default for FlacDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FlacDecoder {
    /// 构造空解码器（`Closed`）。
    pub fn new() -> Self {
        Self {
            state: DecoderState::Closed,
            src: None,
            buf: None,
            info: StreamInfo {
                max_block: 0,
                sample_rate: 0,
                channels: 0,
                bits: 0,
                total: 0,
            },
            fmt: PcmFormat::EMPTY,
            seektable: Vec::new(),
            frames_cap: 0,
            audio_offset: 0,
            pos: 0,
            block_start: 0,
            block_frames: 0,
            cursor: 0,
            work: Vec::new(),
            out: Vec::new(),
            strict_crc: true,
            crc_errors: 0,
        }
    }

    /// 设置 CRC 严格模式；关闭后只统计不丢弃（T31）。
    pub fn set_strict_crc(&mut self, strict: bool) {
        self.strict_crc = strict;
    }

    /// 累计 CRC 失败次数（诊断用）。
    pub fn crc_error_count(&self) -> u64 {
        self.crc_errors
    }

    fn reset_all(&mut self) {
        self.state = DecoderState::Closed;
        self.src = None;
        self.buf = None;
        self.fmt = PcmFormat::EMPTY;
        self.seektable = Vec::new();
        self.work = Vec::new();
        self.out = Vec::new();
        self.frames_cap = 0;
        self.audio_offset = 0;
        self.pos = 0;
        self.block_start = 0;
        self.block_frames = 0;
        self.cursor = 0;
        self.info.max_block = 0;
        self.info.sample_rate = 0;
        self.info.channels = 0;
        self.info.bits = 0;
        self.info.total = 0;
    }

    fn ensure_open(&self) -> Result<(), DecodeError> {
        match self.state {
            DecoderState::Opened => Ok(()),
            DecoderState::Poisoned => Err(DecodeError::Internal),
            DecoderState::Closed => Err(DecodeError::NotOpen),
        }
    }

    /// 解析 `fLaC` + 元数据块，建立 STREAMINFO / SEEKTABLE 与预分配缓冲。
    fn parse_open(&mut self, src: &mut dyn AudioSource) -> Result<(), DecodeError> {
        let mut magic = [0u8; 4];
        read_exact(src, &mut magic)?;
        if magic != *b"fLaC" {
            return Err(DecodeError::Unsupported);
        }

        let file_len = src.len_hint();
        let mut info: Option<StreamInfo> = None;
        let mut seektable: Vec<SeekPoint> = Vec::new();
        let mut blocks: u32 = 0;

        loop {
            if blocks >= MAX_METADATA_BLOCKS {
                return Err(DecodeError::LimitExceeded);
            }
            blocks += 1;

            let mut head = [0u8; 4];
            read_exact(src, &mut head)?;
            let last = head.first().copied().unwrap_or(0) & 0x80 != 0;
            let kind = head.first().copied().unwrap_or(0) & 0x7F;
            let len = u64::from(head.get(1).copied().unwrap_or(0)) << 16
                | u64::from(head.get(2).copied().unwrap_or(0)) << 8
                | u64::from(head.get(3).copied().unwrap_or(0));

            // T11：长度不得超过文件剩余字节。
            if let Some(total) = file_len {
                let remaining = total.saturating_sub(src.position());
                if len > remaining {
                    return Err(DecodeError::InvalidData);
                }
            }

            if blocks == 1 && kind != 0 {
                // STREAMINFO 必须是第一块（07 3.2）。
                return Err(DecodeError::InvalidData);
            }

            match kind {
                0 => {
                    if len != 34 {
                        return Err(DecodeError::InvalidData);
                    }
                    let mut body = [0u8; 34];
                    read_exact(src, &mut body)?;
                    info = Some(parse_streaminfo(&body)?);
                }
                3 => {
                    if !len.is_multiple_of(18) {
                        return Err(DecodeError::InvalidData);
                    }
                    if len > SEEKTABLE_MAX_BYTES {
                        return Err(DecodeError::LimitExceeded);
                    }
                    let count = usize::try_from(len / 18).map_err(|_| DecodeError::Internal)?;
                    let mut body: Vec<u8> = Vec::new();
                    body.try_reserve_exact(count * 18)
                        .map_err(|_| DecodeError::OutOfMemory)?;
                    body.resize(count * 18, 0);
                    read_exact(src, &mut body)?;
                    seektable = parse_seektable(&body)?;
                }
                _ => {
                    if len > METADATA_MAX_BYTES {
                        return Err(DecodeError::LimitExceeded);
                    }
                    skip(src, len)?;
                }
            }

            if last {
                break;
            }
        }

        let info = info.ok_or(DecodeError::InvalidData)?;
        let channels = usize::from(info.channels);
        let frames_cap = usize::from(info.max_block);
        if channels == 0 || frames_cap == 0 {
            return Err(DecodeError::InvalidData);
        }

        // 帧缓冲上界：最坏情况 VERBATIM 全量 + 头部余量。
        let byte_cap = frames_cap
            .checked_mul(channels)
            .and_then(|v| v.checked_mul(4))
            .and_then(|v| v.checked_add(8 * 1024))
            .ok_or(DecodeError::LimitExceeded)?;
        let mut work: Vec<i64> = Vec::new();
        work.try_reserve_exact(frames_cap * channels)
            .map_err(|_| DecodeError::OutOfMemory)?;
        work.resize(frames_cap * channels, 0);
        let mut out: Vec<i32> = Vec::new();
        out.try_reserve_exact(frames_cap * channels)
            .map_err(|_| DecodeError::OutOfMemory)?;
        out.resize(frames_cap * channels, 0);

        self.buf = Some(FrameBuf::new(byte_cap)?);
        self.info = info;
        self.frames_cap = frames_cap;
        self.work = work;
        self.out = out;
        self.seektable = seektable;
        self.audio_offset = src.position();
        self.pos = 0;
        self.block_start = 0;
        self.block_frames = 0;
        self.cursor = 0;
        self.crc_errors = 0;
        self.fmt = PcmFormat {
            sample_rate: info.sample_rate,
            channels: info.channels,
            bits_per_sample: info.bits,
            valid_bits: info.bits,
            sample_format: SampleFormat::Int,
            // FLAC 的声道布局由声道数隐式规定，没有等价 mask。
            channel_mask: None,
        };
        Ok(())
    }

    /// 解一帧；成功时把交织 PCM 写进 `self.out`。
    fn decode_frame(&mut self) -> Result<FrameOutcome, DecodeError> {
        let frames_cap = self.frames_cap;
        let channels = usize::from(self.info.channels);
        let bits = self.info.bits;
        let info = self.info;
        let strict_crc = self.strict_crc;

        // 本作用域只借用 `src` / `buf` / `work` 三个字段，结束后再动 `out`。
        let (assignment, blocksize, dropped) = {
            let src = self.src.as_mut().ok_or(DecodeError::Internal)?;
            let buf = self.buf.as_mut().ok_or(DecodeError::Internal)?;

            if !buf.fill(&mut **src, 1)? {
                return Ok(FrameOutcome::Eof);
            }
            let frame_start = buf.pos;
            let hdr = parse_frame_header(&mut **src, buf, &info, frames_cap)?;

            // T31：帧头 CRC-8 不匹配 → 该帧作废并重同步；关掉严谨模式只统计。
            if !hdr.crc8_ok {
                self.crc_errors = self.crc_errors.saturating_add(1);
                if strict_crc {
                    return Err(DecodeError::InvalidData);
                }
            }

            let assignment = hdr.assignment;
            let blocksize = hdr.blocksize;
            let frame_bits = hdr.bits;
            let side_pair = assignment >= 8;

            // 逐声道解码子帧：侧声道多 1 bit（T19）。
            let mut ch = 0usize;
            while ch < channels {
                // 侧声道（多 1 bit）：LEFT_SIDE/MID_SIDE 是 ch1，RIGHT_SIDE 是 ch0（RFC 9639）。
                let side =
                    side_pair && ((assignment == 9 && ch == 0) || (assignment != 9 && ch == 1));
                let base = ch * frames_cap;
                let region = self
                    .work
                    .get_mut(base..base + blocksize)
                    .ok_or(DecodeError::Internal)?;
                decode_subframe(&mut **src, buf, region, frame_bits, side)?;
                ch += 1;
            }

            buf.align();
            let frame_end = buf.byte_index();
            let want16 = buf.bits(&mut **src, 16)? as u16;
            let calc16 = crc16(buf.data.get(frame_start..frame_end).unwrap_or(&[]));
            // 消费整帧（含 CRC-16 两字节）。
            buf.pos = frame_end + 2;
            buf.bit = 0;
            if buf.pos > buf.len {
                return Err(DecodeError::InvalidData);
            }
            buf.compact();

            // T31：帧尾 CRC-16 不匹配 → 该帧 PCM 不输出，记诊断后继续。
            let dropped = if calc16 != want16 {
                self.crc_errors = self.crc_errors.saturating_add(1);
                strict_crc
            } else {
                false
            };
            (assignment, blocksize, dropped)
        };

        if dropped {
            return Ok(FrameOutcome::Dropped);
        }

        self.restore_channels(assignment, channels, blocksize, bits)?;
        Ok(FrameOutcome::Frame { blocksize })
    }

    /// 声道还原 + 钳位 + 左对齐到 32 bit，写入 `self.out`。
    fn restore_channels(
        &mut self,
        assignment: u8,
        channels: usize,
        blocksize: usize,
        bits: u8,
    ) -> Result<(), DecodeError> {
        let stride = self.frames_cap;
        let shift = 32u32 - u32::from(bits);
        let half = 1i64 << (u32::from(bits) - 1);
        let (min, max) = (-half, half - 1);
        let clamp = |v: i64| -> i32 {
            let c = if v < min {
                min
            } else if v > max {
                max
            } else {
                v
            };
            (c as i32) << shift
        };

        let mut i = 0usize;
        while i < blocksize {
            let dst = i * channels;
            if assignment >= 8 {
                let c0 = *self.work.get(i).ok_or(DecodeError::Internal)?;
                let c1 = *self.work.get(stride + i).ok_or(DecodeError::Internal)?;
                let (l, r) = match assignment {
                    // 左/侧：ch1 是 L-R。
                    8 => (c0, c0.wrapping_sub(c1)),
                    // 右/侧：ch0 是 R-L。
                    9 => (c1.wrapping_add(c0), c1),
                    // 中/侧。
                    _ => {
                        let mid = (c0 << 1) | (c1 & 1);
                        ((mid + c1) >> 1, (mid - c1) >> 1)
                    }
                };
                *self.out.get_mut(dst).ok_or(DecodeError::Internal)? = clamp(l);
                *self.out.get_mut(dst + 1).ok_or(DecodeError::Internal)? = clamp(r);
            } else {
                let mut ch = 0usize;
                while ch < channels {
                    let v = *self
                        .work
                        .get(ch * stride + i)
                        .ok_or(DecodeError::Internal)?;
                    *self.out.get_mut(dst + ch).ok_or(DecodeError::Internal)? = clamp(v);
                    ch += 1;
                }
            }
            i += 1;
        }
        Ok(())
    }

    /// 解出下一块；`false` 表示流已结束。
    /// 当前读游标相对首帧的字节偏移（扣除 `FrameBuf` 的预读）。
    fn frame_offset(&self) -> Result<u64, DecodeError> {
        let src = self.src.as_ref().ok_or(DecodeError::Internal)?;
        let buf = self.buf.as_ref().ok_or(DecodeError::Internal)?;
        let absolute = src.position().saturating_sub(buf.available() as u64);
        Ok(absolute.saturating_sub(self.audio_offset))
    }

    fn load_block(&mut self) -> Result<bool, DecodeError> {
        let mut dropped = 0u32;
        let mut resync = 0u32;
        loop {
            match self.decode_frame() {
                Ok(FrameOutcome::Frame { blocksize }) => {
                    self.block_start = self.pos;
                    self.block_frames = blocksize;
                    self.cursor = 0;
                    return Ok(true);
                }
                Ok(FrameOutcome::Dropped) => {
                    dropped += 1;
                    if dropped > MAX_DROPPED {
                        return Err(DecodeError::InvalidData);
                    }
                }
                Ok(FrameOutcome::Eof) => {
                    self.block_frames = 0;
                    self.cursor = 0;
                    return Ok(false);
                }
                Err(DecodeError::InvalidData) => {
                    resync += 1;
                    if resync > MAX_RESYNC {
                        return Err(DecodeError::InvalidData);
                    }
                    if !self.skip_byte()? {
                        return Ok(false);
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// 重同步：丢弃 1 字节重新找同步码（T23）。
    fn skip_byte(&mut self) -> Result<bool, DecodeError> {
        let src = self.src.as_mut().ok_or(DecodeError::Internal)?;
        let buf = self.buf.as_mut().ok_or(DecodeError::Internal)?;
        buf.bit = 0;
        if !buf.fill(&mut **src, 2)? {
            return Ok(false);
        }
        buf.pos += 1;
        buf.compact();
        Ok(true)
    }

    /// 三路共用的解码循环：内部样本已左对齐 32 bit，直接复用 `PcmS32` 换算。
    fn fill<T>(&mut self, out: &mut [T]) -> Result<usize, DecodeError>
    where
        T: CastFrom<PcmS32> + Copy,
    {
        let channels = usize::from(self.info.channels);
        if channels == 0 {
            return Err(DecodeError::Internal);
        }
        let cap_frames = out.len() / channels;
        if cap_frames == 0 {
            return Err(DecodeError::InvalidArg);
        }

        let mut done = 0usize;
        while done < cap_frames {
            if self.cursor == self.block_frames && !self.load_block()? {
                break;
            }
            let avail = self.block_frames - self.cursor;
            let want = core::cmp::min(avail, cap_frames - done);
            let start = self.cursor * channels;
            let end = start + want * channels;
            let slice = self.out.get(start..end).ok_or(DecodeError::Internal)?;
            let dst = out
                .get_mut(done * channels..)
                .and_then(|s| s.get_mut(..want * channels))
                .ok_or(DecodeError::Internal)?;
            for (cell, s) in dst.iter_mut().zip(slice.iter()) {
                *cell = T::cast(PcmS32(*s));
            }
            self.cursor += want;
            done += want;
            self.pos = self.block_start + self.cursor as u64;
        }
        Ok(done * channels)
    }

    /// 选出 `sample ≤ target` 的最近 seek 点。
    fn pick_seekpoint(&self, target: u64) -> Option<SeekPoint> {
        if self.seektable.is_empty() {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = self.seektable.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            match self.seektable.get(mid) {
                Some(p) if p.sample <= target => lo = mid + 1,
                _ => hi = mid,
            }
        }
        if lo == 0 {
            None
        } else {
            self.seektable.get(lo - 1).copied()
        }
    }

    /// 把读游标移到 `(sample, offset)` 那一帧，并清空全部残留状态（T3）。
    fn goto_frame(&mut self, sample: u64, offset: u64) -> Result<(), DecodeError> {
        let abs = self
            .audio_offset
            .checked_add(offset)
            .ok_or(DecodeError::InvalidArg)?;
        self.src
            .as_mut()
            .ok_or(DecodeError::Internal)?
            .seek(SeekFrom::Start(abs))
            .map_err(DecodeError::from_source)?;
        if let Some(buf) = self.buf.as_mut() {
            buf.reset();
        }
        self.pos = sample;
        self.block_start = sample;
        self.block_frames = 0;
        self.cursor = 0;
        Ok(())
    }

    /// 从当前位置往前解到 `target`，返回实际落点。
    fn advance_to(&mut self, target: u64) -> Result<u64, DecodeError> {
        while self.pos < target {
            if !self.load_block()? {
                break;
            }
            let next = self.block_start + self.block_frames as u64;
            if target < next {
                self.cursor = usize::try_from(target - self.block_start)
                    .map_err(|_| DecodeError::Internal)?;
                self.pos = target;
                break;
            }
            self.block_frames = 0;
            self.cursor = 0;
            self.pos = next;
        }
        Ok(self.pos)
    }

    /// 在 `guess` 前后读一段窗口，返回窗口内可信帧头里
    /// “起始采样号 ≤ target 的最大者”与“> target 的最小者”。
    ///
    /// 可信 = 帧头自洽（sync / CRC-8 / 位深 / 采样率 / 声道与 STREAMINFO 一致）
    /// 且紧邻的下一帧帧号连续——单靠 CRC-8 不够，这条才把伪同步压到可忽略。
    fn probe_anchor(&mut self, guess: u64, audio_len: u64, target: u64) -> Option<ProbeHit> {
        // 往回退半窗再读：否则猜点刚好落在帧中间时，窗口里全是“猜点之后”的帧，
        // 找不到 start ≤ target 的那一帧，白白多跑几轮。
        let start = guess.saturating_sub((ANCHOR_WINDOW / 2) as u64);
        if start >= audio_len {
            return None;
        }
        let want = core::cmp::min(ANCHOR_WINDOW as u64, audio_len - start) as usize;
        let mut window: Vec<u8> = Vec::new();
        window.try_reserve_exact(want).ok()?;
        window.resize(want, 0);
        let abs = self.audio_offset.checked_add(start)?;
        let src = self.src.as_mut()?;
        src.seek(SeekFrom::Start(abs)).ok()?;
        let mut filled = 0usize;
        while filled < want {
            let n = src.read(window.get_mut(filled..)?).ok()?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        window.truncate(filled);

        let info = self.info;
        let mut below: Option<(u64, u64)> = None;
        let mut above: Option<(u64, u64)> = None;
        let mut i = 0usize;
        while i + 6 <= window.len() {
            let Some(h) = parse_raw_header(window.get(i..)?, &info) else {
                i += 1;
                continue;
            };
            let sample = h.sample(&info);
            let mut j = i + h.len;
            let mut neighbour_ok = false;
            while j + 6 <= window.len() {
                if let Some(next) = parse_raw_header(window.get(j..)?, &info) {
                    neighbour_ok = next.sample(&info) == sample.saturating_add(h.blocksize);
                    break;
                }
                j += 1;
            }
            if neighbour_ok {
                let found = (sample, start + i as u64);
                if sample <= target {
                    if below.map(|b| found.0 > b.0).unwrap_or(true) {
                        below = Some(found);
                    }
                } else if above.map(|a| found.0 < a.0).unwrap_or(true) {
                    above = Some(found);
                }
            }
            i += 1;
        }
        Some((below, above))
    }

    /// 锚点定位：不解码，靠帧号把“猜的位置”校准成精确采样号，最多 `ANCHOR_ROUNDS` 轮。
    ///
    /// 只决定“从哪一帧开始解”，最终落点仍由 [`Self::advance_to`] 给出，
    /// 因此这条路径不会带来位置误差，只影响等待时长；即使校准不理想，
    /// 返回的也是 `≤ target` 的最近锚点，最坏等于原来的线性解码，不会更差。
    fn anchor_seek(&mut self, target: u64) -> Option<(u64, u64)> {
        let info = self.info;
        if info.total == 0 {
            return None;
        }
        let file_len = self.src.as_ref()?.len_hint()?;
        let audio_len = file_len.checked_sub(self.audio_offset)?;
        if audio_len == 0 {
            return None;
        }

        // 端点：首帧 + 已有索引点（索引点是解码计数得来的，绝对可信），供插值使用。
        let mut anchors: Vec<(u64, u64)> = Vec::new();
        anchors.try_reserve(self.seektable.len() + 4).ok()?;
        anchors.push((0, 0));
        anchors.extend(self.seektable.iter().map(|p| (p.sample, p.offset)));
        anchors.sort_unstable_by_key(|p| p.0);
        anchors.dedup_by_key(|p| p.0);

        let near = 2 * u64::from(info.max_block);
        let mut best: Option<(u64, u64)> = None;
        let mut last_guess = u64::MAX;
        for _ in 0..ANCHOR_ROUNDS {
            let guess = interpolate_offset(&anchors, target, info.total, audio_len);
            if guess == last_guess {
                break;
            }
            last_guess = guess;
            let Some((below, above)) = self.probe_anchor(guess, audio_len, target) else {
                break;
            };
            let mut progressed = false;
            if let Some(b) = below {
                if best.map(|x| b.0 > x.0).unwrap_or(true) {
                    best = Some(b);
                }
                anchors.push(b);
                progressed = true;
                if target.saturating_sub(b.0) <= near {
                    return Some(b);
                }
            }
            if let Some(a) = above {
                anchors.push(a);
                progressed = true;
            }
            if !progressed {
                break;
            }
            anchors.sort_unstable_by_key(|p| p.0);
            anchors.dedup_by_key(|p| p.0);
        }
        best
    }
}

impl Decoder for FlacDecoder {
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
        let seekable = self
            .src
            .as_ref()
            .ok_or(DecodeError::Internal)?
            .is_seekable();
        if !seekable {
            return Err(DecodeError::Unsupported);
        }
        // 越过末尾钳到末尾，不报错（02 4.4）。
        let target = if self.info.total == 0 {
            frame
        } else {
            frame.min(self.info.total)
        };

        // 已解码块内直接移动游标，不必回到数据源。
        if self.block_frames > 0
            && target >= self.block_start
            && target <= self.block_start + self.block_frames as u64
        {
            self.cursor =
                usize::try_from(target - self.block_start).map_err(|_| DecodeError::Internal)?;
            self.pos = target;
            return Ok(target);
        }

        // 定位优先级（包含关系，谁更“大”听谁的）：
        // 文件 SEEKTABLE / 自建索引点 > 帧头锚点 > 从首帧线性解码。
        if let Some(p) = self.pick_seekpoint(target) {
            self.goto_frame(p.sample, p.offset)?;
            return self.advance_to(target);
        }
        if let Some((sample, offset)) = self.anchor_seek(target) {
            self.goto_frame(sample, offset)?;
            match self.advance_to(target) {
                Ok(pos) => return Ok(pos),
                // 锚点只是“猜”出来的：这一帧解不动就退回线性，绝不把错位置交出去。
                Err(DecodeError::InvalidData) => {}
                Err(err) => return Err(err),
            }
        }
        self.goto_frame(0, 0)?;
        self.advance_to(target)
    }

    fn get_position(&self) -> u64 {
        self.pos
    }

    fn get_total_frames(&self) -> Option<u64> {
        if self.info.total == 0 {
            None
        } else {
            Some(self.info.total)
        }
    }

    fn get_pcm_format(&self) -> PcmFormat {
        self.fmt
    }

    fn build_seek_index(&mut self) -> Result<Vec<(u64, u64)>, DecodeError> {
        self.ensure_open()?;
        let seekable = self
            .src
            .as_ref()
            .ok_or(DecodeError::Internal)?
            .is_seekable();
        if !seekable {
            return Err(DecodeError::Unsupported);
        }

        // 回到第一个帧并清空已解码状态；本方法只在独立实例上跑，不会影响正在播放的实例。
        let audio_offset = self.audio_offset;
        let src = self.src.as_mut().ok_or(DecodeError::Internal)?;
        src.seek(SeekFrom::Start(audio_offset))
            .map_err(DecodeError::from_source)?;
        self.buf.as_mut().ok_or(DecodeError::Internal)?.reset();
        self.pos = 0;
        self.block_start = 0;
        self.block_frames = 0;
        self.cursor = 0;

        let mut points: Vec<(u64, u64)> = Vec::new();
        let mut resync = 0u32;
        loop {
            let offset = self.frame_offset()?;
            match self.decode_frame() {
                Ok(FrameOutcome::Frame { blocksize }) => {
                    if points.try_reserve(1).is_err() {
                        return Err(DecodeError::OutOfMemory);
                    }
                    points.push((self.pos, offset));
                    self.pos = self.pos.saturating_add(blocksize as u64);
                }
                // 帧尾 CRC 不匹配：该帧 PCM 已被丢弃，采样号不前进，索引里也不该有它。
                Ok(FrameOutcome::Dropped) => {}
                Ok(FrameOutcome::Eof) => break,
                Err(DecodeError::InvalidData) => {
                    resync += 1;
                    if resync > MAX_RESYNC || !self.skip_byte()? {
                        break;
                    }
                }
                Err(err) => return Err(err),
            }
        }
        Ok(points)
    }

    fn set_seek_index(&mut self, points: &[(u64, u64)]) {
        if points.is_empty() {
            return;
        }
        let mut merged: Vec<SeekPoint> = Vec::new();
        if merged
            .try_reserve(self.seektable.len().saturating_add(points.len()))
            .is_err()
        {
            return;
        }
        merged.extend(self.seektable.iter().copied());
        merged.extend(
            points
                .iter()
                .map(|&(sample, offset)| SeekPoint { sample, offset }),
        );
        merged.sort_unstable_by_key(|p| p.sample);
        merged.dedup_by_key(|p| p.sample);
        self.seektable = merged;
    }

    fn has_seek_index(&self) -> bool {
        !self.seektable.is_empty()
    }

    fn get_state(&self) -> DecoderState {
        self.state
    }

    fn close(&mut self) -> Result<(), DecodeError> {
        self.reset_all();
        Ok(())
    }
}

/// 解析 STREAMINFO（34 字节）。
fn parse_streaminfo(body: &[u8]) -> Result<StreamInfo, DecodeError> {
    if body.len() != 34 {
        return Err(DecodeError::InvalidData);
    }
    let min_block = u16::from_be_bytes([
        *body.first().ok_or(DecodeError::InvalidData)?,
        *body.get(1).ok_or(DecodeError::InvalidData)?,
    ]);
    let max_block = u16::from_be_bytes([
        *body.get(2).ok_or(DecodeError::InvalidData)?,
        *body.get(3).ok_or(DecodeError::InvalidData)?,
    ]);
    let packed = u64::from_be_bytes([
        *body.get(10).ok_or(DecodeError::InvalidData)?,
        *body.get(11).ok_or(DecodeError::InvalidData)?,
        *body.get(12).ok_or(DecodeError::InvalidData)?,
        *body.get(13).ok_or(DecodeError::InvalidData)?,
        *body.get(14).ok_or(DecodeError::InvalidData)?,
        *body.get(15).ok_or(DecodeError::InvalidData)?,
        *body.get(16).ok_or(DecodeError::InvalidData)?,
        *body.get(17).ok_or(DecodeError::InvalidData)?,
    ]);

    let sample_rate = (packed >> 44) as u32 & 0x000F_FFFF;
    let channels = (((packed >> 41) & 0x7) as u8) + 1;
    let bits = (((packed >> 36) & 0x1F) as u8) + 1;
    let total = packed & 0x0000_000F_FFFF_FFFF;

    // T20：STREAMINFO 的采样率为 0 才是真正的除零来源。
    if sample_rate == 0 {
        return Err(DecodeError::InvalidData);
    }
    if bits > 32 {
        return Err(DecodeError::Unsupported);
    }
    // RFC 9639：blocksize 合法区间 16..=65535，min ≤ max。
    if max_block < 16 || min_block < 16 || min_block > max_block {
        return Err(DecodeError::InvalidData);
    }
    // C-06：块大小 × 声道 超预算即拒绝，不静默降级。
    if max_block > block_cap(channels) {
        return Err(DecodeError::Unsupported);
    }

    Ok(StreamInfo {
        max_block,
        sample_rate,
        channels,
        bits,
        total,
    })
}

/// 解析 SEEKTABLE 内容（长度必为 18 的倍数），丢弃占位点。
fn parse_seektable(body: &[u8]) -> Result<Vec<SeekPoint>, DecodeError> {
    let count = body.len() / 18;
    let mut points: Vec<SeekPoint> = Vec::new();
    points
        .try_reserve_exact(count)
        .map_err(|_| DecodeError::OutOfMemory)?;
    let mut i = 0usize;
    while i < count {
        let base = i * 18;
        let sample = be_u64(body.get(base..base + 8).unwrap_or(&[]))?;
        let offset = be_u64(body.get(base + 8..base + 16).unwrap_or(&[]))?;
        // 占位点：sample == u64::MAX。
        if sample != u64::MAX {
            points.push(SeekPoint { sample, offset });
        }
        i += 1;
    }
    Ok(points)
}

fn be_u64(bytes: &[u8]) -> Result<u64, DecodeError> {
    if bytes.len() != 8 {
        return Err(DecodeError::InvalidData);
    }
    let mut arr = [0u8; 8];
    arr.copy_from_slice(bytes);
    Ok(u64::from_be_bytes(arr))
}
