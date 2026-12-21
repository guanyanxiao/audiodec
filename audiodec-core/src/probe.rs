//! L5 格式探测（02 第六编、01 第三编）。
//!
//! 只认特征码，只读不推进（`peek`），失败后源位置必须与进入时一致。
//! 探测层不解析格式细节，只回答"是什么格式"。

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use crate::decoders::aac::adts::{
    parse_header as parse_adts_header, HEADER_LEN as ADTS_HEADER_LEN,
};
use crate::decoders::aac::latm;
use crate::decoders::mp3::{id3v2_len, parse_header, ID3_MAX_TAG};
use crate::decoders::mp4::{self, Mp4Codec};
use crate::error::DecodeError;
use crate::source::{AudioSource, BytesSource, SeekFrom};

/// 支持的格式（4 种编解码 + 1 种容器映射）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// RIFF/WAVE。
    Wav,
    /// 原生 FLAC。
    Flac,
    /// MPEG-1/2/2.5 Layer III。
    Mp3,
    /// ADTS / ADIF，LC profile。
    Aac,
    /// Ogg 容器里的 FLAC 映射（09 C-49）；编解码仍是 FLAC。
    OggFlac,
    /// MP4 容器里的 AAC-LC（09 C-50）；编解码仍是 AAC。
    ///
    /// 追加在枚举末尾（09 C-50 第 1 项）：不插入，避免既有序号漂移。
    Mp4,
    /// MP4 容器里的 ALAC（09 C-50）；ALAC 是独立编解码，与 [`Format::Mp4`] 分流。
    Alac,
}

impl Format {
    /// 稳定标识（大写），用于 C ABI 错误串的 `FORMAT` 段。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wav => "WAV",
            Self::Flac => "FLAC",
            Self::Mp3 => "MP3",
            Self::Aac => "AAC",
            Self::OggFlac => "OGGFLAC",
            Self::Mp4 => "MP4",
            Self::Alac => "ALAC",
        }
    }
}

/// 探测期允许的最大前瞻窗口（07 6.2：8KB 预算）。
const PROBE_WINDOW: usize = 8 * 1024;
/// 识别到 `ID3` 前缀并跳过标签后追加的扫描额度（09 C-08、C-52）。
const ID3_EXTRA_WINDOW: usize = 4 * 1024;

/// 探测格式。顺序 WAV → FLAC → MP3 → AAC（01 第三编）。
///
/// 探测预算 8KB：进入时只读 12 字节特征区，远在预算之内。
pub fn probe(src: &mut dyn AudioSource) -> Result<Format, DecodeError> {
    let mut head = [0u8; 12];
    let n = src.peek(&mut head).map_err(DecodeError::from_source)?;
    if n < 4 {
        return Err(DecodeError::InvalidData);
    }
    let magic = head.get(0..4).ok_or(DecodeError::Internal)?;
    match magic {
        b"RIFF" | b"RIFX" => {
            if head.get(8..12) == Some(b"WAVE") {
                Ok(Format::Wav)
            } else {
                // RIFF 但不是 WAVE（AVI 等）不在范围。
                Err(DecodeError::Unsupported)
            }
        }
        // RF64/BW64 与 RIFF 同构，只是长度在 `ds64` 里（C-45）。
        b"RF64" | b"BW64" => {
            if head.get(8..12) == Some(b"WAVE") {
                Ok(Format::Wav)
            } else {
                Err(DecodeError::Unsupported)
            }
        }
        b"fLaC" => Ok(Format::Flac),
        b"OggS" => probe_ogg_flac(src),
        // MP4：4 字节盒长后面紧跟 `ftyp`（09 C-50 第 9 项）。
        _ if head.get(4..8) == Some(b"ftyp".as_slice()) => probe_mp4(src),
        _ => {
            let head = head.get(..n).ok_or(DecodeError::Internal)?;
            probe_audio(src, head)
        }
    }
}

