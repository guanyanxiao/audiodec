//! Ogg 容器里的 FLAC 映射（09 C-49；RFC 3533 页层 + RFC 5334 映射）。
//!
//! 只做一件事：把 Ogg 页里的字节拼成一条**原生 FLAC 字节流**（`fLaC` + STREAMINFO + 帧），
//! 交给 [`FlacDecoder`]；解码逻辑零复制。
//!
//! 本模块负责的判据（C-49）：
//! 1. `OggS` + `version==0`；页 CRC-32（poly `0x04C11DB7`、初值 0、不反射、不终异或）必校验；
//! 2. 首包必须是 `0x7F "FLAC"` + major 1 + minor 0 + `u16` 头部包数 + `fLaC` + STREAMINFO；
//! 3. 每个音频包必须**起于 FLAC 帧同步**——帧跨包时后一包起于帧中间，必然不过此判据；
//! 4. 其余（Vorbis/Opus、chained 多流）一律 `Unsupported`。
//!
//! 不做：granule 参与判定（时长取 STREAMINFO，C-49 第 6 项按此收窄）、SEEKTABLE 透传。

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::decoders::Decoder;
use crate::error::{DecodeError, SourceError};
use crate::format::{DecoderState, PcmFormat};
use crate::source::{AudioSource, SeekFrom};

use super::FlacDecoder;

/// 页固定头长度（RFC 3533 §6）。
const HEADER_LEN: usize = 27;
/// 段表项数上限（一个字节）。
const MAX_SEGMENTS: usize = 255;
/// 单页体上限：255 段 × 255 字节。
const MAX_BODY: usize = MAX_SEGMENTS * 255;
/// 头部包数上限（防御：映射里这是 16 位字段）。
const MAX_HEADER_PACKETS: u16 = 64;
/// `OggS` 捕获模式。
const MAGIC: [u8; 4] = *b"OggS";
/// FLAC 在 Ogg 里的首包标识。
const FLAC_ID: [u8; 5] = [0x7F, b'F', b'L', b'A', b'C'];
/// STREAMINFO 块体长度。
const STREAMINFO_LEN: usize = 34;
const H_FLAG_CONTINUED: u8 = 0x01;
const H_FLAG_BOS: u8 = 0x02;
/// 页 CRC 多项式。
const CRC_POLY: u32 = 0x04C1_1DB7;

#[allow(clippy::indexing_slicing)] // 表长固定 256，下标由 0..256 循环给出。
const fn crc_table() -> [u32; 256] {
    let mut tab = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = (i as u32) << 24;
        let mut b = 0;
        while b < 8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ CRC_POLY
            } else {
                crc << 1
            };
            b += 1;
        }
        tab[i] = crc;
        i += 1;
    }
    tab
}

const CRC_TAB: [u32; 256] = crc_table();

#[allow(clippy::indexing_slicing)] // 下标由 `(crc >> 24) ^ byte` 限定在 0..256。
fn crc32_into(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        crc = (crc << 8) ^ CRC_TAB[(((crc >> 24) as u8) ^ b) as usize];
    }
    crc
}

/// 页内一个包的边界：`(body 内起点, body 内终点, 本页内是否收尾)`。
type Bounds = (usize, usize, bool);

/// 读满 `buf`；返回实际读到的字节数（`0` 表示进入即 EOF）。
///
/// 与 `decoders::read_exact` 的区别：允许"一个字节都没读到"的低位 EOF，
/// 以便页边界截断时按流结束处理而不是报错。
fn fill(src: &mut dyn AudioSource, buf: &mut [u8]) -> Result<usize, DecodeError> {
    let mut got = 0usize;
    while let Some(rest) = buf.get_mut(got..) {
        if rest.is_empty() {
            break;
        }
        let n = src.read(rest).map_err(DecodeError::from_source)?;
        if n == 0 {
            break;
        }
        got += n;
    }
    Ok(got)
}

/// 容器层错误回送数据源层：结构错误走 `Malformed`（映射回 `InvalidData`）。
fn to_source(err: DecodeError) -> SourceError {
    match err {
        DecodeError::Unsupported => SourceError::Unsupported,
        DecodeError::OutOfMemory => SourceError::OutOfMemory,
        DecodeError::LimitExceeded => SourceError::LimitExceeded,
        DecodeError::InvalidArg => SourceError::InvalidPos,
        _ => SourceError::Malformed,
    }
}

