//! `ics_info()`、`section_data()` 与语法元素入口（ISO/IEC 14496-3 4.4.1.1 / 4.4.2）。
//!
//! 目前只解到第一个语法元素的 `ics_info`：要跳过剩余 payload 必须先有 Huffman 码本，
//! 故此层不承诺整帧扫描。

use crate::error::DecodeError;

use alloc::vec::Vec;

use super::bits::BitReader;
use super::sfb::{MAX_SFB_LONG, MAX_SFB_SHORT};

/// 最多 8 个窗组（八短窗不合并时）。
pub const MAX_GROUPS: usize = 8;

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

    /// 每组的窗数（长窗恒为 1 组 1 窗）。
    ///
    /// 组的长度不是 `8/组数`：`grouping` 的 7 个位只表示"相邻两窗是否同组"，
    /// 所以组长度可以不等长（如 3+1+1+1+1+1），按平均值切分会把谱线写错位置。
    pub fn group_lengths(&self) -> ([usize; MAX_GROUPS], usize) {
        let mut lengths = [1usize; MAX_GROUPS];
        if !self.is_short() {
            return (lengths, 1);
        }
        let mut groups = 0usize;
        for i in 0..7 {
            let joined = self.scale_factor_grouping & (1 << (6 - i)) != 0;
            if joined {
                if let Some(slot) = lengths.get_mut(groups) {
                    *slot += 1;
                }
            } else {
                groups += 1;
            }
        }
        (lengths, groups + 1)
    }

    /// 窗组数：八短窗按 `scale_factor_grouping` 合并。
    ///
    /// 该字段的 7 个位依次对应窗 0-1 … 6-7 的边界：位为 1 表示两窗同组，
    /// 位为 0 才另起一组——极性别搞反，否则 `ms_used` 位数与段循环次数都会错。
    pub const fn window_groups(&self) -> usize {
        if self.is_short() {
            1 + 7 - (self.scale_factor_grouping & 0x7F).count_ones() as usize
        } else {
            1
        }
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

/// 每个窗组、每个比例因子带的码本号（`section_data()`）。
///
/// 只有前 `window_groups` 组、每组前 `max_sfb` 项有效；
/// `13/14/15` 分别是噪声带与两档强度立体声带。
pub type BandCodebooks = [[u8; MAX_SFB_LONG]; MAX_GROUPS];

/// 解析 `section_data()`；八短窗每个窗组各有一段。
///
/// 段长字段宽度按窗口类型分档（长窗 5 位、八短窗 3 位），且全 1 是 escape，
/// 需要继续读增量并累加——按固定 4 位读会让后续每一位整体错位（05 T51）。
/// `section_codebook == 12` 为保留值；05 T39：零长度段直接判错。
pub fn parse_section_data(
    br: &mut BitReader<'_>,
    max_sfb: u8,
    num_swb: usize,
    groups: usize,
    short: bool,
) -> Result<BandCodebooks, DecodeError> {
    let max_sfb = usize::from(max_sfb);
    let ceiling = if short { MAX_SFB_SHORT } else { MAX_SFB_LONG };
    if max_sfb > num_swb || max_sfb > ceiling || groups == 0 || groups > MAX_GROUPS {
        return Err(DecodeError::InvalidData);
    }
    let sect_bits = if short { 3 } else { 5 };
    let esc = (1usize << sect_bits) - 1;
    let mut cb = [[0u8; MAX_SFB_LONG]; MAX_GROUPS];
    for group in cb.iter_mut().take(groups) {
        let mut band = 0usize;
        while band < max_sfb {
            let codebook = br.read(4)? as u8;
            if codebook == 12 {
                return Err(DecodeError::InvalidData);
            }
            let mut len = 0usize;
            loop {
                let incr = br.read(sect_bits)? as usize;
                len += incr;
                if len > max_sfb {
                    return Err(DecodeError::InvalidData);
                }
                if incr != esc {
                    break;
                }
            }
            if len == 0 || band + len > max_sfb {
                return Err(DecodeError::InvalidData);
            }
            for slot in group.iter_mut().skip(band).take(len) {
                *slot = codebook;
            }
            band += len;
        }
    }
    Ok(cb)
}

/// `raw_data_block` 内的元素类型（`id_syn_ele`）。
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

/// CPE 里第二个声道的解码结果（M/S 合并需要两侧的谱线与码本）。
pub struct Channel {
    /// `global_gain`。
    pub global_gain: u8,
    /// 该声道的 `ics_info`（`common_window` 时与首声道相同）。
    pub ics: IcsInfo,
    /// `section_data()` 结果。
    pub sections: BandCodebooks,
    /// 该声道的比例因子。
    pub scf: super::scf::ScaleFactors,
    /// 该声道的脉冲补正（通常为 `None`）。
    pub pulse: Option<super::pulse::Pulse>,
    /// 该声道的 TNS 参数。
    pub tns: super::tns::TnsInfo,
    /// 该声道的反量化谱线（尚未做 PNS / M/S）。
    pub spec: [f32; super::spec::SPECTRUM_LEN],
}

/// `FIL` 里检出的 SBR 扩展负载位置（`extension_payload_type` 0x0D/0x0E 之后）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SbrExt {
    /// 负载在原始 payload 里的起始位偏移（绝对位号）。
    pub bit: usize,
    /// 负载位数（`count * 8 - 4`）。
    pub bits: usize,
    /// 0x0E（`EXT_SBR_DATA_CRC`）为真，负载头部有 10 位 CRC。
    pub crc: bool,
}