/// Ogg-FLAC 判据（09 C-49 第 9 项）：`OggS` + 首个完整包是 `\x7fFLAC`。
///
/// `OggS` 但不是 FLAC 映射（Vorbis/Opus）一律 `Unsupported`——容器认得、编解码不认，
/// 必须与"不是 Ogg"区分开。
fn probe_ogg_flac(src: &mut dyn AudioSource) -> Result<Format, DecodeError> {
    let mut buf = [0u8; 27 + 255 + 5];
    let n = src.peek(&mut buf).map_err(DecodeError::from_source)?;
    let hdr = buf.get(..n.min(27)).ok_or(DecodeError::InvalidData)?;
    if hdr.get(..4) != Some(b"OggS".as_slice()) {
        return Err(DecodeError::InvalidData);
    }
    if hdr.get(4).copied() != Some(0) {
        return Err(DecodeError::Unsupported);
    }
    let nseg = usize::from(hdr.get(26).copied().ok_or(DecodeError::InvalidData)?);
    let body = 27usize.checked_add(nseg).ok_or(DecodeError::Internal)?;
    let id = buf.get(body..body + 5).ok_or(DecodeError::Unsupported)?;
    if id == [0x7F, b'F', b'L', b'A', b'C'] {
        Ok(Format::OggFlac)
    } else {
        Err(DecodeError::Unsupported)
    }
}

/// MP4 判据（09 C-50 第 9 项）：`ftyp` 盒头 + major brand 白名单，再走到
/// `moov/stsd` 看编解码（`mp4a` → [`Format::Mp4`]、`alac` → [`Format::Alac`]）。
///
/// 可 seek 的源按盒头跳读（跳过 `mdat` 内容，不读样本），走完把位置复原；
/// 不可 seek 的源只在 8 KB 前瞻窗口内走，窗口外够不着即 `Unsupported`。
fn probe_mp4(src: &mut dyn AudioSource) -> Result<Format, DecodeError> {
    let codec = if src.is_seekable() {
        let pos = src.position();
        let found = mp4::probe_codec(src);
        src.seek(SeekFrom::Start(pos))
            .map_err(DecodeError::from_source)?;
        found?
    } else {
        let mut win = vec![0u8; PROBE_WINDOW];
        let n = src.peek(&mut win).map_err(DecodeError::from_source)?;
        let head = win.get(..n).ok_or(DecodeError::Internal)?;
        // 窗口是只读前向视图：必须报不可 seek，否则容器走查会越过 `moov`
        // 去追窗口外的 `mdat`（he.mp4 实测 InvalidData）。
        let mut mem = WindowSource {
            inner: BytesSource::new(Arc::from(head)),
        };
        mp4::probe_codec(&mut mem).map_err(|err| match err {
            // 窗口外够不着 `moov`：容器认得、但这台源上定位不了编解码。
            DecodeError::InvalidData => DecodeError::Unsupported,
            other => other,
        })?
    };
    match codec {
        Mp4Codec::AacLc(_) => Ok(Format::Mp4),
        Mp4Codec::Alac(_) => Ok(Format::Alac),
    }
}

/// 不可 seek 的只读窗口（探测期专用）。
struct WindowSource {
    inner: BytesSource,
}

impl AudioSource for WindowSource {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, crate::error::SourceError> {
        self.inner.read(buf)
    }

    fn seek(&mut self, _pos: SeekFrom) -> Result<u64, crate::error::SourceError> {
        Err(crate::error::SourceError::Unsupported)
    }

    fn position(&self) -> u64 {
        self.inner.position()
    }

    fn len_hint(&self) -> Option<u64> {
        None
    }

    fn is_seekable(&self) -> bool {
        false
    }

    fn peek(&mut self, buf: &mut [u8]) -> Result<usize, crate::error::SourceError> {
        self.inner.peek(buf)
    }
}