/// 帧同步（RFC 9639 §9.1）：14 位同步码 `11111111111110` + 保留位 0。
fn is_frame_sync(b0: u8, b1: u8) -> bool {
    b0 == 0xFF && (b1 & 0xFE) == 0xF8
}

/// Ogg-FLAC 数据源：对外表现为**一条原生 FLAC 字节流**。
///
/// 虚拟偏移 `0..head.len()` 是合成出来的 `fLaC` + STREAMINFO，之后才是页体字节；
/// `seek` 用页索引把虚拟偏移换算回物理页位置（C-49 第 7 项）。
pub struct OggFlacSource {
    src: Box<dyn AudioSource + Send>,
    /// 合成的 `fLaC` + STREAMINFO。
    head: Vec<u8>,
    head_pos: usize,
    /// 当前页原始字节（含页头、段表、页体），容量跨页复用。
    raw: Vec<u8>,
    body_start: usize,
    body_len: usize,
    body_off: usize,
    /// 当前页页头标志位。
    header_type: u8,
    /// 当前页的包边界表。
    bounds: Vec<Bounds>,
    /// 下一个待校验的包起点下标。
    next_bound: usize,
    /// 当前页物理起点与页尾物理偏移（读完即等于下一页起点）。
    page_phys: u64,
    page_end_phys: u64,
    /// 当前页是否有效。
    have_page: bool,
    /// 虚拟读位置。
    virt: u64,
    /// 跟随的逻辑流序号（首页确定）。
    serial: Option<u32>,
    /// `(虚拟起点, 物理页首, 页内起始体偏移)`；仅可 seek 的源才建。
    index: Vec<(u64, u64, u32)>,
    /// 虚拟总长；仅建了索引时已知。
    total: Option<u64>,
    /// 页尾只剩 1 字节的包首字节，等下一页首字节一起校验。
    carry: Option<u8>,
    /// 已判定致命：容器结构坏了就不再往前挪页，避免上层把"坏页"当流结束吞掉。
    poisoned: bool,
}

impl OggFlacSource {
    /// 打开并解析头部；失败即 `Err`，实例由调用方丢弃。
    pub fn open(source: Box<dyn AudioSource + Send>) -> Result<Self, DecodeError> {
        let mut this = Self {
            src: source,
            head: Vec::new(),
            head_pos: 0,
            raw: Vec::new(),
            body_start: 0,
            body_len: 0,
            body_off: 0,
            header_type: 0,
            bounds: Vec::new(),
            next_bound: 0,
            page_phys: 0,
            page_end_phys: 0,
            have_page: false,
            virt: 0,
            serial: None,
            index: Vec::new(),
            total: None,
            carry: None,
            poisoned: false,
        };
        this.read_stream_header()?;
        Ok(this)
    }

    /// 解析 `fLaC` 头：首包 → STREAMINFO；其余头部包丢弃。
    fn read_stream_header(&mut self) -> Result<(), DecodeError> {
        if !self.load_page()? {
            return Err(DecodeError::InvalidData);
        }
        if self.header_type & H_FLAG_BOS == 0 {
            // 没见到 BOS 页：不是流的开头（或不是 Ogg）。
            return Err(DecodeError::InvalidData);
        }
        let first = self.next_packet()?.ok_or(DecodeError::InvalidData)?;
        let (header_packets, streaminfo) = parse_first_packet(&first)?;

        let mut skipped = 0u16;
        while skipped < header_packets {
            if self.next_packet()?.is_none() {
                return Err(DecodeError::InvalidData);
            }
            skipped += 1;
        }

        let mut head = Vec::with_capacity(4 + 4 + STREAMINFO_LEN);
        head.extend_from_slice(b"fLaC");
        head.push(0x80); // 最后一块 + type=0（STREAMINFO）
        head.extend_from_slice(&(STREAMINFO_LEN as u32).to_be_bytes()[1..]);
        head.extend_from_slice(&streaminfo);
        self.head = head;

        // 头部包可能正好收在页尾：音频从下一个非空页的包边界开始。
        while !self.have_page || self.body_len == 0 || self.body_off >= self.body_len {
            if !self.load_page()? {
                return Err(DecodeError::InvalidData);
            }
        }
        self.next_bound = self.bound_index_of(self.body_off)?;
        let mark = (self.page_phys, self.body_off);
        if self.src.is_seekable() {
            self.build_index(mark)?;
        }
        self.virt = 0;
        Ok(())
    }

