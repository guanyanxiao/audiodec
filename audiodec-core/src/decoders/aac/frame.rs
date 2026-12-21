//! 整帧组装：`raw_data_block` → 每声道 PCM。
//!
//! 顺序按规范与参考实现（05 T84）：元素循环 → 逐声道反量化谱线（含脉冲补正）
//! → PNS → M/S（仅 CPE，且同一带两侧都是普通码本）→ TNS → IMDCT → 加窗 → 帧间重叠。
//! 归一化 `2/M` 在合成阶段补（05 T79），变换核本身保持定义式原样。

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::adts::SAMPLE_RATES;
use super::ics::{self, ElementHead, ElementId, IcsInfo};
use super::imdct::imdct;
use super::pns::PnsState;
use super::sbr::{SbrState, ELEM_CPE, ELEM_SCE, SBR_FRAME_SAMPLES};
use super::spec::SPECTRUM_LEN;
use super::stereo;
use super::tns;
use super::window::{self, Overlap, Shape};
use crate::error::DecodeError;

/// 一帧输出的采样数。
pub const FRAME_SAMPLES: usize = window::FRAME_LEN;
/// 单帧每声道输出上限（SBR 双倍上采样后 2048）。
pub const MAX_FRAME_SAMPLES: usize = SBR_FRAME_SAMPLES;
/// 短窗单窗谱线数。
const SHORT_SPEC: usize = 128;

/// 一帧解出后的信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameInfo {
    /// 声道数（1 或 2）。
    pub channels: usize,
    /// 本帧写入的采样数（正常为 1024，纯填充帧为 0）。
    pub samples: usize,
}

/// 单个声道的跨帧状态。
struct ChannelState {
    overlap: Overlap,
    prev_shape: Shape,
}

impl ChannelState {
    const fn new() -> Self {
        Self {
            overlap: Overlap::new(),
            prev_shape: Shape::Sine,
        }
    }
}

/// 一个元素实例（`id_syn_ele` + `element_instance_tag`）的跨帧状态。
struct ElementState {
    id: u8,
    tag: u8,
    channels: usize,
    state: [ChannelState; 2],
}

/// 整帧解码器：按 `raw_data_block` 推进，输出交错 f32 PCM。
///
/// 声道布局取"帧内第一个音频元素"：`SCE`/`LFE` 为单声道、`CPE` 为立体声。
/// 同一帧内多个音频元素需要混音，本层返回 `Unsupported`（不假装解出来了）。
pub struct FrameDecoder {
    sampling_index: u8,
    elements: Vec<ElementState>,
    /// `raw_data_block` 解析结果缓冲，跨帧复用（热路径零分配）。
    scratch: Vec<ElementHead>,
    pns: PnsState,
    channels: Option<usize>,
    /// SBR 状态（首次检出 `EXT_SBR_DATA` 时分配）。
    sbr: Option<Box<SbrState>>,
    /// 当前每帧每声道输出样点数（1024 或 2048）。
    out_samples: usize,
    /// PS 模式（单声道核心 + SBR = HE-AACv2）：由 `open` 首帧预扫确认后置位。
    ps_mode: bool,
}

impl FrameDecoder {
    /// 按采样率索引建解码器。
    pub fn new(sampling_index: u8) -> Self {
        Self {
            sampling_index,
            // 同理预留元素实例槽：常见码流 1–2 个（CPE + 填充），预留 8 个覆盖
            // 多实例复用；超出的罕见码流退化为一两次分配，不改变正确性。
            elements: Vec::with_capacity(8),
            // open() 期一次性预留：单帧元素数受 id_syn_ele 3 位限制，最多 8 个，
            // 之后热路径不再扩容（03 第三编 3.1）。
            scratch: Vec::with_capacity(8),
            pns: PnsState::new(),
            channels: None,
            sbr: None,
            out_samples: FRAME_SAMPLES,
            ps_mode: false,
        }
    }

    /// 已知的声道数（首帧之后确定）。
    pub fn channels(&self) -> Option<usize> {
        self.channels
    }

    /// 当前每帧每声道输出样点数（SBR 激活后为 2048）。
    pub fn output_samples(&self) -> usize {
        self.out_samples
    }

    /// `open` 期预扫已确认首帧为单声道核心 + SBR（隐含 PS，输出 2 声道）。
    pub fn set_ps_mode(&mut self) {
        self.ps_mode = true;
    }

    /// 解一个 `raw_data_block`，把 PCM 写进 `out`（交错）。
    ///
    /// `out` 至少要能放 `channels * 1024` 个采样。
    pub fn decode_block(
        &mut self,
        payload: &[u8],
        out: &mut [f32],
    ) -> Result<FrameInfo, DecodeError> {
        // 缓冲借出去解块，解完归还：容量跨帧保留，出错也不丢。
        let mut scratch = core::mem::take(&mut self.scratch);
        let parsed = ics::parse_block_into(payload, self.sampling_index, &mut scratch);
        let result = parsed.and_then(|()| self.decode_parsed(payload, &scratch, out));
        self.scratch = scratch;
        result
    }