/// 音频类（MP3 / ADTS / LATM）探测分派（09 C-52 v3）。
///
/// 无 `ID3` 前缀：MP3 → ADTS → LATM（原顺序）。有 `ID3` 前缀：校验标签、跳过，
/// **两条判据都跑**；只中一条才采用；都中 → MP3 补第二帧校验（ADTS 本就两帧门槛），
/// 仍分不出 → `Unsupported`（不静默优先 MP3）。
fn probe_audio(src: &mut dyn AudioSource, head: &[u8]) -> Result<Format, DecodeError> {
    // ADIF：AAC 家族但本库不接的封装/配置（09 C-51 v4 §五：aac_profile_unsupported）。
    if head.get(..4) == Some(b"ADIF") {
        return Err(DecodeError::AacProfileUnsupported);
    }
    let tagged = head.get(..3) == Some(b"ID3");
    if !tagged {
        if probe_mpeg_audio(src, 0, PROBE_WINDOW)? {
            return Ok(Format::Mp3);
        }
        return match probe_adts(src, 0, PROBE_WINDOW) {
            Ok(true) => Ok(Format::Aac),
            _ => probe_latm(src),
        };
    }
    // C-08：识别到 ID3 时按 syncsafe 长度跳过（上限 1 MB），跳过后追加 4 KiB 扫描额度。
    let len = id3v2_len(head).ok_or(DecodeError::InvalidData)?;
    if len > ID3_MAX_TAG {
        // T34：标签超预算，明确拒绝而不是无界跳过。
        return Err(DecodeError::Unsupported);
    }
    let skip = len as u64;
    let budget = PROBE_WINDOW + ID3_EXTRA_WINDOW;
    let mp3 = probe_mpeg_audio(src, skip, budget)?;
    let aac = probe_adts(src, skip, budget)?;
    match (mp3, aac) {
        (true, false) => Ok(Format::Mp3),
        (false, true) => Ok(Format::Aac),
        (true, true) if !mp3_second_frame_ok(src, skip, budget)? => Ok(Format::Aac),
        _ => Err(DecodeError::Unsupported),
    }
}

/// 只读窗口：从 `offset` 起最多取 `len` 字节；返回实际读到的字节（短读即 EOF）。
///
/// 可 seek 源：seek → peek → 复原位置。不可 seek 源：只允许在 `budget`
/// （8 KiB，有 ID3 时再 +4 KiB）前瞻预算内一次性 peek，越界 `Unsupported`。
fn peek_at(
    src: &mut dyn AudioSource,
    offset: u64,
    len: usize,
    budget: usize,
) -> Result<Vec<u8>, DecodeError> {
    if src.is_seekable() {
        let saved = src.position();
        // 偏移越界（ID3 声明长度超出文件）按短读处理，不升级成错误（09 C-52 负例）。
        if src.seek(SeekFrom::Start(offset)).ok() != Some(offset) {
            let _ = src.seek(SeekFrom::Start(saved));
            return Ok(Vec::new());
        }
        let mut buf = vec![0u8; len];
        let got = src.peek(&mut buf).map_err(DecodeError::from_source)?;
        src.seek(SeekFrom::Start(saved))
            .map_err(DecodeError::from_source)?;
        buf.truncate(got);
        return Ok(buf);
    }
    let want = usize::try_from(offset)
        .ok()
        .and_then(|o| o.checked_add(len))
        .ok_or(DecodeError::LimitExceeded)?;
    if want > budget {
        return Err(DecodeError::Unsupported);
    }
    let mut buf = vec![0u8; want];
    let got = src.peek(&mut buf).map_err(DecodeError::from_source)?;
    let from = usize::try_from(offset).map_err(|_| DecodeError::Internal)?;
    if got <= from {
        return Ok(Vec::new());
    }
    Ok(buf.get(from..got).map(<[u8]>::to_vec).unwrap_or_default())
}