    /// 扫一遍页头建"虚拟偏移 → 物理页首"索引并算出虚拟总长；结束后回到 `mark`。
    fn build_index(&mut self, mark: (u64, usize)) -> Result<(), DecodeError> {
        let (mark_phys, mark_off) = mark;
        self.src
            .seek(SeekFrom::Start(0))
            .map_err(DecodeError::from_source)?;
        let mut virt = self.head.len() as u64;
        let mut index: Vec<(u64, u64, u32)> = Vec::new();
        loop {
            let phys = self.src.position();
            let mut hdr = [0u8; HEADER_LEN];
            if fill(self.src.as_mut(), &mut hdr)? < HEADER_LEN {
                break;
            }
            if hdr.get(..4) != Some(MAGIC.as_slice()) || hdr.get(4).copied() != Some(0) {
                return Err(DecodeError::InvalidData);
            }
            let serial = u32::from_le_bytes(
                hdr.get(14..18)
                    .and_then(|s| <[u8; 4]>::try_from(s).ok())
                    .ok_or(DecodeError::Internal)?,
            );
            let nseg = usize::from(hdr.get(26).copied().ok_or(DecodeError::Internal)?);
            let mut seg = [0u8; MAX_SEGMENTS];
            let seg_slice = seg.get_mut(..nseg).ok_or(DecodeError::Internal)?;
            if fill(self.src.as_mut(), seg_slice)? < nseg {
                break;
            }
            let body_len: usize = seg_slice.iter().map(|&s| usize::from(s)).sum();
            if phys >= mark_phys && self.serial == Some(serial) {
                let start = if phys == mark_phys { mark_off } else { 0 };
                if start > body_len {
                    return Err(DecodeError::InvalidData);
                }
                index.push((virt, phys, start as u32));
                virt += (body_len - start) as u64;
            }
            self.src
                .seek(SeekFrom::Current(body_len as i64))
                .map_err(DecodeError::from_source)?;
        }
        self.total = Some(virt);
        self.index = index;

        // 回位到音频起点：重读该页（CRC 再校验一次，成本可忽略）。
        self.src
            .seek(SeekFrom::Start(mark_phys))
            .map_err(DecodeError::from_source)?;
        if !self.load_page()? {
            return Err(DecodeError::InvalidData);
        }
        self.body_off = mark_off;
        self.next_bound = self.bound_index_of(mark_off)?;
        Ok(())
    }

    /// 读下一页；`false` 表示流结束（含页体被截断的尾巴）。
    fn load_page(&mut self) -> Result<bool, DecodeError> {
        loop {
            let page_phys = self.src.position();
            let mut hdr = [0u8; HEADER_LEN];
            if fill(self.src.as_mut(), &mut hdr)? < HEADER_LEN {
                return self.end_of_stream();
            }
            if hdr.get(..4) != Some(MAGIC.as_slice()) {
                return Err(DecodeError::InvalidData);
            }
            if hdr.get(4).copied() != Some(0) {
                // 版本不是 0：认容器但不认这种形态。
                return Err(DecodeError::Unsupported);
            }
            let nseg = usize::from(hdr.get(26).copied().ok_or(DecodeError::Internal)?);
            let mut seg = [0u8; MAX_SEGMENTS];
            let seg_slice = seg.get_mut(..nseg).ok_or(DecodeError::Internal)?;
            if fill(self.src.as_mut(), seg_slice)? < nseg {
                return self.end_of_stream();
            }
            let body_len: usize = seg_slice.iter().map(|&s| usize::from(s)).sum();
            if body_len > MAX_BODY {
                return Err(DecodeError::InvalidData);
            }

            self.raw.clear();
            self.raw.extend_from_slice(&hdr);
            self.raw.extend_from_slice(seg_slice);
            let body_start = HEADER_LEN + nseg;
            self.raw.resize(body_start + body_len, 0);
            let body = self
                .raw
                .get_mut(body_start..)
                .ok_or(DecodeError::Internal)?;
            if fill(self.src.as_mut(), body)? < body_len {
                // 页体不完整：丢弃残页，按流结束处理。
                return self.end_of_stream();
            }

            // CRC-32：整页参与，CRC 字段（22..26）按 0 计。
            let stored = u32::from_le_bytes(
                hdr.get(22..26)
                    .and_then(|s| <[u8; 4]>::try_from(s).ok())
                    .ok_or(DecodeError::Internal)?,
            );
            let mut crc = crc32_into(0, hdr.get(..22).ok_or(DecodeError::Internal)?);
            crc = crc32_into(crc, &[0u8; 4]);
            crc = crc32_into(crc, self.raw.get(26..).ok_or(DecodeError::Internal)?);
            if crc != stored {
                return Err(DecodeError::InvalidData);
            }

            let serial = u32::from_le_bytes(
                hdr.get(14..18)
                    .and_then(|s| <[u8; 4]>::try_from(s).ok())
                    .ok_or(DecodeError::Internal)?,
            );
            if let Some(want) = self.serial {
                if serial != want {
                    // 别的逻辑流：整页跳过。
                    continue;
                }
            } else {
                self.serial = Some(serial);
            }

            self.page_phys = page_phys;
            self.page_end_phys = page_phys + self.raw.len() as u64;
            self.header_type = hdr.get(5).copied().ok_or(DecodeError::Internal)?;
            self.body_start = body_start;
            self.body_len = body_len;
            self.body_off = 0;
            self.have_page = true;
            self.bounds.clear();
            let mut start = 0usize;
            let mut off = 0usize;
            for &s in seg_slice.iter() {
                off += usize::from(s);
                if s < 255 {
                    self.bounds.push((start, off, true));
                    start = off;
                }
            }
            if start < body_len {
                self.bounds.push((start, body_len, false));
            }
            // 续页的首个"边界"其实是一个包的中间：不当包首校验。
            self.next_bound = usize::from(self.header_type & H_FLAG_CONTINUED != 0);

            // 上一页留下的 1 字节包首：与本页首字节合起来判帧同步。
            if let Some(byte) = self.carry.take() {
                let next = self
                    .raw
                    .get(body_start)
                    .copied()
                    .ok_or(DecodeError::InvalidData)?;
                if !is_frame_sync(byte, next) {
                    return Err(DecodeError::InvalidData);
                }
            }
            return Ok(true);
        }
    }

