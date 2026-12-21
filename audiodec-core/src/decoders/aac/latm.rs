//! LATM/LOAS 容器层（09 C-48）。
//!
//! LOAS 是 LATM 的同步层：`syncword(11) + audioMuxLengthBytes(13)` 共 3 字节，后面紧跟一个
//! `AudioMuxElement`。本模块只做"把一帧切成 payload"，不碰 payload 语义。
//!
//! 支持范围（超出即 `Unsupported`，不做"猜着解"）：
//! - `muxConfigPresent == 1`（LOAS 恒为 1）；`useSameStreamMux` 两种取值都认；
//! - 单节目、单层、`numSubFrames == 0`、`allStreamsSameTimeFraming == 1`；
//! - `audioMuxVersion == 0`（版本 1 的 `latmGetValue` 与 ALS 不走）；
//! - `frameLengthType == 0`（CBR，payload 长度靠 `PayloadLengthInfo`）；
//! - `otherDataPresent == 0`、`crcCheckPresent == 0`；
//! - 编码配置只认 AAC-LC（`object_type == 2`）、`frameLengthFlag == 0`、
//!   `dependsOnCoreCoder == 0`、`extensionFlag == 0`、`channel_config ∈ {1, 2}`。
//!
//! **关键点（踩过的坑，见 05 T105）**：`PayloadMux()` 是**不做字节对齐**的比特串。
//! 配置读完（45 bit，不是 8 的倍数）、长度信息读完（8 bit 的倍数）之后，payload 起于
//! 非字节边界，上层必须按位重对齐才能交给 `raw_data_block` 解析器。

use crate::decoders::aac::adts::SAMPLE_RATES;
use crate::decoders::aac::bits::BitReader;
use crate::error::DecodeError;

/// LOAS 头长度（`syncword` + `audioMuxLengthBytes`）。
pub const HEADER_LEN: usize = 3;
/// `audioMuxLengthBytes` 为 13 位，帧体上限 8191。
const MAX_MUX_LEN: usize = (1 << 13) - 1;
/// 单帧 payload 上限（13 位长度字段封顶）。
pub const MAX_PAYLOAD: usize = MAX_MUX_LEN;

/// `at` 处是否是 LOAS 同步字（`0x2B7`，11 bit）。
pub fn is_sync(buf: &[u8], at: usize) -> bool {
    match (buf.get(at), buf.get(at + 1)) {
        (Some(0x56), Some(b)) => b & 0xE0 == 0xE0,
        _ => false,
    }
}

/// LOAS 帧头。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoasHeader {
    /// 整帧字节数（3 字节头 + 帧体）。
    pub frame_len: usize,
}

/// 解析 LOAS 帧头；`buf` 起点即同步字。
pub fn parse_header(buf: &[u8]) -> Result<LoasHeader, DecodeError> {
    if buf.len() < HEADER_LEN || !is_sync(buf, 0) {
        return Err(DecodeError::InvalidData);
    }
    let mut br = BitReader::new(buf.get(..HEADER_LEN).ok_or(DecodeError::Internal)?);
    let sync = br.read(11)?;
    if sync != 0x2B7 {
        return Err(DecodeError::InvalidData);
    }
    let body = br.read(13)? as usize;
    if body == 0 || body > MAX_MUX_LEN {
        return Err(DecodeError::InvalidData);
    }
    Ok(LoasHeader {
        frame_len: HEADER_LEN + body,
    })
}

/// 从 StreamMuxConfig 读到的编码配置（等价于 ASC 的定长前缀）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MuxConfig {
    /// 核心 `audioObjectType`（只可能是 2 = LC）。
    pub object_type: u8,
    /// 核心采样率索引（0..=12）。
    pub sampling_index: u8,
    /// 核心采样率（Hz）。
    pub sample_rate: u32,
    /// 核心声道配置（1 或 2）。
    pub channel_config: u8,
    /// ASC 显式 SBR 信令（AOT=5 / 29）。
    pub sbr_signaled: bool,
    /// ASC 显式 PS 信令（AOT=29）。
    pub ps_signaled: bool,
}

/// 一帧 `AudioMuxElement` 的解析结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MuxElement {
    /// payload 起点：相对**帧体**起点的位偏移（通常不是 8 的倍数）。
    pub payload_bit: usize,
    /// payload 字节数（`PayloadLengthInfo` 之和）。
    pub payload_len: usize,
    /// 本帧是否携带新的 `StreamMuxConfig`（`useSameStreamMux == 0`）。
    pub config: Option<MuxConfig>,
}