/// MP3 判据（07 6.1）：`offset` 处是合法 Layer III 帧头（`parse_header` 五项校验）。
///
/// 返回 `Ok(true)` = 命中；`Ok(false)` = 不是；`Err(Unsupported)` = 不可 seek 源超探测预算。
fn probe_mpeg_audio(
    src: &mut dyn AudioSource,
    offset: u64,
    budget: usize,
) -> Result<bool, DecodeError> {
    let raw = peek_at(src, offset, 4, budget)?;
    if raw.len() < 4 {
        return Ok(false);
    }
    Ok(parse_header(&raw).is_ok())
}

/// MP3 第二帧门槛（只在「ID3 前缀 + 两条判据都中」时用于消歧，09 C-52 v3）：
/// 按首帧 `frame_len` 定位到的第二帧也必须是合法 Layer III 帧头。
fn mp3_second_frame_ok(
    src: &mut dyn AudioSource,
    offset: u64,
    budget: usize,
) -> Result<bool, DecodeError> {
    let raw = peek_at(src, offset, 4, budget)?;
    if raw.len() < 4 {
        return Ok(false);
    }
    let Ok(hdr) = parse_header(&raw) else {
        return Ok(false);
    };
    let next = offset
        .checked_add(hdr.frame_len as u64)
        .ok_or(DecodeError::Internal)?;
    let raw2 = peek_at(src, next, 4, budget)?;
    if raw2.len() < 4 {
        return Ok(false);
    }
    Ok(parse_header(&raw2).is_ok())
}

/// AAC 判据（09 C-30 第 7 项、C-52 v3）：`offset` 处合法 ADTS 头，且**按首帧长度
/// 定位到的第二帧头也合法**。
///
/// 只认 `0xFFF` 会把随机二进制判成 AAC，故必须两帧；第二帧头落在 8 KiB 前瞻预算外
/// （含单帧流）一律按判据不足返回 `Unsupported`，不用单帧头兜底（07 6.2、C-34）。
fn probe_adts(src: &mut dyn AudioSource, offset: u64, budget: usize) -> Result<bool, DecodeError> {
    let win = peek_at(src, offset, PROBE_WINDOW, budget)?;
    let Ok(first) = parse_adts_header(&win) else {
        return Ok(false);
    };
    let Some(second) = win.get(first.frame_len..) else {
        return Ok(false);
    };
    if second.len() < ADTS_HEADER_LEN {
        return Ok(false);
    }
    Ok(parse_adts_header(second).is_ok())
}

/// LATM/LOAS 判据（09 C-48）：LOAS 同步字 + 首帧自带 `StreamMuxConfig` + 第二帧也是 LOAS。
///
/// 只认同步字（`0x56 0xE?`）会把随机字节里的一处巧合判成 LATM，故必须叠加三项：
/// 首帧帧体能解析出 `StreamMuxConfig`，且按其 `audioMuxLengthBytes` 定位到的第二帧
/// 仍是合法 LOAS 头。
fn probe_latm(src: &mut dyn AudioSource) -> Result<Format, DecodeError> {
    let mut buf = vec![0u8; PROBE_WINDOW];
    let got = src.peek(&mut buf).map_err(DecodeError::from_source)?;
    let win = buf.get(..got).ok_or(DecodeError::Internal)?;
    let Ok(first) = latm::parse_header(win) else {
        return Err(DecodeError::Unsupported);
    };
    let Some(body) = win.get(latm::HEADER_LEN..first.frame_len) else {
        return Err(DecodeError::Unsupported);
    };
    match latm::parse_audio_mux_element(body, None) {
        Ok(el) if el.config.is_some() => {}
        Err(DecodeError::AacProfileUnsupported) => return Err(DecodeError::AacProfileUnsupported),
        _ => return Err(DecodeError::Unsupported),
    }
    let Some(second) = win.get(first.frame_len..) else {
        return Err(DecodeError::Unsupported);
    };
    if second.len() < latm::HEADER_LEN {
        return Err(DecodeError::Unsupported);
    }
    latm::parse_header(second)
        .map(|_| Format::Aac)
        .map_err(|_| DecodeError::Unsupported)
}
