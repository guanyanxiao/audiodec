//! L5 格式探测（02 第六编、01 第三编）。
//!
//! 只认特征码，只读不推进（`peek`），失败后源位置必须与进入时一致。
//! 探测层不解析格式细节，只回答"是什么格式"。

use alloc::vec;

use crate::decoders::mp3::{id3v2_len, parse_header, ID3_MAX_TAG};
use crate::error::DecodeError;
use crate::source::{AudioSource, SeekFrom};

/// 1.0 支持的四种格式。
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
}

impl Format {
    /// 稳定标识（大写），用于 C ABI 错误串的 `FORMAT` 段。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wav => "WAV",
            Self::Flac => "FLAC",
            Self::Mp3 => "MP3",
            Self::Aac => "AAC",
        }
    }
}

/// 探测期允许的最大前瞻窗口（07 6.2：8KB 预算）。
const PROBE_WINDOW: usize = 8 * 1024;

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
        b"RIFF" => {
            if head.get(8..12) == Some(b"WAVE") {
                Ok(Format::Wav)
            } else {
                // RIFF 但不是 WAVE（AVI 等）不在范围。
                Err(DecodeError::Unsupported)
            }
        }
        // C-14：64 位容器明确拒绝，不得当成 RIFF 继续。
        b"RF64" | b"BW64" | b"RIFX" => Err(DecodeError::Unsupported),
        b"fLaC" => Ok(Format::Flac),
        _ => {
            let head = head.get(..n).ok_or(DecodeError::Internal)?;
            probe_mpeg_audio(src, head)
        }
    }
}

/// MP3 判据（07 6.1）：ID3v2 可跳（≤1MB，T34）后再看帧同步。
///
/// 单看 `0xFF` 属弱判据，必须叠加 [`parse_header`] 的五项校验；
/// 判据不足一律 `Unsupported`，不得用后缀兜底。
fn probe_mpeg_audio(src: &mut dyn AudioSource, head: &[u8]) -> Result<Format, DecodeError> {
    let skip = if head.get(..3) == Some(b"ID3") {
        let len = id3v2_len(head).ok_or(DecodeError::InvalidData)?;
        if len > ID3_MAX_TAG {
            // T34：标签超预算，明确拒绝而不是无界跳过。
            return Err(DecodeError::Unsupported);
        }
        len as u64
    } else {
        0
    };
    if frame_sync_at(src, skip)? {
        return Ok(Format::Mp3);
    }
    Err(DecodeError::Unsupported)
}

/// `offset` 处是否是合法 Layer III 帧头；返回前源位置必须复原（07 6.2）。
fn frame_sync_at(src: &mut dyn AudioSource, offset: u64) -> Result<bool, DecodeError> {
    if src.is_seekable() {
        let saved = src.position();
        let reached = src
            .seek(SeekFrom::Start(offset))
            .map_err(DecodeError::from_source)?;
        let mut raw = [0u8; 4];
        let got = src.peek(&mut raw).map_err(DecodeError::from_source)?;
        src.seek(SeekFrom::Start(saved))
            .map_err(DecodeError::from_source)?;
        return Ok(reached == offset && got == 4 && parse_header(&raw).is_ok());
    }
    // 不可 seek 的源：只允许在探测预算内一次性前瞻，超出即判据不足。
    let want = usize::try_from(offset)
        .map_err(|_| DecodeError::Unsupported)?
        .checked_add(4)
        .ok_or(DecodeError::LimitExceeded)?;
    if want > PROBE_WINDOW {
        return Err(DecodeError::Unsupported);
    }
    let mut buf = vec![0u8; want];
    let got = src.peek(&mut buf).map_err(DecodeError::from_source)?;
    if got < want {
        return Ok(false);
    }
    let at = buf
        .get(usize::try_from(offset).map_err(|_| DecodeError::Internal)?..)
        .ok_or(DecodeError::Internal)?;
    Ok(parse_header(at).is_ok())
}