    /// 解已解析好的元素序列，输出交错 PCM。
    fn decode_parsed(
        &mut self,
        payload: &[u8],
        elements: &[ElementHead],
        out: &mut [f32],
    ) -> Result<FrameInfo, DecodeError> {
        let Some(head) = audio_element(elements)? else {
            let core = self.channels.unwrap_or(0);
            return Ok(FrameInfo {
                channels: if self.ps_mode && core == 1 { 2 } else { core },
                samples: 0,
            });
        };
        // 元素类型必须穷尽（09 C-34）：CCE（声道耦合）未实现，显式拒绝而非按单声道硬解。
        let count = match head.id {
            ElementId::Cpe => 2,
            ElementId::Sce | ElementId::Lfe => 1,
            ElementId::Cce => return Err(DecodeError::Unsupported),
            ElementId::Dse | ElementId::Pce | ElementId::Fil | ElementId::End => {
                return Err(DecodeError::InvalidData)
            }
        };
        match self.channels {
            Some(c) if c != count => return Err(DecodeError::InvalidData),
            _ => self.channels = Some(count),
        }
        if out.len() < count * FRAME_SAMPLES {
            return Err(DecodeError::InvalidArg);
        }

        // 逐声道反量化后的谱线 + PNS
        let ics0 = head.ics.ok_or(DecodeError::InvalidData)?;
        let sections0 = head.sections.as_ref().ok_or(DecodeError::InvalidData)?;
        let scf0 = head.scf.as_ref().ok_or(DecodeError::InvalidData)?;
        let tns0 = head.tns.as_ref().ok_or(DecodeError::InvalidData)?;
        let mut spec0 = head.spec.ok_or(DecodeError::InvalidData)?;
        super::pns::substitute(
            &mut spec0,
            &ics0,
            sections0,
            scf0,
            self.sampling_index,
            &mut self.pns,
        )?;

        let mut spec1 = [0.0f32; SPECTRUM_LEN];
        let mut ics1 = ics0;
        let mut tns1 = None;
        if count == 2 {
            let second = head.second.as_ref().ok_or(DecodeError::InvalidData)?;
            ics1 = second.ics;
            spec1 = second.spec;
            super::pns::substitute(
                &mut spec1,
                &ics1,
                &second.sections,
                &second.scf,
                self.sampling_index,
                &mut self.pns,
            )?;
            // M/S 必须在两侧 PNS 之后、TNS 之前（05 T84）
            stereo::apply_ms(
                &mut spec0,
                &mut spec1,
                &ics0,
                sections0,
                &second.sections,
                head.ms_mask_present,
                head.ms_used,
                self.sampling_index,
            )?;
            // 强度立体声（码本 14/15）在 M/S 之后、TNS 之前（05 T86）
            stereo::apply_intensity(
                &spec0,
                &mut spec1,
                &ics0,
                &second.sections,
                &second.scf,
                head.ms_mask_present,
                head.ms_used,
                self.sampling_index,
            )?;
            tns1 = Some(second.tns);
        }

        let slot = self.element_slot(head.id, head.instance_tag, count)?;
        let element = self.elements.get_mut(slot).ok_or(DecodeError::Internal)?;
        let mut pcm0 = [0.0f32; FRAME_SAMPLES];
        let mut pcm1 = [0.0f32; FRAME_SAMPLES];
        if let Some(state) = element.state.get_mut(0) {
            state.synthesize(&ics0, tns0, self.sampling_index, &mut spec0, &mut pcm0)?;
        }
        if count == 2 {
            let tns1 = tns1.ok_or(DecodeError::Internal)?;
            if let Some(state) = element.state.get_mut(1) {
                state.synthesize(&ics1, &tns1, self.sampling_index, &mut spec1, &mut pcm1)?;
            }
        }
        let sbr_ext = elements.iter().find_map(|e| e.sbr);
        let id_aac = if count == 2 { ELEM_CPE } else { ELEM_SCE };
        if id_aac == ELEM_SCE && (sbr_ext.is_some() || self.sbr.is_some()) && !self.ps_mode {
            // 晚到 SBR/PS：open 首帧预扫未确认 PS，帧中途改输出格式（1→2 声道）一律拒。
            return Err(DecodeError::HeAacPsUnsupported);
        }
        if let Some(ext) = sbr_ext {
            let rate = SAMPLE_RATES
                .get(usize::from(self.sampling_index))
                .copied()
                .ok_or(DecodeError::Unsupported)?;
            let state = self.sbr.get_or_insert_with(SbrState::new);
            state.decode_extension(payload, ext.bit, ext.bits, ext.crc, id_aac, rate)?;
        }
        if self.sbr.is_some() {
            self.out_samples = SBR_FRAME_SAMPLES;
            let mut o0 = [0.0f32; SBR_FRAME_SAMPLES];
            let mut o1 = [0.0f32; SBR_FRAME_SAMPLES];
            let state = self.sbr.as_mut().ok_or(DecodeError::Internal)?;
            state.apply(id_aac, &pcm0, Some(&pcm1), &mut o0, &mut o1);
            // SBR 输出恒为立体声：CPE 为双声道核心；SCE 为隐含 PS（HE-AACv2）。
            if out.len() < 2 * SBR_FRAME_SAMPLES {
                return Err(DecodeError::InvalidArg);
            }
            for (pair, (&l, &r)) in out
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(o0.iter().zip(o1.iter()))
            {
                *pair = [l, r];
            }
            return Ok(FrameInfo {
                channels: 2,
                samples: SBR_FRAME_SAMPLES,
            });
        }
        // 注意：pcm0/pcm1 已在上面写完，按其声道数输出
        if count == 2 {
            for (pair, (&l, &r)) in out
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(pcm0.iter().zip(pcm1.iter()))
            {
                *pair = [l, r];
            }
        } else {
            out.get_mut(..FRAME_SAMPLES)
                .ok_or(DecodeError::InvalidArg)?
                .copy_from_slice(&pcm0);
        }
        Ok(FrameInfo {
            channels: count,
            samples: FRAME_SAMPLES,
        })
    }

