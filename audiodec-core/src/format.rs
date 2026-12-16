//! 输出格式与状态机（02 第四编、01 第二编）。

/// 样本类型：整数或浮点。`PcmFormat` 报的是**源原生**格式（C-05）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    /// 定点 PCM。
    Int,
    /// IEEE 浮点。
    Float,
}

impl SampleFormat {
    /// 稳定标识：`int` / `float`。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Int => "int",
            Self::Float => "float",
        }
    }

    /// 供 C ABI 使用的数值编码：0 = int，1 = float。
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Int => 0,
            Self::Float => 1,
        }
    }
}

/// 源原生 PCM 格式。`open()` 成功后不可变（T13）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmFormat {
    /// 采样率（Hz）。
    pub sample_rate: u32,
    /// 声道数，1..=8。
    pub channels: u8,
    /// 容器位深。
    pub bits_per_sample: u8,
    /// 有效位深；非 EXTENSIBLE 时等于 `bits_per_sample`。
    pub valid_bits: u8,
    /// 样本类型。
    pub sample_format: SampleFormat,
    /// EXTENSIBLE 的 `dwChannelMask`；普通 PCM 为 `None`。
    pub channel_mask: Option<u32>,
}

impl PcmFormat {
    /// 未打开时对外暴露的哨兵值（02 4.1）。
    pub const EMPTY: Self = Self {
        sample_rate: 0,
        channels: 0,
        bits_per_sample: 0,
        valid_bits: 0,
        sample_format: SampleFormat::Int,
        channel_mask: None,
    };

    /// 是否为哨兵值。
    pub const fn is_empty(&self) -> bool {
        self.sample_rate == 0 || self.channels == 0
    }
}

/// 解码器状态机（02 4.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoderState {
    /// 初始态或 close 之后。
    Closed,
    /// 可读可 seek。
    Opened,
    /// 曾 panic 或不可恢复内部错误，只能 close。
    Poisoned,
}

impl DecoderState {
    /// 供 C ABI 使用的数值编码：0 = closed，1 = opened，2 = poisoned。
    pub const fn as_i32(self) -> i32 {
        match self {
            Self::Closed => 0,
            Self::Opened => 1,
            Self::Poisoned => 2,
        }
    }
}
