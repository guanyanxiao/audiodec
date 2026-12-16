//! 位深与样本类型换算（02 第五编，裁定 C-05）。
//!
//! 三条固定路径 `read_i16` / `read_i32` / `read_f32` 在这里各实现一次，
//! 由解码器用**具体源类型**调用，从而在编译期单态化——热路径不出现逐样本分支。
//!
//! 换算规则（不得改动，改动须先在 09 立项）：
//! - `i16`：u8 `(v-128)<<8`、s16 恒等、s24 `>>8`、s32 `>>16`、float `round(clamp(×32768))`
//! - `i32`：u8 `(v-128)<<24`、s16 `<<16`、s24 `<<8`、s32 恒等、float `round(clamp(×2^31))`
//! - `f32`：按 128 / 32768 / 8388608 / 2^31 归一，float 原值

/// 源侧样本：能从字节流解析出定长容器值。
///
/// 容器值一律按**容器满量程**给出。WAV EXTENSIBLE 的有效位深样本是 MSB 对齐
/// （左对齐）存放，位深不足时低位补零，因此容器值本身已是满量程，
/// 不需要再右移（见 `fallback/rules.md` F-001）。
pub trait RawSample: Copy {
    /// 容器字节数。
    const BYTES: usize;
    /// 从 `bytes` 起始处解析；长度不足返回 `None`。
    fn parse(bytes: &[u8]) -> Option<Self>;
}

/// 目标侧转换：把源样本转成调用方要求的类型。
pub trait CastFrom<S> {
    /// 执行换算；不抖动、不软限幅（02 5.4）。
    fn cast(src: S) -> Self;
}

/// 小端取 `N` 字节到 `u64` 累加器；越界返回 `None`。
#[inline]
fn le_accum(bytes: &[u8], n: usize) -> Option<u64> {
    let mut acc: u64 = 0;
    let mut i = 0;
    while i < n {
        let b = *bytes.get(i)?;
        acc |= u64::from(b) << (8 * i);
        i += 1;
    }
    Some(acc)
}

/// 8-bit 无符号 PCM 的偏移形式：`v - 128` 后按 `i8` 承载（02 5.1）。
#[derive(Clone, Copy)]
pub struct PcmU8(pub i8);

impl RawSample for PcmU8 {
    const BYTES: usize = 1;

    fn parse(bytes: &[u8]) -> Option<Self> {
        let v = *bytes.first()?;
        // 中心 128：转成有符号量再进换算层。
        Some(Self((i16::from(v) - 128) as i8))
    }
}

/// 16-bit 有符号 PCM。
#[derive(Clone, Copy)]
pub struct PcmS16(pub i16);

impl RawSample for PcmS16 {
    const BYTES: usize = 2;

    fn parse(bytes: &[u8]) -> Option<Self> {
        let raw = le_accum(bytes, 2)?;
        // 2 字节容器 → i16，截断即所求位宽。
        Some(Self(raw as u16 as i16))
    }
}

/// 24-bit 有符号 PCM，落到 `i32` 容器并已符号扩展。
#[derive(Clone, Copy)]
pub struct PcmS24(pub i32);

impl RawSample for PcmS24 {
    const BYTES: usize = 3;

    fn parse(bytes: &[u8]) -> Option<Self> {
        let raw = le_accum(bytes, 3)?;
        let signed = if raw & 0x0080_0000 != 0 {
            // 符号扩展：补满高 8 位（不是左移）。
            (raw | 0xFF00_0000) as u32 as i32
        } else {
            raw as u32 as i32
        };
        Some(Self(signed))
    }
}

/// 32-bit 定点容器（EXTENSIBLE 24-in-32 亦按满量程存放）。
#[derive(Clone, Copy)]
pub struct PcmS32(pub i32);

impl RawSample for PcmS32 {
    const BYTES: usize = 4;

    fn parse(bytes: &[u8]) -> Option<Self> {
        let raw = le_accum(bytes, 4)?;
        Some(Self(raw as u32 as i32))
    }
}

