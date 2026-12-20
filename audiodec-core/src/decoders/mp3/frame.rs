//! 帧层：MPEG-1/2/2.5 Layer III 帧头、ID3v2、Xing/Info/VBRI 与 LAME 标签。

use crate::error::DecodeError;

/// ID3v2 标签上限（05 T34：超过视为不支持）。
pub const ID3_MAX_TAG: usize = 1 << 20;
/// 重同步窗口上限（07 4.6）。
pub const MAX_RESYNC: usize = 64 * 1024;

/// 版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    /// MPEG-1。
    Mpeg1,
    /// MPEG-2（LSF）。
    Mpeg2,
    /// MPEG-2.5（LSF，非 ISO 正式扩展）。
    Mpeg25,
}

impl Version {
    /// 是否 LSF（低采样率帧，576 样点）。
    pub const fn is_lsf(self) -> bool {
        !matches!(self, Self::Mpeg1)
    }
}

/// 声道模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelMode {
    /// 立体声。
    Stereo,
    /// 联合立体声。
    Joint,
    /// 双声道。
    Dual,
    /// 单声道。
    Mono,
}

/// Layer III 帧头。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    /// 版本。
    pub version: Version,
    /// 声道模式。
    pub channel_mode: ChannelMode,
    /// 码率（kbps）。
    pub bitrate_kbps: u32,
    /// 采样率（Hz）。
    pub sample_rate: u32,
    /// 是否有 CRC（16 bit 帧头校验）。
    pub crc_protected: bool,
    /// 整帧字节数（含 4 字节头）。
    pub frame_len: usize,
    /// 侧信息字节数。
    pub side_info_len: usize,
    /// 本帧样点数（MPEG-1 1152，LSF 576）。
    pub samples_per_frame: usize,
    /// 比例因子带宽表行号（0..8）。
    pub sfb_row: usize,
    /// 强度立体声标志。
    pub i_stereo: bool,
    /// 中/侧立体声标志。
    pub ms_stereo: bool,
    /// free-format（码率索引 0）：帧长由相邻同步字间距决定，`frame_len` 此时为 0（C-47）。
    pub free_format: bool,
}

impl FrameHeader {
    /// 全零（未打开时占位）。
    pub const fn zero() -> Self {
        Self {
            version: Version::Mpeg1,
            channel_mode: ChannelMode::Stereo,
            bitrate_kbps: 0,
            sample_rate: 44100,
            crc_protected: false,
            frame_len: 0,
            side_info_len: 0,
            samples_per_frame: 1152,
            sfb_row: 6,
            i_stereo: false,
            ms_stereo: false,
            free_format: false,
        }
    }

    /// 补上解析出来的帧长（free-format 用，C-47）。
    pub const fn with_frame_len(mut self, len: usize) -> Self {
        self.frame_len = len;
        self
    }

    /// 声道数。
    pub const fn channels(self) -> usize {
        match self.channel_mode {
            ChannelMode::Mono => 1,
            _ => 2,
        }
    }

    /// 帧头 + CRC 的字节数（0 或 2）。
    pub const fn header_and_crc(self) -> usize {
        if self.crc_protected {
            6
        } else {
            4
        }
    }