    fn end_of_stream(&mut self) -> Result<bool, DecodeError> {
        self.have_page = false;
        self.body_len = 0;
        self.body_off = 0;
        Ok(false)
    }

    /// `off` 处若是包起点，返回它在边界表里的下标。
    fn bound_index_of(&self, off: usize) -> Result<usize, DecodeError> {
        self.bounds
            .iter()
            .position(|b| b.0 == off)
            .ok_or(DecodeError::InvalidData)
    }

    /// 从 `body_off` 取出一整包（跨页时继续拼接）。
    fn next_packet(&mut self) -> Result<Option<Vec<u8>>, DecodeError> {
        let mut out = Vec::new();
        loop {
            if (!self.have_page || self.body_off >= self.body_len) && !self.load_page()? {
                return Ok(None);
            }
            let idx = self.bound_index_of(self.body_off)?;
            let (_, end, complete) = *self.bounds.get(idx).ok_or(DecodeError::Internal)?;
            let slice = self
                .raw
                .get(self.body_start + self.body_off..self.body_start + end)
                .ok_or(DecodeError::Internal)?;
            out.extend_from_slice(slice);
            self.body_off = end;
            if complete {
                self.next_bound = idx + 1;
                return Ok(Some(out));
            }
        }
    }

    /// 校验 `body_off` 处的包首字节是不是 FLAC 帧同步（C-49 第 3 项）。
    fn check_packet_start(&mut self) -> Result<(), DecodeError> {
        let at = self
            .raw
            .get(self.body_start + self.body_off..)
            .ok_or(DecodeError::Internal)?;
        match at {
            [b0, b1, ..] => {
                if !is_frame_sync(*b0, *b1) {
                    return Err(DecodeError::InvalidData);
                }
                Ok(())
            }
            // 页尾只剩 1 字节：留到下一页首字节一起判。
            [b0] => {
                self.carry = Some(*b0);
                Ok(())
            }
            _ => Err(DecodeError::InvalidData),
        }
    }

