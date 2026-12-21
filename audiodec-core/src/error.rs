//! 错误类型（01 第六编、04 第六编）。
//!
//! 错误分级必须可区分：`InvalidData`（码流错）/ `LimitExceeded`（我方预算拒绝）/
//! `Unsupported`（能力外），见 07 U8。

/// 数据源层错误（L1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceError {
    /// 底层读写失败。
    Io,
    /// 源不支持该操作（典型：不可 seek 的流）。
    Unsupported,
    /// 定位越界。
    InvalidPos,
    /// 分配失败。
    OutOfMemory,
    /// 触达我方预算上限。
    LimitExceeded,
    /// 数据源自己解析出的结构错误（容器层，例如 Ogg 页 CRC 不符，C-49）。
    Malformed,
}

impl SourceError {
    /// 稳定标识，供错误串使用；不得本地化。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Io => "io",
            Self::Unsupported => "unsupported",
            Self::InvalidPos => "invalid_pos",
            Self::OutOfMemory => "out_of_memory",
            Self::LimitExceeded => "limit_exceeded",
            Self::Malformed => "malformed",
        }
    }
}

/// 解码层错误（L4 及以上）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// 底层读写失败。
    Io,
    /// 格式或特性不支持。
    Unsupported,
    /// 码流损坏或不自洽。
    InvalidData,
    /// 参数非法（容量不足一帧、定位参数越界等）。
    InvalidArg,
    /// 分配失败。
    OutOfMemory,
    /// 触达资源/迭代上限（防御性拒绝）。
    LimitExceeded,
    /// 未 open。
    NotOpen,
    /// 整条流找不到任何 ADTS 同步字（不是 AAC 文件）。
    NotAac,
    /// ADTS 扫描窗口内找不到合法头（可能是 AAC，但前导垃圾超出 `LEAD_IN_SCAN`
    /// 或码流损坏）；与本枚举其余变体不同，这一条对用户是可恢复的。
    HeaderNotFound,
    /// 内部错误或已 poisoned。
    Internal,
    /// HE-AAC SBR 路径未支持（如显式 `AOT=5` 配置）：与 PS/普通 AAC 区分（09 C-51 v4 §五）。
    HeAacSbrUnsupported,
    /// HE-AACv2 PS 未支持：`AOT=29`、`0x548 psPresent=1` 或带内 PS 扩展（09 C-51 v4 §五）。
    HeAacPsUnsupported,
    /// 其余 AAC profile / 配置不支持（Main/SSR/LTP/ADIF 等）。
    AacProfileUnsupported,
}

impl From<SourceError> for DecodeError {
    fn from(err: SourceError) -> Self {
        DecodeError::from_source(err)
    }
}

impl DecodeError {
    /// 稳定标识，供 C ABI 错误串使用；不得本地化。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Io => "io",
            Self::Unsupported => "unsupported",
            Self::InvalidData => "invalid_data",
            Self::InvalidArg => "invalid_arg",
            Self::OutOfMemory => "out_of_memory",
            Self::LimitExceeded => "limit_exceeded",
            Self::NotOpen => "not_open",
            Self::NotAac => "not_aac",
            Self::HeaderNotFound => "header_not_found",
            Self::Internal => "internal",
            Self::HeAacSbrUnsupported => "he_aac_sbr_unsupported",
            Self::HeAacPsUnsupported => "he_aac_ps_unsupported",
            Self::AacProfileUnsupported => "aac_profile_unsupported",
        }
    }

    /// 由数据源错误映射，保留"能力外 / 预算拒绝 / 其余"的区分（07 U8）。
    pub const fn from_source(err: SourceError) -> Self {
        match err {
            SourceError::Io => Self::Io,
            SourceError::Unsupported => Self::Unsupported,
            SourceError::InvalidPos => Self::InvalidArg,
            SourceError::OutOfMemory => Self::OutOfMemory,
            SourceError::LimitExceeded => Self::LimitExceeded,
            SourceError::Malformed => Self::InvalidData,
        }
    }
}