    /// 解析 4 字节帧头。
    #[allow(clippy::indexing_slicing)]
    pub fn parse(b: [u8; 4]) -> Result<Self, DecodeError> {
        if b[0] != 0xFF || (b[1] & 0xE0) != 0xE0 {
            return Err(DecodeError::InvalidData);
        }
        let version = match (b[1] >> 3) & 0x03 {
            0b11 => Version::Mpeg1,
            0b10 => Version::Mpeg2,
            0b00 => Version::Mpeg25,
            _ => return Err(DecodeError::Unsupported),
        };
        // 只做 Layer III
        if ((b[1] >> 1) & 0x03) != 0b01 {
            return Err(DecodeError::Unsupported);
        }
        let crc_protected = (b[1] & 1) == 0;
        let bitrate_idx = usize::from(b[2] >> 4);
        let sr_idx = usize::from((b[2] >> 2) & 0x03);
        // 码率索引 0 = free-format：帧长不在头里，由相邻同步字间距决定（C-47）。
        let free_format = bitrate_idx == 0;
        if bitrate_idx == 15 || sr_idx == 3 {
            // 非法码率 / 保留采样率
            return Err(DecodeError::Unsupported);
        }
        let (bitrate_kbps, sample_rate, sfb_row) = if version.is_lsf() {
            const BR_LSF: [u32; 16] = [
                0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
            ];
            const SR_LSF: [[u32; 3]; 2] = [[22050, 24000, 16000], [11025, 12000, 8000]];
            let row = if version == Version::Mpeg2 { 0 } else { 1 };
            let br = BR_LSF.get(bitrate_idx).copied().unwrap_or(0);
            let sr = SR_LSF
                .get(row)
                .and_then(|r| r.get(sr_idx))
                .copied()
                .unwrap_or(0);
            // MPEG-2: 24/22.05/16k → 行 2/3/4；MPEG-2.5: 12/11.025k → 行 0，8k → 行 1
            let sfb = if version == Version::Mpeg2 {
                2 + sr_idx
            } else if sr_idx == 2 {
                1
            } else {
                0
            };
            (br, sr, sfb)
        } else {
            const BR_M1: [u32; 16] = [
                0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
            ];
            const SR_M1: [u32; 3] = [44100, 48000, 32000];
            let br = BR_M1.get(bitrate_idx).copied().unwrap_or(0);
            let sr = SR_M1.get(sr_idx).copied().unwrap_or(0);
            (br, sr, 5 + sr_idx)
        };
        if sample_rate == 0 || (bitrate_kbps == 0 && !free_format) {
            return Err(DecodeError::Unsupported);
        }
        let padding = usize::from((b[2] >> 1) & 1);
        let coef = if version.is_lsf() { 72 } else { 144 };
        let frame_len = if free_format {
            0
        } else {
            (coef * bitrate_kbps as usize * 1000 / sample_rate as usize) + padding
        };
        let channel_mode = match b[3] >> 6 {
            0b00 => ChannelMode::Stereo,
            0b01 => ChannelMode::Joint,
            0b10 => ChannelMode::Dual,
            _ => ChannelMode::Mono,
        };
        let channels = if channel_mode == ChannelMode::Mono {
            1
        } else {
            2
        };
        let side_info_len = if version.is_lsf() {
            if channels == 1 {
                9
            } else {
                17
            }
        } else if channels == 1 {
            17
        } else {
            32
        };
        let mode_ext = (b[3] >> 4) & 0x03;
        let joint = channel_mode == ChannelMode::Joint;
        Ok(Self {
            version,
            channel_mode,
            bitrate_kbps,
            sample_rate,
            crc_protected,
            frame_len,
            side_info_len,
            samples_per_frame: if version.is_lsf() { 576 } else { 1152 },
            sfb_row,
            i_stereo: joint && (mode_ext & 1) != 0,
            ms_stereo: joint && (mode_ext & 2) != 0,
            free_format,
        })
    }
}

/// ID3v2 标签字节数（含头与可选 footer）；`0` 表示没有标签。
///
/// 05 T116：footer 标志 `0x10` 只在 v2.4 有效（v2.3 的同一比特是 experimental），
/// 且只认版本 2/3/4；头不足 10 字节的 `ID3` 前缀按损坏标签返回 `None`（09 C-52）。
#[allow(clippy::indexing_slicing)]
pub fn id3v2_len(head: &[u8]) -> Option<usize> {
    if head.get(..3) != Some(b"ID3") {
        return Some(0);
    }
    if head.len() < 10 || !(2..=4).contains(&head[3]) {
        return None;
    }
    let mut size = 0usize;
    for i in 0..4 {
        let b = head[6 + i];
        if b & 0x80 != 0 {
            return None; // syncsafe 违规
        }
        size = (size << 7) | usize::from(b);
    }
    let mut total = 10usize.checked_add(size)?;
    if head[3] == 4 && head[5] & 0x10 != 0 {
        total = total.checked_add(10)?;
    }
    Some(total)
}

/// Xing/Info/VBRI 索引信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VbrTag {
    /// 编码器写的总帧数（含预热帧）。
    pub total_frames: Option<u64>,
    /// LAME 编码器延迟（样点）。
    pub delay: u32,
    /// LAME 编码器尾部填充（样点）。
    pub padding: u32,
    /// 是否识别到 LAME 扩展块。
    pub has_lame: bool,
}

impl VbrTag {
    /// 可播放帧数（T35）：`总帧数 − delay − padding`。
    pub fn playable_frames(&self, samples_per_frame: usize) -> Option<u64> {
        let frames = self.total_frames?;
        let spf = samples_per_frame as u64;
        let total = frames.checked_mul(spf)?;
        Some(
            total
                .saturating_sub(u64::from(self.delay))
                .saturating_sub(u64::from(self.padding)),
        )
    }
}

/// VBRI 标签在帧内的固定偏移：4 字节帧头 + 32，与声道模式无关（C-46）。
/// 注意不能按"侧信息之后"找——那个位置只在 MPEG-1 立体声下等于 36。
pub const VBRI_OFFSET: usize = 36;