    /// 取（必要时新建）元素实例状态槽。
    fn element_slot(
        &mut self,
        id: ElementId,
        tag: u8,
        channels: usize,
    ) -> Result<usize, DecodeError> {
        let code = id_code(id);
        if let Some(pos) = self
            .elements
            .iter()
            .position(|e| e.id == code && e.tag == tag && e.channels == channels)
        {
            return Ok(pos);
        }
        self.elements.push(ElementState {
            id: code,
            tag,
            channels,
            state: [ChannelState::new(), ChannelState::new()],
        });
        Ok(self.elements.len() - 1)
    }
}

impl ChannelState {
    /// TNS → IMDCT → 加窗 → 重叠相加。
    fn synthesize(
        &mut self,
        ics: &IcsInfo,
        tns: &tns::TnsInfo,
        sampling_index: u8,
        spec: &mut [f32; SPECTRUM_LEN],
        pcm: &mut [f32],
    ) -> Result<(), DecodeError> {
        tns::apply(tns, ics, sampling_index, spec)?;
        let cur = if ics.window_shape {
            Shape::Kbd
        } else {
            Shape::Sine
        };
        let mut buf = [0.0f32; 2 * window::LONG_HALF];
        if ics.is_short() {
            // PCM 归一化 = 2/M（定义式→合成式）× 1/32768（f32 以 ±1 为满量程），
            // 等价于参考实现的 1/(M·32768)（05 T85）
            let scale = pcm_scale(SHORT_SPEC);
            let mut blocks = [0.0f32; 2 * window::LONG_HALF];
            for k in 0..8 {
                let from = k * SHORT_SPEC;
                let mut band = [0.0f32; SHORT_SPEC];
                let src = spec.get(from..).ok_or(DecodeError::Internal)?;
                for (dst, v) in band.iter_mut().zip(src.iter()) {
                    *dst = *v * scale;
                }
                let to = k * 2 * SHORT_SPEC;
                let out = blocks
                    .get_mut(to..to + 2 * SHORT_SPEC)
                    .ok_or(DecodeError::Internal)?;
                imdct(&band, out)?;
            }
            window::apply_short(self.prev_shape, cur, &blocks, &mut buf)?;
        } else {
            let scale = pcm_scale(SPECTRUM_LEN);
            let mut scaled = [0.0f32; SPECTRUM_LEN];
            for (dst, src) in scaled.iter_mut().zip(spec.iter()) {
                *dst = *src * scale;
            }
            imdct(&scaled, &mut buf)?;
            window::apply_long(ics.window_sequence, self.prev_shape, cur, &mut buf)?;
        }
        self.overlap.push_long(&buf, pcm)?;
        self.prev_shape = cur;
        Ok(())
    }
}

/// 合成阶段的 PCM 归一化因子：`2/M` 与 `1/32768` 合并成一次乘法。
fn pcm_scale(m: usize) -> f32 {
    1.0 / (m as f32 * 32768.0)
}

/// 元素类型编码（用于状态查表，避免给公共枚举加 `as` 语义）。
const fn id_code(id: ElementId) -> u8 {
    match id {
        ElementId::Sce => 0,
        ElementId::Cpe => 1,
        ElementId::Cce => 2,
        ElementId::Lfe => 3,
        ElementId::Dse => 4,
        ElementId::Pce => 5,
        ElementId::Fil => 6,
        ElementId::End => 7,
    }
}

/// 在元素列表里找本帧唯一的音频元素；多个音频元素需要混音，本层不支持。
fn audio_element(elements: &[ElementHead]) -> Result<Option<&ElementHead>, DecodeError> {
    let mut found: Option<&ElementHead> = None;
    for element in elements {
        match element.id {
            ElementId::Sce | ElementId::Cpe | ElementId::Lfe => {
                if found.is_some() {
                    return Err(DecodeError::Unsupported);
                }
                found = Some(element);
            }
            ElementId::Fil | ElementId::Dse | ElementId::End => {}
            ElementId::Cce | ElementId::Pce => return Err(DecodeError::Unsupported),
        }
    }
    Ok(found)
}