    /// 虚拟偏移定位：用页索引换算回物理位置（C-49 第 7 项）。
    fn seek_virtual(&mut self, target: u64, total: u64) -> Result<u64, SourceError> {
        if target > total {
            return Err(SourceError::InvalidPos);
        }
        self.carry = None;
        let head_len = self.head.len() as u64;
        let (entry, delta) = if target < head_len {
            (*self.index.first().ok_or(SourceError::Unsupported)?, 0usize)
        } else {
            let pos = self.index.partition_point(|e| e.0 <= target);
            let entry = *self
                .index
                .get(pos.saturating_sub(1))
                .ok_or(SourceError::InvalidPos)?;
            let delta = usize::try_from(target - entry.0).map_err(|_| SourceError::InvalidPos)?;
            (entry, delta)
        };
        self.seek_to_page(entry)?;
        self.body_off = entry.2 as usize + delta;
        if self.body_off > self.body_len {
            return Err(SourceError::InvalidPos);
        }
        self.head_pos =
            usize::try_from(target.min(head_len)).map_err(|_| SourceError::InvalidPos)?;
        self.virt = target;
        self.next_bound = self
            .bounds
            .iter()
            .position(|b| b.0 >= self.body_off)
            .ok_or(SourceError::InvalidPos)?;
        Ok(target)
    }

    fn seek_to_page(&mut self, entry: (u64, u64, u32)) -> Result<(), SourceError> {
        self.src
            .seek(SeekFrom::Start(entry.1))
            .map_err(|_| SourceError::InvalidPos)?;
        if !self.load_page().map_err(to_source)? {
            return Err(SourceError::InvalidPos);
        }
        if self.page_phys != entry.1 {
            return Err(SourceError::InvalidPos);
        }
        Ok(())
    }
}

impl AudioSource for OggFlacSource {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.poisoned {
            // 坏页是终态：继续读只会让上层的帧重同步把错误吞成"流结束"。
            return Err(SourceError::Malformed);
        }
        let mut out = 0usize;
        if self.head_pos < self.head.len() {
            let n = (self.head.len() - self.head_pos).min(buf.len());
            let head = self
                .head
                .get(self.head_pos..self.head_pos + n)
                .ok_or(SourceError::InvalidPos)?;
            buf.get_mut(..n)
                .ok_or(SourceError::InvalidPos)?
                .copy_from_slice(head);
            self.head_pos += n;
            self.virt += n as u64;
            out = n;
        }
        while out < buf.len() {
            if !self.have_page || self.body_off >= self.body_len {
                match self.load_page() {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(err) => {
                        self.poisoned = true;
                        return Err(to_source(err));
                    }
                }
            }
            if let Some(&(start, _, _)) = self.bounds.get(self.next_bound) {
                if start == self.body_off {
                    if let Err(err) = self.check_packet_start() {
                        self.poisoned = true;
                        return Err(to_source(err));
                    }
                    self.next_bound += 1;
                    continue;
                }
            }
            let mut n = (self.body_len - self.body_off).min(buf.len() - out);
            if let Some(&(start, _, _)) = self.bounds.get(self.next_bound) {
                n = n.min(start - self.body_off);
            }
            let src = self
                .raw
                .get(self.body_start + self.body_off..self.body_start + self.body_off + n)
                .ok_or(SourceError::InvalidPos)?;
            buf.get_mut(out..out + n)
                .ok_or(SourceError::InvalidPos)?
                .copy_from_slice(src);
            self.body_off += n;
            self.virt += n as u64;
            out += n;
        }
        Ok(out)
    }

    fn seek(&mut self, pos: SeekFrom) -> Result<u64, SourceError> {
        let total = self.total.ok_or(SourceError::Unsupported)?;
        let target: i128 = match pos {
            SeekFrom::Start(p) => i128::from(p),
            SeekFrom::Current(d) => self.virt as i128 + i128::from(d),
            SeekFrom::End(d) => total as i128 + i128::from(d),
        };
        if target < 0 {
            return Err(SourceError::InvalidPos);
        }
        let target = u64::try_from(target).map_err(|_| SourceError::InvalidPos)?;
        self.seek_virtual(target, total)
    }

    fn position(&self) -> u64 {
        self.virt
    }

    fn len_hint(&self) -> Option<u64> {
        self.total
    }

    fn is_seekable(&self) -> bool {
        self.total.is_some()
    }

    fn peek(&mut self, buf: &mut [u8]) -> Result<usize, SourceError> {
        if !self.is_seekable() {
            return Err(SourceError::Unsupported);
        }
        let save = (
            self.head_pos,
            self.virt,
            self.body_off,
            self.next_bound,
            self.page_phys,
            self.page_end_phys,
            self.carry,
            self.have_page,
            self.header_type,
        );
        let raw = self.raw.clone();
        let bounds = self.bounds.clone();
        let out = self.read(buf);
        (
            self.head_pos,
            self.virt,
            self.body_off,
            self.next_bound,
            self.page_phys,
            self.page_end_phys,
            self.carry,
            self.have_page,
            self.header_type,
        ) = save;
        self.raw = raw;
        self.bounds = bounds;
        // 物理游标回到"下一页起点"，保证后续 load_page 仍从正确位置继续。
        self.src
            .seek(SeekFrom::Start(self.page_end_phys))
            .map_err(|_| SourceError::InvalidPos)?;
        out
    }
}