/// 首帧索引标签：Xing/Info 紧跟侧信息，VBRI 固定在帧首 +36（C-46）。
#[allow(clippy::indexing_slicing)]
pub fn parse_vbr(frame: &[u8], hdr: FrameHeader) -> Option<VbrTag> {
    let start = hdr.header_and_crc() + hdr.side_info_len;
    if let Some(t) = frame.get(start..).and_then(parse_xing) {
        return Some(t);
    }
    parse_vbri(frame.get(VBRI_OFFSET..)?)
}

/// 首帧是否为 Xing/Info **索引帧**：该帧只带索引、不含音频（T102）。
pub fn is_index_frame(frame: &[u8], hdr: FrameHeader) -> bool {
    let start = hdr.header_and_crc() + hdr.side_info_len;
    if frame
        .get(start..)
        .is_some_and(|p| p.starts_with(b"Xing") || p.starts_with(b"Info"))
    {
        return true;
    }
    // VBRI 帧同样不含音频：ffmpeg 对 VBRI 文件直接跳过首帧（32 位实测 40 帧对 41 帧）。
    frame.get(VBRI_OFFSET..VBRI_OFFSET + 4) == Some(b"VBRI")
}

/// Xing / Info 标签。
#[allow(clippy::indexing_slicing)]
pub fn parse_xing(p: &[u8]) -> Option<VbrTag> {
    if p.len() < 8 {
        return None;
    }
    if !p.starts_with(b"Xing") && !p.starts_with(b"Info") {
        return None;
    }
    let flags = u32::from_be_bytes([p[4], p[5], p[6], p[7]]);
    let mut off = 8usize;
    let mut total_frames = None;
    if flags & 0x1 != 0 {
        let b = p.get(off..off + 4)?;
        total_frames = Some(u64::from(u32::from_be_bytes([b[0], b[1], b[2], b[3]])));
        off += 4;
    }
    if flags & 0x2 != 0 {
        off = off.checked_add(4)?;
    }
    if flags & 0x4 != 0 {
        off = off.checked_add(100)?; // TOC
    }
    if flags & 0x8 != 0 {
        off = off.checked_add(4)?;
    }
    let mut tag = VbrTag {
        total_frames,
        delay: 0,
        padding: 0,
        has_lame: false,
    };
    // LAME 扩展块（LAME tag 规范，`lame_mp3_tags` 的 36 字节 MPEG-4/Xing 扩展）：
    // - 基址：**扩展块首字节**，即 Xing/Info 的 flags 与各可选字段（frames/bytes/TOC/vbr_scale）
    //   读完之后的位置 `off`；21..23 是相对这个基址，不是相对帧首、也不是相对 Xing 头首字节。
    // - 首字节是标签类型字符：LAME 写 `LAME`、ffmpeg 写 `Lavc`，只要非 0 即存在，
    //   不按字符串枚举（否则换一个写入器就漏）。
    // - `21..23` 三个字节装 delay 与 padding 各 12 位（大端位序），存的是**编码器一侧**的值。
    // - `+529` / `−529` 是编解码器延迟补偿（规范里的 528 + 1 个解码器延迟样点），
    //   与偏移量无关；`delay` 用来丢头部样点，`padding` 里的 529 个由解码器自身产生，须扣掉。
    // 交叉验证：minimp3 `mp3dec_check_vbrtag` 同一布局，六样本实测 delay=1105、padding 与
    // ffmpeg 输出帧数逐项吻合（09 C-41）。
    if let Some(l) = p.get(off..) {
        if l.len() >= 24 && l.first().is_some_and(|&b| b != 0) {
            tag.has_lame = true;
            let enc_delay = (u32::from(l[21]) << 4) | (u32::from(l[22]) >> 4);
            let enc_padding = ((u32::from(l[22]) & 0x0F) << 8) | u32::from(l[23]);
            tag.delay = enc_delay + 529;
            tag.padding = enc_padding.saturating_sub(529);
        }
    }
    Some(tag)
}

/// VBRI 标签（Fraunhofer，固定偏移 32 + 帧头 4 = 36）。
#[allow(clippy::indexing_slicing)]
pub fn parse_vbri(p: &[u8]) -> Option<VbrTag> {
    if p.len() < 18 || &p[0..4] != b"VBRI" {
        return None;
    }
    // 版本(2) + delay(2) + quality(2) 之后是 bytes(4)、frames(4)
    let frames = p.get(14..18)?;
    Some(VbrTag {
        total_frames: Some(u64::from(u32::from_be_bytes([
            frames[0], frames[1], frames[2], frames[3],
        ]))),
        delay: 0,
        padding: 0,
        has_lame: false,
    })
}

/// 可播放帧 ↔ 编码帧换算（T35 唯一出口）。
pub fn playable_to_encoded(playable: u64, spf: usize, delay: u32, padding: u32) -> u64 {
    playable
        .saturating_add(u64::from(delay))
        .saturating_add(u64::from(padding))
        .div_ceil(spf.max(1) as u64)
}
