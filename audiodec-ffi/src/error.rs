//! ABI 错误码与 `reason_code` 常量表（02 7.4、7.5）。
//!
//! `reason_code` 一经发布永不改拼写、永不本地化；新增须在 05 登记对应 T 项。

/// 成功。`read` 时 `elems_written == 0` 表示 EOF。
pub const OK: i32 = 0;
/// 码流损坏/不自洽。
pub const INVALID_DATA: i32 = -1;
/// 格式或特性不支持（含 seek 不支持）。
pub const UNSUPPORTED: i32 = -2;
/// 底层读写失败。
pub const IO_ERROR: i32 = -3;
/// 分配失败。
pub const OUT_OF_MEMORY: i32 = -4;
/// 必需指针为 NULL。
pub const NULL_PTR: i32 = -5;
/// 未 open。
pub const NOT_OPEN: i32 = -6;
/// 参数非法。
pub const INVALID_ARG: i32 = -7;
/// 触达资源/迭代上限。
pub const LIMIT_EXCEEDED: i32 = -8;
/// 内部错误 / poisoned。
pub const INTERNAL: i32 = -9;

/// 错误串里的 `FORMAT` 段缺省值（尚未探测出格式时）。
pub const FORMAT_ABI: &str = "ABI";

/// `reason_code` 常量区。
pub mod reason {
    /// 任何必需指针为 NULL。
    pub const NULL_PTR: &str = "null_ptr";
    /// ctx 已 poisoned，只允许 close/free。
    pub const POISONED: &str = "poisoned";
    /// 未 open 就调用读写。
    pub const NOT_OPEN: &str = "not_open";
    /// 容量不足一帧（`buffer_capacity_elems < channels`）。
    pub const BUFFER_TOO_SMALL: &str = "buffer_too_small";
    /// 已处于 opened 状态又调 open。
    pub const ALREADY_OPEN: &str = "already_open";
    /// 参数非法（非法 UTF-8、长度 0 等）。
    pub const INVALID_ARG: &str = "invalid_arg";
    /// 入参字节数超过 2GiB 上限（C-04）。
    pub const MEMORY_TOO_LARGE: &str = "memory_too_large";
    /// 底层读写失败。
    pub const IO_ERROR: &str = "io_error";
    /// 码流损坏或不自洽。
    pub const INVALID_DATA: &str = "invalid_data";
    /// 分配失败。
    pub const OUT_OF_MEMORY: &str = "out_of_memory";
    /// 触达资源/迭代上限。
    pub const LIMIT_EXCEEDED: &str = "limit_exceeded";
    /// 探测不出支持的格式。
    pub const PROBE_UNSUPPORTED: &str = "no_supported_magic";
    /// 探测读不到足够字节。
    pub const PROBE_TOO_SHORT: &str = "header_too_short";
    /// 格式已识别但 M1 尚未实现（FLAC/MP3/AAC）。
    pub const FORMAT_NOT_IMPLEMENTED: &str = "format_not_implemented";
    /// 源不可 seek。
    pub const SEEK_UNSUPPORTED: &str = "seek_unsupported";
    /// 内部错误（含 panic 被捕获）。
    pub const INTERNAL: &str = "internal";
    /// 历史值（1.2.0 及以前）；1.3.0 起本库不再发出，仅保留常量供兼容查询（09 C-51 v4 §五）。
    #[allow(dead_code)]
    pub const HE_AAC_UNSUPPORTED: &str = "he_aac_unsupported";
    /// HE-AAC SBR 路径未支持（09 C-51 v4 §五）。
    pub const HE_AAC_SBR_UNSUPPORTED: &str = "he_aac_sbr_unsupported";
    /// HE-AACv2 PS 未支持（09 C-51 v4 §五）。
    pub const HE_AAC_PS_UNSUPPORTED: &str = "he_aac_ps_unsupported";
    /// 其余 AAC profile / 配置不支持（Main/SSR/LTP/ADIF 等）。
    pub const AAC_PROFILE_UNSUPPORTED: &str = "aac_profile_unsupported";
}

use audiodec_core::DecodeError;

/// `DecodeError` → (`ABI 错误码`, `reason_code`)。
pub fn map_decode(err: DecodeError) -> (i32, &'static str) {
    match err {
        DecodeError::Io => (IO_ERROR, reason::IO_ERROR),
        DecodeError::Unsupported => (UNSUPPORTED, reason::FORMAT_NOT_IMPLEMENTED),
        DecodeError::InvalidData => (INVALID_DATA, reason::INVALID_DATA),
        DecodeError::InvalidArg => (INVALID_ARG, reason::INVALID_ARG),
        DecodeError::OutOfMemory => (OUT_OF_MEMORY, reason::OUT_OF_MEMORY),
        DecodeError::LimitExceeded => (LIMIT_EXCEEDED, reason::LIMIT_EXCEEDED),
        DecodeError::NotOpen => (NOT_OPEN, reason::NOT_OPEN),
        // AAC 侧的可区分拒绝（09 C-30 第 6 项第 4 条）：不新增 ABI 错误码，
        // 「不是 AAC」沿用 unsupported，「有同步字但凑不出头」沿用 invalid_data。
        DecodeError::NotAac => (UNSUPPORTED, reason::FORMAT_NOT_IMPLEMENTED),
        DecodeError::HeaderNotFound => (INVALID_DATA, reason::INVALID_DATA),
        DecodeError::Internal => (INTERNAL, reason::INTERNAL),
        DecodeError::HeAacSbrUnsupported => (UNSUPPORTED, reason::HE_AAC_SBR_UNSUPPORTED),
        DecodeError::HeAacPsUnsupported => (UNSUPPORTED, reason::HE_AAC_PS_UNSUPPORTED),
        DecodeError::AacProfileUnsupported => (UNSUPPORTED, reason::AAC_PROFILE_UNSUPPORTED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use audiodec_core::DecodeError;

    #[test]
    fn three_tier_reason_codes_and_abi() {
        // 09 C-51 v4 §五：ABI 状态码仍 UNSUPPORTED；reason_code 为稳定字符串契约。
        let cases = [
            (DecodeError::HeAacSbrUnsupported, "he_aac_sbr_unsupported"),
            (DecodeError::HeAacPsUnsupported, "he_aac_ps_unsupported"),
            (
                DecodeError::AacProfileUnsupported,
                "aac_profile_unsupported",
            ),
        ];
        for (err, want) in cases {
            let (code, reason) = map_decode(err);
            assert_eq!(code, UNSUPPORTED);
            assert_eq!(reason, want);
            assert_eq!(err.as_str(), want);
        }
        // 非 AAC 的通用 unsupported 仍映射 format_not_implemented。
        let (code, reason) = map_decode(DecodeError::Unsupported);
        assert_eq!((code, reason), (UNSUPPORTED, "format_not_implemented"));
    }
}
