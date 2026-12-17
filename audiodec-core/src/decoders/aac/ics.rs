//! `ics_info()` 与语法元素入口（ISO/IEC 14496-3 4.4.1.1 / 4.4.2）。
//!
//! 目前只解到第一个语法元素的 `ics_info`：要跳过剩余 payload 必须先有 Huffman 码本，
//! 故此层不承诺整帧扫描。

use crate::error::DecodeError;

use super::bits::BitReader;

/// 窗序列（`window_sequence`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowSequence {
    /// 仅长窗（1024 样点）。
    OnlyLong,
    /// 长起始（长→短过渡）。
    LongStart,
    /// 八短窗（8×128 样点）。
    EightShort,
    /// 长结束（短→长过渡）。
    LongStop,
}

/// `ics_info()`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IcsInfo {
    /// 窗序列。
    pub window_sequence: WindowSequence,
    /// 窗形（0 正弦窗 / 1 KBD）。
    pub window_shape: bool,
    /// 最大比例因子带号。
    pub max_sfb: u8,
    /// 短窗分组，位 6 是第 0 对。
    pub scale_factor_grouping: u8,
}

impl IcsInfo {
    /// 占位值。
    pub const fn zero() -> Self {
        Self {
            window_sequence: WindowSequence::OnlyLong,
            window_shape: false,
            max_sfb: 0,
            scale_factor_grouping: 0,
        }
    }

    /// 是否八短窗。
    pub const fn is_short(&self) -> bool {
        matches!(self.window_sequence, WindowSequence::EightShort)
    }

    /// 解析 `ics_info()`。
    pub fn parse(br: &mut BitReader<'_>) -> Result<Self, DecodeError> {
        if br.read(1)? != 0 {
            // ics_reserved_bit 必须为 0
            return Err(DecodeError::InvalidData);
        }
        let window_sequence = match br.read(2)? {
            0 => WindowSequence::OnlyLong,
            1 => WindowSequence::LongStart,
            2 => WindowSequence::EightShort,
            3 => WindowSequence::LongStop,
            _ => return Err(DecodeError::Internal),
        };
        let window_shape = br.read(1)? != 0;
        if window_sequence == WindowSequence::EightShort {
            let max_sfb = br.read(4)? as u8;
            let grouping = br.read(7)? as u8;
            return Ok(Self {
                window_sequence,
                window_shape,
                max_sfb,
                scale_factor_grouping: grouping,
            });
        }
        let max_sfb = br.read(6)? as u8;
        if br.read(1)? != 0 {
            // predictor_data_present：LC 不使用预测，出现即不支持
            return Err(DecodeError::Unsupported);
        }
        Ok(Self {
            window_sequence,
            window_shape,
            max_sfb,
            scale_factor_grouping: 0,
        })
    }
}

/// 语法元素 ID（`id_syn_ele`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementId {
    /// 单声道元素。
    Sce,
    /// 声道对元素。
    Cpe,
    /// 耦合声道元素。
    Cce,
    /// 低频效果。
    Lfe,
    /// 数据流元素。
    Dse,
    /// 节目配置元素。
    Pce,
    /// 填充。
    Fil,
    /// 结束。
    End,
}

/// 一个 `raw_data_block` 开头解出的信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ElementHead {
    /// 元素类型。
    pub id: ElementId,
    /// `element_instance_tag`；`End` 无此字段。
    pub instance_tag: u8,
    /// CPE 的 `common_window`。
    pub common_window: bool,
    /// CPE 的 `ms_mask_present`（仅 `common_window` 时存在）。
    pub ms_mask_present: u8,
    /// 首个声道的 `ics_info`（`End`/`Fil` 时为 `None`）。
    pub ics: Option<IcsInfo>,
}

/// 解 `raw_data_block` 开头的第一个元素，直到 `ics_info()` 为止。
///
/// CCE / DSE / PCE 需要更多语法才能走到 `ics_info`，当前返回 `Unsupported`。
pub fn parse_head(payload: &[u8]) -> Result<ElementHead, DecodeError> {
    let mut br = BitReader::new(payload);
    let id = match br.read(3)? {
        0 => ElementId::Sce,
        1 => ElementId::Cpe,
        2 => ElementId::Cce,
        3 => ElementId::Lfe,
        4 => ElementId::Dse,
        5 => ElementId::Pce,
        6 => ElementId::Fil,
        _ => ElementId::End,
    };
    let mut head = ElementHead {
        id,
        instance_tag: 0,
        common_window: false,
        ms_mask_present: 0,
        ics: None,
    };
    match id {
        ElementId::Sce | ElementId::Lfe => {
            head.instance_tag = br.read(4)? as u8;
            let _global_gain = br.read(8)?;
            head.ics = Some(IcsInfo::parse(&mut br)?);
        }
        ElementId::Cpe => {
            head.instance_tag = br.read(4)? as u8;
            head.common_window = br.read(1)? != 0;
            if head.common_window {
                head.ics = Some(IcsInfo::parse(&mut br)?);
                head.ms_mask_present = br.read(2)? as u8;
                if head.ms_mask_present == 3 {
                    // 05 T45：3 是 scalable AAC 的保留值，不是"全带 M/S"
                    return Err(DecodeError::Unsupported);
                }
            } else {
                let _global_gain = br.read(8)?;
                head.ics = Some(IcsInfo::parse(&mut br)?);
            }
        }
        ElementId::Cce | ElementId::Dse | ElementId::Pce => return Err(DecodeError::Unsupported),
        ElementId::Fil | ElementId::End => {}
    }
    Ok(head)
}