/// IEEE-754 单精度源。
#[derive(Clone, Copy)]
pub struct PcmF32(pub f32);

impl RawSample for PcmF32 {
    const BYTES: usize = 4;

    fn parse(bytes: &[u8]) -> Option<Self> {
        let raw = le_accum(bytes, 4)?;
        // 按位模式解释，绝不按整数比例缩放（T16）。
        Some(Self(f32::from_bits(raw as u32)))
    }
}

/// IEEE-754 双精度源。
#[derive(Clone, Copy)]
pub struct PcmF64(pub f64);

impl RawSample for PcmF64 {
    const BYTES: usize = 8;

    fn parse(bytes: &[u8]) -> Option<Self> {
        let raw = le_accum(bytes, 8)?;
        Some(Self(f64::from_bits(raw)))
    }
}

/// 就近取整（半数远离零）——`core` 无 `f32::round`，故手写以保证跨平台一致。
#[inline]
fn round_half_away(x: f32) -> f32 {
    if x >= 0.0 {
        x + 0.5
    } else {
        x - 0.5
    }
}

/// 浮点 → 定点：NaN 归 0，越界饱和到 `i32` 极值。
#[inline]
fn float_to_i32(x: f32, scale: f32) -> i32 {
    // NaN 不落库（07 2.3 注）：解码器输出非有限值属损坏数据。
    if x.is_nan() {
        return 0;
    }
    let scaled = round_half_away(x * scale);
    if scaled >= 2_147_483_647.0 {
        i32::MAX
    } else if scaled <= -2_147_483_648.0 {
        i32::MIN
    } else {
        scaled as i32
    }
}

macro_rules! cast_to_i16 {
    ($src:ty, $v:ident, $body:expr) => {
        impl CastFrom<$src> for i16 {
            #[inline]
            fn cast(src: $src) -> Self {
                let $v = src.0;
                $body
            }
        }
    };
}

cast_to_i16!(PcmU8, v, (v as i16) << 8);
cast_to_i16!(PcmS16, v, v);
// s24 → i16 取高 16 位：算术右移后截断低位是规则本身（02 5.1）。
cast_to_i16!(PcmS24, v, (v >> 8) as i16);
cast_to_i16!(PcmS32, v, (v >> 16) as i16);
cast_to_i16!(
    PcmF32,
    v,
    float_to_i32(v, 32_768.0).clamp(-32_768, 32_767) as i16
);
cast_to_i16!(
    PcmF64,
    v,
    float_to_i32(v as f32, 32_768.0).clamp(-32_768, 32_767) as i16
);

macro_rules! cast_to_i32 {
    ($src:ty, $v:ident, $body:expr) => {
        impl CastFrom<$src> for i32 {
            #[inline]
            fn cast(src: $src) -> Self {
                let $v = src.0;
                $body
            }
        }
    };
}

cast_to_i32!(PcmU8, v, (v as i32) << 24);
cast_to_i32!(PcmS16, v, (v as i32) << 16);
cast_to_i32!(PcmS24, v, v << 8);
cast_to_i32!(PcmS32, v, v);
cast_to_i32!(PcmF32, v, float_to_i32(v, 2_147_483_648.0));
cast_to_i32!(PcmF64, v, float_to_i32(v as f32, 2_147_483_648.0));

macro_rules! cast_to_f32 {
    ($src:ty, $v:ident, $body:expr) => {
        impl CastFrom<$src> for f32 {
            #[inline]
            fn cast(src: $src) -> Self {
                let $v = src.0;
                $body
            }
        }
    };
}

cast_to_f32!(PcmU8, v, f32::from(v) / 128.0);
cast_to_f32!(PcmS16, v, f32::from(v) / 32_768.0);
cast_to_f32!(PcmS24, v, v as f32 / 8_388_608.0);
cast_to_f32!(PcmS32, v, v as f32 / 2_147_483_648.0);
cast_to_f32!(PcmF32, v, v);
cast_to_f32!(PcmF64, v, v as f32);