/// 解析首包：`0x7F "FLAC"` + 版本 + 头部包数 + `fLaC` + STREAMINFO。
fn parse_first_packet(pkt: &[u8]) -> Result<(u16, [u8; STREAMINFO_LEN]), DecodeError> {
    if pkt.get(..5) != Some(FLAC_ID.as_slice()) {
        // 有 `OggS` 但不是 FLAC 映射（Vorbis/Opus 等）：容器认得、编解码不认。
        return Err(DecodeError::Unsupported);
    }
    let major = pkt.get(5).copied().ok_or(DecodeError::InvalidData)?;
    let minor = pkt.get(6).copied().ok_or(DecodeError::InvalidData)?;
    if major != 1 || minor != 0 {
        return Err(DecodeError::Unsupported);
    }
    let header_packets = u16::from_be_bytes(
        pkt.get(7..9)
            .and_then(|s| <[u8; 2]>::try_from(s).ok())
            .ok_or(DecodeError::InvalidData)?,
    );
    if header_packets > MAX_HEADER_PACKETS {
        return Err(DecodeError::Unsupported);
    }
    if pkt.get(9..13) != Some(b"fLaC".as_slice()) {
        return Err(DecodeError::InvalidData);
    }
    let block = pkt.get(13..17).ok_or(DecodeError::InvalidData)?;
    let block_type = block.first().copied().ok_or(DecodeError::InvalidData)? & 0x7F;
    if block_type != 0 {
        // 首个元数据块必须是 STREAMINFO：否则拿不到采样率/声道，无法解码。
        return Err(DecodeError::Unsupported);
    }
    let len = (u32::from(*block.get(1).ok_or(DecodeError::InvalidData)?) << 16)
        | (u32::from(*block.get(2).ok_or(DecodeError::InvalidData)?) << 8)
        | u32::from(*block.get(3).ok_or(DecodeError::InvalidData)?);
    if len as usize != STREAMINFO_LEN {
        return Err(DecodeError::InvalidData);
    }
    let body = pkt
        .get(17..17 + STREAMINFO_LEN)
        .ok_or(DecodeError::InvalidData)?;
    let mut info = [0u8; STREAMINFO_LEN];
    info.copy_from_slice(body);
    Ok((header_packets, info))
}

/// Ogg-FLAC 解码器：把 [`OggFlacSource`] 包进原生 FLAC 解码器，解码逻辑零复制。
pub struct OggFlacDecoder {
    inner: FlacDecoder,
}

impl Default for OggFlacDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl OggFlacDecoder {
    /// 构造空解码器（`Closed`）。
    pub fn new() -> Self {
        Self {
            inner: FlacDecoder::new(),
        }
    }
}

impl Decoder for OggFlacDecoder {
    fn open(&mut self, source: Box<dyn AudioSource + Send>) -> Result<(), DecodeError> {
        let src = OggFlacSource::open(source)?;
        self.inner.open(Box::new(src))
    }

    fn read_i16(&mut self, buffer: &mut [i16]) -> Result<usize, DecodeError> {
        self.inner.read_i16(buffer)
    }

    fn read_i32(&mut self, buffer: &mut [i32]) -> Result<usize, DecodeError> {
        self.inner.read_i32(buffer)
    }

    fn read_f32(&mut self, buffer: &mut [f32]) -> Result<usize, DecodeError> {
        self.inner.read_f32(buffer)
    }

    fn seek(&mut self, frame: u64) -> Result<u64, DecodeError> {
        self.inner.seek(frame)
    }

    fn get_position(&self) -> u64 {
        self.inner.get_position()
    }

    fn get_total_frames(&self) -> Option<u64> {
        self.inner.get_total_frames()
    }

    fn get_pcm_format(&self) -> PcmFormat {
        self.inner.get_pcm_format()
    }

    fn get_state(&self) -> DecoderState {
        self.inner.get_state()
    }

    fn close(&mut self) -> Result<(), DecodeError> {
        self.inner.close()
    }
}