/// `raw_data_block` 开头第一个元素在 `section_data()` 之后能取到的字段。
pub struct ElementHead {
    /// 元素类型。
    pub id: ElementId,
    /// `element_instance_tag`；`End` 无此字段。
    pub instance_tag: u8,
    /// CPE 的 `common_window`。
    pub common_window: bool,
    /// CPE 的 `ms_mask_present`（仅 `common_window` 时存在）。
    pub ms_mask_present: u8,
    /// 逐组逐带 M/S 位图（`ms_mask_present == 1` 时存在，位序为组优先）。
    pub ms_used: u128,
    /// 首个声道的 `ics_info`（`End`/`Fil` 时为 `None`）。
    pub ics: Option<IcsInfo>,
    /// 首个声道的 `global_gain`（`End`/`Fil` 时为 `None`）。
    pub global_gain: Option<u8>,
    /// 首个声道的 `section_data()` 结果。
    pub sections: Option<BandCodebooks>,
    /// 首个声道的比例因子。
    pub scf: Option<super::scf::ScaleFactors>,
    /// 首个声道的反量化谱线。
    pub spec: Option<[f32; super::spec::SPECTRUM_LEN]>,
    /// 首个声道的脉冲补正。
    pub pulse: Option<super::pulse::Pulse>,
    /// 首个声道的 TNS 参数。
    pub tns: Option<super::tns::TnsInfo>,
    /// CPE 的第二个声道（SCE/LFE 时为 `None`）。
    pub second: Option<Channel>,
    /// DSE 的 `data_byte_align_flag`。
    pub byte_align: bool,
    /// FIL / DSE 跳过的字节数（其余元素为 0）。
    pub fill_bytes: u32,
    /// FIL 里检出的 SBR 扩展（0x0D/0x0E）；其余元素为 `None`。
    pub sbr: Option<SbrExt>,
}

/// 跳过 `bits` 位（按字节读，避免为"跳过"再开一条位路径）。
fn skip_bits(br: &mut BitReader<'_>, bits: usize) -> Result<(), DecodeError> {
    for _ in 0..bits / 8 {
        br.read(8)?;
    }
    for _ in 0..bits % 8 {
        br.read(1)?;
    }
    Ok(())
}

/// 对齐到字节边界（`data_byte_align_flag` 为 1 时）。
fn skip_to_byte(br: &mut BitReader<'_>) -> Result<(), DecodeError> {
    let rem = br.bits_read() % 8;
    if rem != 0 {
        skip_bits(br, 8 - rem)?;
    }
    Ok(())
}

/// 一个声道解完的五个结果：码本、比例因子、脉冲、TNS、谱线。
type ChannelPayload = (
    BandCodebooks,
    super::scf::ScaleFactors,
    Option<super::pulse::Pulse>,
    super::tns::TnsInfo,
    [f32; super::spec::SPECTRUM_LEN],
);