/// 解析一帧 `AudioMuxElement`（`frame` 已去掉 LOAS 3 字节头）。
///
/// `cur` 是此前生效的配置；`useSameStreamMux == 1` 时必须已有配置。
pub fn parse_audio_mux_element(
    frame: &[u8],
    cur: Option<MuxConfig>,
) -> Result<MuxElement, DecodeError> {
    let mut br = BitReader::new(frame);
    let use_same = br.read(1)? == 1;
    let config = if use_same {
        Some(cur.ok_or(DecodeError::InvalidData)?)
    } else {
        Some(parse_stream_mux_config(&mut br)?)
    };
    // PayloadLengthInfo：8 位一段，255 表示续，直到小于 255。
    let mut payload_len = 0usize;
    loop {
        let byte = br.read(8)? as usize;
        payload_len = payload_len
            .checked_add(byte)
            .ok_or(DecodeError::InvalidData)?;
        if payload_len > MAX_PAYLOAD {
            return Err(DecodeError::InvalidData);
        }
        if byte != 255 {
            break;
        }
    }
    let payload_bit = br.bits_read();
    // 没有 otherData / CRC 时，payload 之后最多只剩末字节的填充位。
    let tail_bits = frame
        .len()
        .checked_mul(8)
        .ok_or(DecodeError::Internal)?
        .checked_sub(payload_bit)
        .ok_or(DecodeError::InvalidData)?;
    if payload_len
        .checked_mul(8)
        .ok_or(DecodeError::InvalidData)?
        .gt(&tail_bits)
    {
        return Err(DecodeError::InvalidData);
    }
    if tail_bits - payload_len * 8 >= 8 {
        // 多出来的整字节既不是 otherData 也不是 CRC（两者都已裁定不支持）。
        return Err(DecodeError::InvalidData);
    }
    Ok(MuxElement {
        payload_bit,
        payload_len,
        config,
    })
}

/// `StreamMuxConfig()`（ISO/IEC 14496-3 1.7.3），只接单节目单层 CBR。
fn parse_stream_mux_config(br: &mut BitReader<'_>) -> Result<MuxConfig, DecodeError> {
    if br.read(1)? != 0 {
        // audioMuxVersion == 1：多一套 latmGetValue 长度前缀，本库不做。
        return Err(DecodeError::Unsupported);
    }
    if br.read(1)? != 1 {
        // allStreamsSameTimeFraming == 0：各子流时间轴不同，需要按子流分别累计。
        return Err(DecodeError::Unsupported);
    }
    if br.read(6)? != 0 {
        // numSubFrames：一帧内多个 1024 样点块，本层当一帧处理会算错时长。
        return Err(DecodeError::Unsupported);
    }
    if br.read(4)? != 0 || br.read(3)? != 0 {
        // numProgram / numLayer：多节目或多层（SBR/PS 的载体）一律不支持。
        return Err(DecodeError::Unsupported);
    }
    let config = parse_audio_specific_config(br)?;
    if br.read(3)? != 0 {
        // frameLengthType：0 = CBR；1 = 固定帧长；3..7 = CELP/HVXC。只接 CBR。
        return Err(DecodeError::Unsupported);
    }
    let _buffer_fullness = br.read(8)?;
    if br.read(1)? != 0 || br.read(1)? != 0 {
        // otherDataPresent / crcCheckPresent。
        return Err(DecodeError::Unsupported);
    }
    Ok(config)
}

/// `AudioSpecificConfig()` 的定长前缀 + `GASpecificConfig`（LC 核心；1.6.0 起接 AOT=5/29）。
fn parse_audio_specific_config(br: &mut BitReader<'_>) -> Result<MuxConfig, DecodeError> {
    let object_type = br.read(5)? as u8;
    if object_type == 31 {
        // 31 = 6 位扩展 object type，必然是 LC 以外的东西。
        return Err(DecodeError::AacProfileUnsupported);
    }
    if !matches!(object_type, 2 | 5 | 29) {
        return Err(DecodeError::AacProfileUnsupported);
    }
    let sampling_index = br.read(4)? as u8;
    if sampling_index > 12 {
        // 13/14 保留；15 = 显式 24 位采样率，本库不接。
        return Err(DecodeError::Unsupported);
    }
    let sample_rate = SAMPLE_RATES
        .get(usize::from(sampling_index))
        .copied()
        .ok_or(DecodeError::InvalidData)?;
    let channel_config = br.read(4)? as u8;
    if channel_config != 1 && channel_config != 2 {
        // 0 = 由 PCE 描述；3..7 是多声道布局。
        return Err(DecodeError::Unsupported);
    }
    let (sbr_signaled, ps_signaled) = if object_type == 2 {
        (false, false)
    } else {
        // ISO/IEC 14496-3 1.7.3：AOT=5/29 在核心采样率/声道配置之后读扩展采样率与内嵌 AOT。
        let ext_index = br.read(4)? as u8;
        if ext_index > 12 {
            return Err(DecodeError::Unsupported);
        }
        let ext_rate = SAMPLE_RATES
            .get(usize::from(ext_index))
            .copied()
            .ok_or(DecodeError::InvalidData)?;
        if ext_rate != sample_rate.saturating_mul(2) {
            // 当前 SBR 上采样恒为 2×；扩展率不匹配不做猜测。
            return Err(DecodeError::Unsupported);
        }
        let nested = br.read(5)? as u8;
        if nested != 2 {
            return Err(DecodeError::AacProfileUnsupported);
        }
        (true, object_type == 29)
    };
    // GASpecificConfig：三个开关都必须为 0。
    if br.read(1)? != 0 {
        // frameLengthFlag == 1：960 样点帧，本库所有表都按 1024 标定。
        return Err(DecodeError::Unsupported);
    }
    if br.read(1)? != 0 {
        // dependsOnCoreCoder == 1：跟着核心编码器走，随后还有 14 位延迟。
        return Err(DecodeError::Unsupported);
    }
    if br.read(1)? != 0 {
        // extensionFlag == 1：扩展区内容未核定。
        return Err(DecodeError::Unsupported);
    }
    Ok(MuxConfig {
        object_type: 2,
        sampling_index,
        sample_rate,
        channel_config,
        sbr_signaled,
        ps_signaled,
    })
}
