//! L5 格式探测（02 第六编、01 第三编）。
//!
//! 只认特征码，只读不推进（`peek`），失败后源位置必须与进入时一致。
//! 探测层不解析格式细节，只回答"是什么格式"。

use crate::error::DecodeError;
use crate::source::AudioSource;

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
        // MP3/AAC 的同步字与 ID3 跳过属 M3 范围（00 第五编），此处明确"暂不支持"，
        // 不得用模糊启发式冒充识别（01 第三编：失败返回明确错误）。
        _ => Err(DecodeError::Unsupported),
    }
}