/// 解一个声道的负载：`section_data` → 比例因子 → 脉冲 → TNS → 频谱。
///
/// 顺序是规范定义的：`pulse_data()` 与 `tns_data()` 夹在比例因子和谱线之间，
/// 少读或错序都会让 `spectral_data` 从错位处开始（05 T73）。
fn channel_payload(
    br: &mut BitReader<'_>,
    ics: &IcsInfo,
    sampling_index: u8,
    gain: u8,
) -> Result<ChannelPayload, DecodeError> {
    let sections = sections_for(br, ics, sampling_index)?;
    let scf = super::scf::parse_scalefactors(br, ics, &sections, gain)?;
    let pulse = super::pulse::parse(br)?;
    let tns = super::tns::parse(br, ics)?;
    // gain_control_data 的 present 位必须读掉；SSR 才可能为 1，LC 下出现即判不支持（05 T76）
    if br.read(1)? != 0 {
        return Err(DecodeError::Unsupported);
    }
    // 八短窗不允许出现脉冲工具：位已按语法读掉，这里按规范/FFmpeg 判错（05 T82）
    if pulse.is_some() && ics.is_short() {
        return Err(DecodeError::InvalidData);
    }
    let spec =
        super::spec::decode_spectrum(br, ics, &sections, &scf, sampling_index, pulse.as_ref())?;
    Ok((sections, scf, pulse, tns, spec))
}

/// 解 `raw_data_block` 开头的第一个元素。
///
/// 一个 `raw_data_block` 可以含多个元素（05 T77：只听第一个会漏掉同一帧后面的声道对，
/// 也会把 `FIL` 当成"整帧没有音频"），需要逐个元素时用 [`parse_block`]。
pub fn parse_head(payload: &[u8], sampling_index: u8) -> Result<ElementHead, DecodeError> {
    parse_element(&mut BitReader::new(payload), sampling_index)
}

/// 逐元素解完一个 `raw_data_block`（`FIL`/`DSE` 只记长度，不产出谱线）。
pub fn parse_block(payload: &[u8], sampling_index: u8) -> Result<Vec<ElementHead>, DecodeError> {
    let mut out = Vec::new();
    parse_block_into(payload, sampling_index, &mut out)?;
    Ok(out)
}

/// 同 [`parse_block`]，但复用调用方的缓冲。
///
/// 热路径（`read_*`）必须走这个版本：缓冲容量在首帧后稳定，之后不再分配（03 第三编 3.1）。
pub fn parse_block_into(
    payload: &[u8],
    sampling_index: u8,
    out: &mut Vec<ElementHead>,
) -> Result<(), DecodeError> {
    out.clear();
    let mut br = BitReader::new(payload);
    loop {
        let head = parse_element(&mut br, sampling_index)?;
        let end = head.id == ElementId::End;
        out.push(head);
        if end {
            return Ok(());
        }
    }
}

/// 解一个元素。
///
/// CCE / PCE 需要更多语法，当前返回 `Unsupported`。
pub fn parse_element(
    br: &mut BitReader<'_>,
    sampling_index: u8,
) -> Result<ElementHead, DecodeError> {
    let id = match br.read(3)? {
        0 => ElementId::Sce,
        1 => ElementId::Cpe,
        2 => ElementId::Cce,
        3 => ElementId::Lfe,
        4 => ElementId::Dse,
        5 => ElementId::Pce,
        6 => ElementId::Fil,
        7 => ElementId::End,
        _ => return Err(DecodeError::InvalidData),
    };
    let mut head = ElementHead {
        id,
        instance_tag: 0,
        common_window: false,
        ms_mask_present: 0,
        ms_used: 0,
        ics: None,
        global_gain: None,
        sections: None,
        scf: None,
        spec: None,
        pulse: None,
        tns: None,
        second: None,
        byte_align: false,
        fill_bytes: 0,
        sbr: None,
    };
    match id {
        ElementId::Sce | ElementId::Lfe => {
            head.instance_tag = br.read(4)? as u8;
            let gain = br.read(8)? as u8;
            let ics = IcsInfo::parse(br)?;
            head.global_gain = Some(gain);
            let (sections, scf, pulse, tns, spec) =
                channel_payload(br, &ics, sampling_index, gain)?;
            head.spec = Some(spec);
            head.pulse = pulse;
            head.tns = Some(tns);
            head.scf = Some(scf);
            head.sections = Some(sections);
            head.ics = Some(ics);
        }
        ElementId::Cpe => {
            head.instance_tag = br.read(4)? as u8;
            head.common_window = br.read(1)? != 0;
            if head.common_window {
                let ics = IcsInfo::parse(br)?;
                head.ms_mask_present = br.read(2)? as u8;
                if head.ms_mask_present == 3 {
                    // 05 T45：3 是 scalable AAC 的保留值，不是"全带 M/S"
                    return Err(DecodeError::Unsupported);
                }
                if head.ms_mask_present == 1 {
                    // ms_used：组数 × max_sfb 个位，漏算窗组会让后续每一位整体错位
                    let bits = ics.window_groups() * usize::from(ics.max_sfb);
                    for bit in 0..bits {
                        if br.read(1)? != 0 {
                            head.ms_used |= 1u128 << bit;
                        }
                    }
                }
                let gain = br.read(8)? as u8;
                head.global_gain = Some(gain);
                let (sections, scf, pulse, tns, spec) =
                    channel_payload(br, &ics, sampling_index, gain)?;
                head.spec = Some(spec);
                head.pulse = pulse;
                head.tns = Some(tns);
                head.scf = Some(scf);
                head.sections = Some(sections);
                head.ics = Some(ics);
                let gain2 = br.read(8)? as u8;
                let (sections2, scf2, pulse2, tns2, spec2) =
                    channel_payload(br, &ics, sampling_index, gain2)?;
                head.second = Some(Channel {
                    global_gain: gain2,
                    ics,
                    sections: sections2,
                    scf: scf2,
                    pulse: pulse2,
                    tns: tns2,
                    spec: spec2,
                });
            } else {
                let gain = br.read(8)? as u8;
                let ics = IcsInfo::parse(br)?;
                head.global_gain = Some(gain);
                let (sections, scf, pulse, tns, spec) =
                    channel_payload(br, &ics, sampling_index, gain)?;
                head.spec = Some(spec);
                head.pulse = pulse;
                head.tns = Some(tns);
                head.scf = Some(scf);
                head.sections = Some(sections);
                head.ics = Some(ics);
                let gain2 = br.read(8)? as u8;
                let ics2 = IcsInfo::parse(br)?;
                let (sections2, scf2, pulse2, tns2, spec2) =
                    channel_payload(br, &ics2, sampling_index, gain2)?;
                head.second = Some(Channel {
                    global_gain: gain2,
                    ics: ics2,
                    sections: sections2,
                    scf: scf2,
                    pulse: pulse2,
                    tns: tns2,
                    spec: spec2,
                });
            }
        }
        ElementId::Dse => {
            // data_stream_element：tag 4 位、对齐标志 1 位、长度 8 位（255 时再加 8 位）
            head.instance_tag = br.read(4)? as u8;
            head.byte_align = br.read(1)? != 0;
            let mut count = br.read(8)? as usize;
            if count == 255 {
                // 8 位扩展计数为 0 时，参考实现的无符号减一会回绕成巨大值后判错；
                // 这里直接判错，避免 `0 - 1` 下溢 panic（fuzz 实测）。
                let esc = br.read(8)? as usize;
                count = count
                    .checked_add(esc)
                    .and_then(|v| v.checked_sub(1))
                    .ok_or(DecodeError::InvalidData)?;
            }
            head.fill_bytes = count as u32;
            if head.byte_align {
                skip_to_byte(br)?;
            }
            skip_bits(br, count * 8)?;
        }
        ElementId::Cce | ElementId::Pce => return Err(DecodeError::Unsupported),
        ElementId::Fil => {
            // fill_element：4 位计数，15 表示再接 8 位扩展计数
            let mut count = br.read(4)? as usize;
            if count == 15 {
                // 同上：扩展计数 0 判错，不许靠无符号回绕兜底。
                let esc = br.read(8)? as usize;
                count = count
                    .checked_add(esc)
                    .and_then(|v| v.checked_sub(1))
                    .ok_or(DecodeError::InvalidData)?;
            }
            head.fill_bytes = count as u32;
            // 首个 4 位是 `extension_payload_type`：0x0D/0x0E 即 SBR 扩展数据（09 C-51）；
            // 这里只记录负载位偏移/长度/CRC 标志，由帧解码器交给 SBR 解码或 PS 拒收。
            if count > 0 {
                let ext = br.read(4)?;
                let bits = count * 8 - 4;
                if ext == 0x0D || ext == 0x0E {
                    head.sbr = Some(SbrExt {
                        bit: br.bits_read(),
                        bits,
                        crc: ext == 0x0E,
                    });
                }
                skip_bits(br, bits)?;
            }
        }
        ElementId::End => {}
    }
    Ok(head)
}

/// 按 `ics_info` 取带数并解 `section_data()`。
fn sections_for(
    br: &mut BitReader<'_>,
    ics: &IcsInfo,
    sampling_index: u8,
) -> Result<BandCodebooks, DecodeError> {
    let num_swb =
        super::sfb::num_swb(sampling_index, ics.is_short()).ok_or(DecodeError::Unsupported)?;
    parse_section_data(
        br,
        ics.max_sfb,
        num_swb,
        ics.window_groups(),
        ics.is_short(),
    )
}
