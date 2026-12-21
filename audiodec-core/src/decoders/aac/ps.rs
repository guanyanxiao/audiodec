//! PS（Parametric Stereo，HE-AACv2）解码：位流解析 + 混合 QMF / 去相关 / 立体声混合。
//!
//! 口径（1.4.0，09 C-51 之后的新裁定）：单声道核心 + SBR 扩展下的
//! `bs_extension_id == 2` 为 PS 扩展，解析进 [`PsState`] 并在 SBR 合成前按参考实现
//! 对 QMF 频谱做立体声处理（输出 2 声道、2× 采样率）。解析失败按参考实现把
//! `start` 置 0（本帧退化为左右复制单声道），不让整帧失败。
//!
//! 算法与数值表按 ISO/IEC 14496-3 8.6 与 FFmpeg n7.1 `aacps.c` / `aacps_common.c`
//! / `aacps_tablegen.h` 同口径移植；`no_std`，表全部在 `super::pstab` 编译期落地。

#![allow(
    clippy::needless_range_loop,
    clippy::excessive_precision,
    clippy::indexing_slicing,
    clippy::too_many_arguments,
    clippy::assign_op_pattern
)]

use alloc::boxed::Box;

use super::bits::BitReader;
use super::pstab::{
    F20_0_8, F34_0_12, F34_1_8, F34_2_4, G1_Q2, HA, HB, K_TO_I_20, K_TO_I_34, PD_IM_SMOOTH,
    PD_RE_SMOOTH, PHI_FRACT, PS_HUFF, Q_FRACT_ALLPASS,
};
use crate::error::DecodeError;

const PS_MAX_NUM_ENV: usize = 5;
const PS_MAX_NR_IIDICC: usize = 34;
const PS_MAX_NR_IPDOPD: usize = 17;
const PS_MAX_SSB: usize = 91;
const PS_MAX_AP_BANDS: usize = 50;
const PS_QMF_TIME_SLOTS: usize = 32;
const PS_MAX_DELAY: usize = 14;
const PS_AP_LINKS: usize = 3;
const PS_MAX_AP_DELAY: usize = 5;

const NR_PAR_BANDS: [usize; 2] = [20, 34];
const NR_IPDOPD_BANDS: [usize; 2] = [11, 17];
const NR_BANDS: [usize; 2] = [71, 91];
const DECAY_CUTOFF: [i32; 2] = [10, 32];
const NR_ALLPASS_BANDS: [usize; 2] = [30, 50];
const SHORT_DELAY_BAND: [usize; 2] = [42, 62];

const NUM_ENV_TAB: [[usize; 4]; 2] = [[0, 1, 2, 4], [1, 2, 3, 4]];
const NR_IIDICC_PAR_TAB: [i32; 6] = [10, 20, 34, 10, 20, 34];
const NR_IIDOPD_PAR_TAB: [i32; 6] = [5, 11, 17, 5, 11, 17];

const HUFF_IID_DF1: usize = 0;
const HUFF_IID_DT1: usize = 1;
const HUFF_IID_DF0: usize = 2;
const HUFF_IID_DT0: usize = 3;
const HUFF_ICC_DF: usize = 4;
const HUFF_ICC_DT: usize = 5;
const HUFF_IPD_DF: usize = 6;
const HUFF_IPD_DT: usize = 7;
const HUFF_OPD_DF: usize = 8;
const HUFF_OPD_DT: usize = 9;

/// PS 公共位流状态（FFmpeg `PSCommonContext`）。
pub struct PsCommon {
    pub start: bool,
    enable_iid: bool,
    iid_quant: i32,
    nr_iid_par: i32,
    nr_ipdopd_par: i32,
    enable_icc: bool,
    icc_mode: i32,
    nr_icc_par: i32,
    enable_ext: bool,
    frame_class: i32,
    num_env_old: usize,
    num_env: usize,
    enable_ipdopd: bool,
    border_position: [i32; PS_MAX_NUM_ENV + 1],
    iid_par: [[i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
    icc_par: [[i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
    ipd_par: [[i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
    opd_par: [[i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
    is34bands: i32,
    is34bands_old: i32,
}

impl PsCommon {
    const fn new() -> Self {
        Self {
            start: false,
            enable_iid: false,
            iid_quant: 0,
            nr_iid_par: 0,
            nr_ipdopd_par: 0,
            enable_icc: false,
            icc_mode: 0,
            nr_icc_par: 0,
            enable_ext: false,
            frame_class: 0,
            num_env_old: 0,
            num_env: 0,
            enable_ipdopd: false,
            border_position: [0; PS_MAX_NUM_ENV + 1],
            iid_par: [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
            icc_par: [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
            ipd_par: [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
            opd_par: [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
            is34bands: 0,
            is34bands_old: 0,
        }
    }
}

/// PS 解码器状态（位流公共状态 + 跨帧滤波器/延迟线）。
pub struct PsState {
    common: PsCommon,
    in_buf: [[[f32; 2]; 44]; 5],
    delay: [[[f32; 2]; PS_QMF_TIME_SLOTS + PS_MAX_DELAY]; PS_MAX_SSB],
    ap_delay: [[[[f32; 2]; PS_QMF_TIME_SLOTS + PS_MAX_AP_DELAY]; PS_AP_LINKS]; PS_MAX_AP_BANDS],
    peak_decay_nrg: [f32; 34],
    power_smooth: [f32; 34],
    peak_decay_diff_smooth: [f32; 34],
    h11: [[[f32; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
    h12: [[[f32; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
    h21: [[[f32; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
    h22: [[[f32; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
    lbuf: [[[f32; 2]; PS_QMF_TIME_SLOTS]; PS_MAX_SSB],
    rbuf: [[[f32; 2]; PS_QMF_TIME_SLOTS]; PS_MAX_SSB],
    opd_hist: [i8; PS_MAX_NR_IIDICC],
    ipd_hist: [i8; PS_MAX_NR_IIDICC],
}

impl PsState {
    pub fn new() -> Box<Self> {
        Box::new(Self {
            common: PsCommon::new(),
            in_buf: [[[0.0; 2]; 44]; 5],
            delay: [[[0.0; 2]; PS_QMF_TIME_SLOTS + PS_MAX_DELAY]; PS_MAX_SSB],
            ap_delay: [[[[0.0; 2]; PS_QMF_TIME_SLOTS + PS_MAX_AP_DELAY]; PS_AP_LINKS];
                PS_MAX_AP_BANDS],
            peak_decay_nrg: [0.0; 34],
            power_smooth: [0.0; 34],
            peak_decay_diff_smooth: [0.0; 34],
            h11: [[[0.0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
            h12: [[[0.0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
            h21: [[[0.0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
            h22: [[[0.0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
            lbuf: [[[0.0; 2]; PS_QMF_TIME_SLOTS]; PS_MAX_SSB],
            rbuf: [[[0.0; 2]; PS_QMF_TIME_SLOTS]; PS_MAX_SSB],
            opd_hist: [0; PS_MAX_NR_IIDICC],
            ipd_hist: [0; PS_MAX_NR_IIDICC],
        })
    }

    /// 最近一帧是否解析到了有效的 PS 头（`ps_common.start`）。
    pub fn active(&self) -> bool {
        self.common.start
    }

    // ---------- 位流解析 ----------

    /// 从 `br` 读一个 PS 扩展负载（最多 `bits_left` 位），返回消耗位数。
    ///
    /// 与参考实现一致：解析失败/超界时 `start = 0`、清空参数、消耗全部 `bits_left`，
    /// 返回 `bits_left`（本帧退化为左右复制，不向上抛错）。
    pub fn read_data(&mut self, br: &mut BitReader<'_>, bits_left: usize) -> usize {
        let mut gb = br.clone();
        match self.parse_inner(&mut gb, bits_left) {
            Ok(consumed) => {
                let _ = br.skip(consumed);
                consumed
            }
            Err(_) => {
                self.common.start = false;
                self.common.iid_par = [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
                self.common.icc_par = [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
                self.common.ipd_par = [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
                self.common.opd_par = [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
                let _ = br.skip(bits_left);
                bits_left
            }
        }
    }

    fn parse_inner(
        &mut self,
        gb: &mut BitReader<'_>,
        bits_left: usize,
    ) -> Result<usize, DecodeError> {
        let bit_count_start = gb.bits_read();
        let ps = &mut self.common;
        let header = gb.read(1)? != 0;
        if header {
            ps.enable_iid = gb.read(1)? != 0;
            if ps.enable_iid {
                let iid_mode = gb.read(3)? as usize;
                if iid_mode > 5 {
                    return Err(DecodeError::InvalidData);
                }
                ps.nr_iid_par = NR_IIDICC_PAR_TAB[iid_mode];
                ps.iid_quant = i32::from(iid_mode > 2);
                ps.nr_ipdopd_par = NR_IIDOPD_PAR_TAB[iid_mode];
            }
            ps.enable_icc = gb.read(1)? != 0;
            if ps.enable_icc {
                let icc_mode = gb.read(3)? as usize;
                if icc_mode > 5 {
                    return Err(DecodeError::InvalidData);
                }
                ps.icc_mode = icc_mode as i32;
                ps.nr_icc_par = NR_IIDICC_PAR_TAB[icc_mode];
            }
            ps.enable_ext = gb.read(1)? != 0;
        }

        ps.frame_class = gb.read(1)? as i32;
        ps.num_env_old = ps.num_env;
        ps.num_env = NUM_ENV_TAB[ps.frame_class as usize][gb.read(2)? as usize];

        ps.border_position[0] = -1;
        if ps.frame_class != 0 {
            for e in 1..=ps.num_env {
                ps.border_position[e] = gb.read(5)? as i32;
                if ps.border_position[e] < ps.border_position[e - 1] {
                    return Err(DecodeError::InvalidData);
                }
            }
        } else {
            let log2 = match ps.num_env {
                1 => 0,
                2 => 1,
                3 => 1,
                4 => 2,
                _ => 0,
            };
            for e in 1..=ps.num_env {
                ps.border_position[e] = ((e as i32 * PS_QMF_TIME_SLOTS as i32) >> log2) - 1;
            }
        }

        if ps.enable_iid {
            for e in 0..ps.num_env {
                let dt = gb.read(1)? != 0;
                let table = match (dt, ps.iid_quant != 0) {
                    (false, false) => HUFF_IID_DF0,
                    (false, true) => HUFF_IID_DF1,
                    (true, false) => HUFF_IID_DT0,
                    (true, true) => HUFF_IID_DT1,
                };
                read_iid_data(ps, gb, e, table, dt)?;
            }
        } else {
            ps.iid_par = [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
        }

        if ps.enable_icc {
            for e in 0..ps.num_env {
                let dt = gb.read(1)? != 0;
                read_icc_data(ps, gb, e, if dt { HUFF_ICC_DT } else { HUFF_ICC_DF }, dt)?;
            }
        } else {
            ps.icc_par = [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
        }

        if ps.enable_ext {
            let mut cnt = gb.read(4)? as i32;
            if cnt == 15 {
                cnt += gb.read(8)? as i32;
            }
            cnt *= 8;
            while cnt > 7 {
                let ps_extension_id = gb.read(2)?;
                cnt -= 2;
                let used = read_extension_data(ps, gb, ps_extension_id)?;
                cnt -= used as i32;
            }
            if cnt < 0 {
                return Err(DecodeError::InvalidData);
            }
            if cnt > 0 {
                gb.skip(cnt as usize)?;
            }
        }

        // Fix up envelopes：未覆盖到 31 槽时补一个假包络。
        if ps.num_env == 0 || ps.border_position[ps.num_env] < PS_QMF_TIME_SLOTS as i32 - 1 {
            let source: i32 = if ps.num_env != 0 {
                ps.num_env as i32 - 1
            } else {
                ps.num_env_old as i32 - 1
            };
            if source >= 0 && source as usize != ps.num_env {
                let s = source as usize;
                if ps.enable_iid {
                    ps.iid_par[ps.num_env] = ps.iid_par[s];
                }
                if ps.enable_icc {
                    ps.icc_par[ps.num_env] = ps.icc_par[s];
                }
                if ps.enable_ipdopd {
                    ps.ipd_par[ps.num_env] = ps.ipd_par[s];
                    ps.opd_par[ps.num_env] = ps.opd_par[s];
                }
            }
            if ps.enable_iid {
                for b in 0..ps.nr_iid_par as usize {
                    if i32::from(ps.iid_par[ps.num_env][b]).abs() > 7 + 8 * ps.iid_quant {
                        return Err(DecodeError::InvalidData);
                    }
                }
            }
            if ps.enable_icc {
                for b in 0..ps.nr_iid_par as usize {
                    let v = i32::from(ps.icc_par[ps.num_env][b]);
                    if !(0..=7).contains(&v) {
                        return Err(DecodeError::InvalidData);
                    }
                }
            }
            ps.num_env += 1;
            ps.border_position[ps.num_env] = PS_QMF_TIME_SLOTS as i32 - 1;
        }

        ps.is34bands_old = ps.is34bands;
        if ps.enable_iid || ps.enable_icc {
            ps.is34bands = i32::from(
                (ps.enable_iid && ps.nr_iid_par == 34) || (ps.enable_icc && ps.nr_icc_par == 34),
            );
        }

        if !ps.enable_ipdopd {
            ps.ipd_par = [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
            ps.opd_par = [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
        }

        if header {
            ps.start = true;
        }
        let bits_consumed = gb.bits_read() - bit_count_start;
        if bits_consumed <= bits_left {
            Ok(bits_consumed)
        } else {
            Err(DecodeError::InvalidData)
        }
    }

    // ---------- PS DSP ----------

    /// 对一帧 SBR 合成前的 QMF 频谱做 PS 处理：`l` 输入单声道频谱，输出左声道；
    /// `r` 输出右声道。`top` 为 `kx[1] + m[1]`。
    pub fn apply(&mut self, l: &mut [[[f32; 64]; 38]; 2], r: &mut [[[f32; 64]; 38]; 2], top: i32) {
        let is34 = self.common.is34bands != 0;
        let idx = usize::from(is34);
        let top = top + (NR_BANDS[idx] as i32 - 64);
        let top = top.clamp(0, NR_BANDS[idx] as i32) as usize;
        for k in top..NR_BANDS[idx] {
            self.delay[k] = [[0.0; 2]; PS_QMF_TIME_SLOTS + PS_MAX_DELAY];
        }
        if top < NR_ALLPASS_BANDS[idx] {
            for k in top..NR_ALLPASS_BANDS[idx] {
                self.ap_delay[k] = [[[0.0; 2]; PS_QMF_TIME_SLOTS + PS_MAX_AP_DELAY]; PS_AP_LINKS];
            }
        }

        hybrid_analysis(&mut self.in_buf, &mut self.lbuf, l, is34, PS_QMF_TIME_SLOTS);
        decorrelation(
            is34,
            self.common.is34bands_old,
            &mut self.rbuf,
            &self.lbuf,
            &mut self.peak_decay_nrg,
            &mut self.power_smooth,
            &mut self.peak_decay_diff_smooth,
            &mut self.delay,
            &mut self.ap_delay,
        );
        stereo_processing(
            &self.common,
            &mut self.h11,
            &mut self.h12,
            &mut self.h21,
            &mut self.h22,
            &mut self.opd_hist,
            &mut self.ipd_hist,
            &mut self.lbuf,
            &mut self.rbuf,
            is34,
        );
        hybrid_synthesis(l, &self.lbuf, is34, PS_QMF_TIME_SLOTS);
        hybrid_synthesis(r, &self.rbuf, is34, PS_QMF_TIME_SLOTS);
    }
}

/// 解一个 PS Huffman 符号（含表偏移）。
fn ps_huff_decode(gb: &mut BitReader<'_>, idx: usize) -> Result<i32, DecodeError> {
    let tab = &PS_HUFF[idx];
    let mut code = 0u32;
    for len in 1..=tab.max_len {
        code = (code << 1) | gb.read(1)?;
        for entry in tab.entries {
            if entry.len > len {
                break;
            }
            if entry.len == len && entry.code == code {
                return Ok(i32::from(entry.sym) + tab.offset);
            }
        }
    }
    Err(DecodeError::InvalidData)
}

fn read_iid_data(
    ps: &mut PsCommon,
    gb: &mut BitReader<'_>,
    e: usize,
    table: usize,
    dt: bool,
) -> Result<(), DecodeError> {
    let num = ps.nr_iid_par as usize;
    let limit = 7 + 8 * ps.iid_quant;
    if dt {
        let e_prev = if e != 0 {
            e - 1
        } else {
            ps.num_env_old.saturating_sub(1)
        };
        for b in 0..num {
            let base = i32::from(ps.iid_par[e_prev][b]);
            let val = base + ps_huff_decode(gb, table)?;
            if val.abs() > limit {
                return Err(DecodeError::InvalidData);
            }
            ps.iid_par[e][b] = val as i8;
        }
    } else {
        let mut val = 0i32;
        for b in 0..num {
            val += ps_huff_decode(gb, table)?;
            if val.abs() > limit {
                return Err(DecodeError::InvalidData);
            }
            ps.iid_par[e][b] = val as i8;
        }
    }
    Ok(())
}

fn read_icc_data(
    ps: &mut PsCommon,
    gb: &mut BitReader<'_>,
    e: usize,
    table: usize,
    dt: bool,
) -> Result<(), DecodeError> {
    let num = ps.nr_icc_par as usize;
    if dt {
        let e_prev = if e != 0 {
            e - 1
        } else {
            ps.num_env_old.saturating_sub(1)
        };
        for b in 0..num {
            let base = i32::from(ps.icc_par[e_prev][b]);
            let val = base + ps_huff_decode(gb, table)?;
            if !(0..=7).contains(&val) {
                return Err(DecodeError::InvalidData);
            }
            ps.icc_par[e][b] = val as i8;
        }
    } else {
        let mut val = 0i32;
        for b in 0..num {
            val += ps_huff_decode(gb, table)?;
            if !(0..=7).contains(&val) {
                return Err(DecodeError::InvalidData);
            }
            ps.icc_par[e][b] = val as i8;
        }
    }
    Ok(())
}

fn read_ipdopd_data(
    ps: &mut PsCommon,
    gb: &mut BitReader<'_>,
    e: usize,
    which_ipd: bool,
    table: usize,
    dt: bool,
) -> Result<(), DecodeError> {
    let num = ps.nr_ipdopd_par as usize;
    let par = if which_ipd {
        &mut ps.ipd_par
    } else {
        &mut ps.opd_par
    };
    if dt {
        let e_prev = if e != 0 {
            e - 1
        } else {
            ps.num_env_old.saturating_sub(1)
        };
        for b in 0..num {
            let base = i32::from(par[e_prev][b]);
            let val = (base + ps_huff_decode(gb, table)?) & 0x07;
            par[e][b] = val as i8;
        }
    } else {
        let mut val = 0i32;
        for b in 0..num {
            val = (val + ps_huff_decode(gb, table)?) & 0x07;
            par[e][b] = val as i8;
        }
    }
    Ok(())
}

fn read_extension_data(
    ps: &mut PsCommon,
    gb: &mut BitReader<'_>,
    ps_extension_id: u32,
) -> Result<usize, DecodeError> {
    let count = gb.bits_read();
    if ps_extension_id != 0 {
        return Ok(0);
    }
    ps.enable_ipdopd = gb.read(1)? != 0;
    if ps.enable_ipdopd {
        for e in 0..ps.num_env {
            let dt = gb.read(1)? != 0;
            let table = if dt { HUFF_IPD_DT } else { HUFF_IPD_DF };
            let _ = read_ipdopd_data(ps, gb, e, true, table, dt);
            let dt = gb.read(1)? != 0;
            let table = if dt { HUFF_OPD_DT } else { HUFF_OPD_DF };
            let _ = read_ipdopd_data(ps, gb, e, false, table, dt);
        }
    }
    gb.read(1)?; // reserved_ps
    Ok(gb.bits_read() - count)
}

// ---------- 混合分析 / 合成 ----------

fn hybrid2_re(
    inp: &[[f32; 2]],
    out: &mut [[[f32; 2]; 32]; PS_MAX_SSB],
    base: usize,
    filter: &[f32; 7],
    len: usize,
    reverse: bool,
) {
    for i in 0..len {
        let w = &inp[i..i + 13];
        let mut re_op = 0.0f32;
        let mut im_op = 0.0f32;
        for j in (0..6).step_by(2) {
            re_op += filter[j + 1] * (w[j + 1][0] + w[12 - j - 1][0]);
            im_op += filter[j + 1] * (w[j + 1][1] + w[12 - j - 1][1]);
        }
        let re_in = filter[6] * w[6][0];
        let im_in = filter[6] * w[6][1];
        let first = if reverse { 1 } else { 0 };
        out[base + first][i] = [re_in + re_op, im_in + im_op];
        out[base + (first ^ 1)][i] = [re_in - re_op, im_in - im_op];
    }
}

fn ps_hybrid_analysis(out: &mut [[f32; 2]], inp: &[[f32; 2]], filter: &[[[f32; 2]; 8]], n: usize) {
    let mut inre0 = [0.0f32; 6];
    let mut inre1 = [0.0f32; 6];
    let mut inim0 = [0.0f32; 6];
    let mut inim1 = [0.0f32; 6];
    for j in 0..6 {
        inre0[j] = inp[j][0] + inp[12 - j][0];
        inre1[j] = inp[j][1] - inp[12 - j][1];
        inim0[j] = inp[j][1] + inp[12 - j][1];
        inim1[j] = inp[j][0] - inp[12 - j][0];
    }
    for i in 0..n {
        let mut sum_re = filter[i][6][0] * inp[6][0];
        let mut sum_im = filter[i][6][0] * inp[6][1];
        for j in 0..6 {
            sum_re += filter[i][j][0] * inre0[j] - filter[i][j][1] * inre1[j];
            sum_im += filter[i][j][0] * inim0[j] + filter[i][j][1] * inim1[j];
        }
        out[i] = [sum_re, sum_im];
    }
}

fn hybrid6_cx(
    inp: &[[f32; 2]],
    out: &mut [[[f32; 2]; 32]; PS_MAX_SSB],
    filter: &[[[f32; 2]; 8]; 8],
    len: usize,
) {
    let mut temp = [[0.0f32; 2]; 8];
    for i in 0..len {
        ps_hybrid_analysis(&mut temp, &inp[i..], filter, 8);
        out[0][i] = temp[6];
        out[1][i] = temp[7];
        out[2][i] = temp[0];
        out[3][i] = temp[1];
        out[4][i] = [temp[2][0] + temp[5][0], temp[2][1] + temp[5][1]];
        out[5][i] = [temp[3][0] + temp[4][0], temp[3][1] + temp[4][1]];
    }
}

fn hybrid4_8_12_cx(
    inp: &[[f32; 2]],
    out: &mut [[[f32; 2]; 32]; PS_MAX_SSB],
    offset: usize,
    filter: &[[[f32; 2]; 8]],
    n: usize,
    len: usize,
) {
    let mut temp = [[0.0f32; 2]; 12];
    for i in 0..len {
        ps_hybrid_analysis(&mut temp, &inp[i..], filter, n);
        for m in 0..n {
            out[offset + m][i] = temp[m];
        }
    }
}

fn hybrid_analysis_ileave(
    out: &mut [[[f32; 2]; 32]; PS_MAX_SSB],
    l: &[[[f32; 64]; 38]; 2],
    base: usize,
    start: usize,
    len: usize,
) {
    for i in start..64 {
        for j in 0..len {
            out[base + i][j][0] = l[0][j][i];
            out[base + i][j][1] = l[1][j][i];
        }
    }
}

fn hybrid_synthesis_deint(
    out: &mut [[[f32; 64]; 38]; 2],
    inp: &[[[f32; 2]; 32]; PS_MAX_SSB],
    base: usize,
    start: usize,
    len: usize,
) {
    for i in start..64 {
        for n in 0..len {
            out[0][n][i] = inp[base + i][n][0];
            out[1][n][i] = inp[base + i][n][1];
        }
    }
}

fn hybrid_analysis(
    in_buf: &mut [[[f32; 2]; 44]; 5],
    out: &mut [[[f32; 2]; 32]; PS_MAX_SSB],
    l: &[[[f32; 64]; 38]; 2],
    is34: bool,
    len: usize,
) {
    for i in 0..5 {
        for j in 0..38 {
            in_buf[i][j + 6][0] = l[0][j][i];
            in_buf[i][j + 6][1] = l[1][j][i];
        }
    }
    if is34 {
        hybrid4_8_12_cx(&in_buf[0], out, 0, &F34_0_12, 12, len);
        hybrid4_8_12_cx(&in_buf[1], out, 12, &F34_1_8, 8, len);
        hybrid4_8_12_cx(&in_buf[2], out, 20, &F34_2_4, 4, len);
        hybrid4_8_12_cx(&in_buf[3], out, 24, &F34_2_4, 4, len);
        hybrid4_8_12_cx(&in_buf[4], out, 28, &F34_2_4, 4, len);
        hybrid_analysis_ileave(out, l, 27, 5, len);
    } else {
        hybrid6_cx(&in_buf[0], out, &F20_0_8, len);
        hybrid2_re(&in_buf[1], out, 6, &G1_Q2, len, true);
        hybrid2_re(&in_buf[2], out, 8, &G1_Q2, len, false);
        hybrid_analysis_ileave(out, l, 7, 3, len);
    }
    for i in 0..5 {
        for j in 0..6 {
            in_buf[i][j] = in_buf[i][j + 32];
        }
    }
}

fn hybrid_synthesis(
    out: &mut [[[f32; 64]; 38]; 2],
    inp: &[[[f32; 2]; 32]; PS_MAX_SSB],
    is34: bool,
    len: usize,
) {
    if is34 {
        for n in 0..len {
            for b in 0..5 {
                out[0][n][b] = 0.0;
                out[1][n][b] = 0.0;
            }
            let mut s0 = [0.0f32; 5];
            let mut s1 = [0.0f32; 5];
            for i in 0..12 {
                s0[0] += inp[i][n][0];
                s1[0] += inp[i][n][1];
            }
            for i in 0..8 {
                s0[1] += inp[12 + i][n][0];
                s1[1] += inp[12 + i][n][1];
            }
            for i in 0..4 {
                s0[2] += inp[20 + i][n][0];
                s1[2] += inp[20 + i][n][1];
                s0[3] += inp[24 + i][n][0];
                s1[3] += inp[24 + i][n][1];
                s0[4] += inp[28 + i][n][0];
                s1[4] += inp[28 + i][n][1];
            }
            out[0][n][0] += s0[0];
            out[1][n][0] += s1[0];
            out[0][n][1] += s0[1];
            out[1][n][1] += s1[1];
            out[0][n][2] += s0[2];
            out[1][n][2] += s1[2];
            out[0][n][3] += s0[3];
            out[1][n][3] += s1[3];
            out[0][n][4] += s0[4];
            out[1][n][4] += s1[4];
        }
        hybrid_synthesis_deint(out, inp, 27, 5, len);
    } else {
        for n in 0..len {
            out[0][n][0] = inp[0][n][0]
                + inp[1][n][0]
                + inp[2][n][0]
                + inp[3][n][0]
                + inp[4][n][0]
                + inp[5][n][0];
            out[1][n][0] = inp[0][n][1]
                + inp[1][n][1]
                + inp[2][n][1]
                + inp[3][n][1]
                + inp[4][n][1]
                + inp[5][n][1];
            out[0][n][1] = inp[6][n][0] + inp[7][n][0];
            out[1][n][1] = inp[6][n][1] + inp[7][n][1];
            out[0][n][2] = inp[8][n][0] + inp[9][n][0];
            out[1][n][2] = inp[8][n][1] + inp[9][n][1];
        }
        hybrid_synthesis_deint(out, inp, 7, 3, len);
    }
}

// ---------- 去相关 ----------

const AP_A: [f32; PS_AP_LINKS] = [0.65143905753106, 0.56471812200776, 0.48954165955695];

fn decorrelate_one(
    out: &mut [[f32; 2]; PS_QMF_TIME_SLOTS],
    delay: &[[f32; 2]; PS_QMF_TIME_SLOTS + PS_MAX_DELAY],
    delay_start: usize,
    ap_delay: &mut [[[f32; 2]; PS_QMF_TIME_SLOTS + PS_MAX_AP_DELAY]; PS_AP_LINKS],
    phi_fract: &[f32; 2],
    q_fract: &[[f32; 2]; PS_AP_LINKS],
    transient_gain: &[f32; PS_QMF_TIME_SLOTS],
    g_decay_slope: f32,
    len: usize,
) {
    let mut ag = [0.0f32; PS_AP_LINKS];
    for m in 0..PS_AP_LINKS {
        ag[m] = AP_A[m] * g_decay_slope;
    }
    for n in 0..len {
        let d = delay[delay_start + n];
        let mut in_re = d[0] * phi_fract[0] - d[1] * phi_fract[1];
        let mut in_im = d[0] * phi_fract[1] + d[1] * phi_fract[0];
        for m in 0..PS_AP_LINKS {
            let a_re = ag[m] * in_re;
            let a_im = ag[m] * in_im;
            let link = ap_delay[m][n + 2 - m];
            let link_delay_re = link[0];
            let link_delay_im = link[1];
            let frac_re = q_fract[m][0];
            let frac_im = q_fract[m][1];
            let apd_re = in_re;
            let apd_im = in_im;
            in_re = link_delay_re * frac_re - link_delay_im * frac_im - a_re;
            in_im = link_delay_re * frac_im + link_delay_im * frac_re - a_im;
            ap_delay[m][n + 5][0] = apd_re + ag[m] * in_re;
            ap_delay[m][n + 5][1] = apd_im + ag[m] * in_im;
        }
        out[n][0] = transient_gain[n] * in_re;
        out[n][1] = transient_gain[n] * in_im;
    }
}

fn decorrelation(
    is34: bool,
    is34_old: i32,
    out: &mut [[[f32; 2]; PS_QMF_TIME_SLOTS]; PS_MAX_SSB],
    s: &[[[f32; 2]; PS_QMF_TIME_SLOTS]; PS_MAX_SSB],
    peak_decay_nrg: &mut [f32; 34],
    power_smooth: &mut [f32; 34],
    peak_decay_diff_smooth: &mut [f32; 34],
    delay: &mut [[[f32; 2]; PS_QMF_TIME_SLOTS + PS_MAX_DELAY]; PS_MAX_SSB],
    ap_delay: &mut [[[[f32; 2]; PS_QMF_TIME_SLOTS + PS_MAX_AP_DELAY]; PS_AP_LINKS];
             PS_MAX_AP_BANDS],
) {
    let idx = usize::from(is34);
    let k_to_i: &[i8] = if is34 { &K_TO_I_34 } else { &K_TO_I_20 };
    let mut power = [[0.0f32; PS_QMF_TIME_SLOTS]; 34];
    let mut transient_gain = [[0.0f32; PS_QMF_TIME_SLOTS]; 34];
    let peak_decay_factor: f32 = 0.76592833836465;
    let transient_impact: f32 = 1.5;
    let a_smooth: f32 = 0.25;

    if is34 != (is34_old != 0) {
        *peak_decay_nrg = [0.0; 34];
        *power_smooth = [0.0; 34];
        *peak_decay_diff_smooth = [0.0; 34];
        for row in delay.iter_mut() {
            *row = [[0.0; 2]; PS_QMF_TIME_SLOTS + PS_MAX_DELAY];
        }
        for band in ap_delay.iter_mut() {
            for link in band.iter_mut() {
                *link = [[0.0; 2]; PS_QMF_TIME_SLOTS + PS_MAX_AP_DELAY];
            }
        }
    }

    for k in 0..NR_BANDS[idx] {
        let i = usize::from(k_to_i[k] as u8);
        for n in 0..PS_QMF_TIME_SLOTS {
            power[i][n] += s[k][n][0] * s[k][n][0] + s[k][n][1] * s[k][n][1];
        }
    }

    for i in 0..NR_PAR_BANDS[idx] {
        for n in 0..PS_QMF_TIME_SLOTS {
            let decayed_peak = peak_decay_factor * peak_decay_nrg[i];
            peak_decay_nrg[i] = if decayed_peak > power[i][n] {
                decayed_peak
            } else {
                power[i][n]
            };
            power_smooth[i] += a_smooth * (power[i][n] - power_smooth[i]);
            peak_decay_diff_smooth[i] +=
                a_smooth * (peak_decay_nrg[i] - power[i][n] - peak_decay_diff_smooth[i]);
            let denom = transient_impact * peak_decay_diff_smooth[i];
            transient_gain[i][n] = if denom > power_smooth[i] {
                power_smooth[i] / denom
            } else {
                1.0
            };
        }
    }

    let ap_bands = NR_ALLPASS_BANDS[idx];
    for k in 0..ap_bands {
        let b = usize::from(k_to_i[k] as u8);
        let d = &mut delay[k];
        for j in 0..PS_MAX_DELAY {
            d[j] = d[j + PS_QMF_TIME_SLOTS];
        }
        d[PS_MAX_DELAY..PS_MAX_DELAY + PS_QMF_TIME_SLOTS]
            .copy_from_slice(&s[k][..PS_QMF_TIME_SLOTS]);
        for m in 0..PS_AP_LINKS {
            let a = &mut ap_delay[k][m];
            for j in 0..PS_MAX_AP_DELAY {
                a[j] = a[j + PS_QMF_TIME_SLOTS];
            }
        }
        let g_decay_slope = 1.0f32 - 0.05f32 * (k as i32 - DECAY_CUTOFF[idx]) as f32;
        let g_decay_slope = g_decay_slope.clamp(0.0, 1.0);
        decorrelate_one(
            &mut out[k],
            d,
            PS_MAX_DELAY - 2,
            &mut ap_delay[k],
            &PHI_FRACT[idx][k],
            &Q_FRACT_ALLPASS[idx][k],
            &transient_gain[b],
            g_decay_slope,
            PS_QMF_TIME_SLOTS,
        );
    }
    let short_delay = SHORT_DELAY_BAND[idx];
    for k in ap_bands..short_delay {
        let i = usize::from(k_to_i[k] as u8);
        let d = &mut delay[k];
        for j in 0..PS_MAX_DELAY {
            d[j] = d[j + PS_QMF_TIME_SLOTS];
        }
        d[PS_MAX_DELAY..PS_MAX_DELAY + PS_QMF_TIME_SLOTS]
            .copy_from_slice(&s[k][..PS_QMF_TIME_SLOTS]);
        for n in 0..PS_QMF_TIME_SLOTS {
            let g = transient_gain[i][n];
            out[k][n] = [g * d[n][0], g * d[n][1]];
        }
    }
    for k in short_delay..NR_BANDS[idx] {
        let i = usize::from(k_to_i[k] as u8);
        let d = &mut delay[k];
        for j in 0..PS_MAX_DELAY {
            d[j] = d[j + PS_QMF_TIME_SLOTS];
        }
        d[PS_MAX_DELAY..PS_MAX_DELAY + PS_QMF_TIME_SLOTS]
            .copy_from_slice(&s[k][..PS_QMF_TIME_SLOTS]);
        for n in 0..PS_QMF_TIME_SLOTS {
            let g = transient_gain[i][n];
            out[k][n] = [
                g * d[PS_MAX_DELAY - 1 + n][0],
                g * d[PS_MAX_DELAY - 1 + n][1],
            ];
        }
    }
}

// ---------- 参数重映射 ----------

fn map_idx_10_to_20(
    par_mapped: &mut [i8; PS_MAX_NR_IIDICC],
    par: &[i8; PS_MAX_NR_IIDICC],
    full: bool,
) {
    let mut b: i32 = if full {
        9
    } else {
        par_mapped[10] = 0;
        4
    };
    while b >= 0 {
        let v = par[b as usize];
        par_mapped[(2 * b + 1) as usize] = v;
        par_mapped[(2 * b) as usize] = v;
        b -= 1;
    }
}

fn map_idx_34_to_20(
    par_mapped: &mut [i8; PS_MAX_NR_IIDICC],
    par: &[i8; PS_MAX_NR_IIDICC],
    full: bool,
) {
    let p = |i: usize| i32::from(par[i]);
    par_mapped[0] = ((2 * p(0) + p(1)) / 3) as i8;
    par_mapped[1] = ((p(1) + 2 * p(2)) / 3) as i8;
    par_mapped[2] = ((2 * p(3) + p(4)) / 3) as i8;
    par_mapped[3] = ((p(4) + 2 * p(5)) / 3) as i8;
    par_mapped[4] = ((p(6) + p(7)) / 2) as i8;
    par_mapped[5] = ((p(8) + p(9)) / 2) as i8;
    par_mapped[6] = par[10];
    par_mapped[7] = par[11];
    par_mapped[8] = ((p(12) + p(13)) / 2) as i8;
    par_mapped[9] = ((p(14) + p(15)) / 2) as i8;
    par_mapped[10] = par[16];
    if full {
        par_mapped[11] = par[17];
        par_mapped[12] = par[18];
        par_mapped[13] = par[19];
        par_mapped[14] = ((p(20) + p(21)) / 2) as i8;
        par_mapped[15] = ((p(22) + p(23)) / 2) as i8;
        par_mapped[16] = ((p(24) + p(25)) / 2) as i8;
        par_mapped[17] = ((p(26) + p(27)) / 2) as i8;
        par_mapped[18] = ((p(28) + p(29) + p(30) + p(31)) / 4) as i8;
        par_mapped[19] = ((p(32) + p(33)) / 2) as i8;
    }
}

fn half_sum_i8(a: i8, b: i8) -> i8 {
    ((i32::from(a) + i32::from(b)) / 2) as i8
}

fn map_idx_10_to_34(
    par_mapped: &mut [i8; PS_MAX_NR_IIDICC],
    par: &[i8; PS_MAX_NR_IIDICC],
    full: bool,
) {
    if full {
        for i in 28..34 {
            par_mapped[i] = par[9];
        }
        for i in 24..28 {
            par_mapped[i] = par[8];
        }
        for i in 20..24 {
            par_mapped[i] = par[7];
        }
        par_mapped[19] = par[6];
        par_mapped[18] = par[6];
        par_mapped[17] = par[5];
        par_mapped[16] = par[5];
    } else {
        par_mapped[16] = 0;
    }
    for i in 12..16 {
        par_mapped[i] = par[4];
    }
    for i in 10..12 {
        par_mapped[i] = par[3];
    }
    for i in 6..10 {
        par_mapped[i] = par[2];
    }
    for i in 3..6 {
        par_mapped[i] = par[1];
    }
    for i in 0..3 {
        par_mapped[i] = par[0];
    }
}

fn map_idx_20_to_34(
    par_mapped: &mut [i8; PS_MAX_NR_IIDICC],
    par: &[i8; PS_MAX_NR_IIDICC],
    full: bool,
) {
    if full {
        par_mapped[33] = par[19];
        par_mapped[32] = par[19];
        par_mapped[31] = par[18];
        par_mapped[30] = par[18];
        par_mapped[29] = par[18];
        par_mapped[28] = par[18];
        par_mapped[27] = par[17];
        par_mapped[26] = par[17];
        par_mapped[25] = par[16];
        par_mapped[24] = par[16];
        par_mapped[23] = par[15];
        par_mapped[22] = par[15];
        par_mapped[21] = par[14];
        par_mapped[20] = par[14];
        par_mapped[19] = par[13];
        par_mapped[18] = par[12];
        par_mapped[17] = par[11];
    }
    par_mapped[16] = par[10];
    par_mapped[15] = par[9];
    par_mapped[14] = par[9];
    par_mapped[13] = par[8];
    par_mapped[12] = par[8];
    par_mapped[11] = par[7];
    par_mapped[10] = par[6];
    par_mapped[9] = par[5];
    par_mapped[8] = par[5];
    par_mapped[7] = par[4];
    par_mapped[6] = par[4];
    par_mapped[5] = par[3];
    par_mapped[4] = half_sum_i8(par[2], par[3]);
    par_mapped[3] = par[2];
    par_mapped[2] = par[1];
    par_mapped[1] = half_sum_i8(par[0], par[1]);
    par_mapped[0] = par[0];
}

fn map_val_34_to_20(par: &mut [f32; PS_MAX_NR_IIDICC]) {
    par[0] = (2.0 * par[0] + par[1]) * 0.33333333f32;
    par[1] = (par[1] + 2.0 * par[2]) * 0.33333333f32;
    par[2] = (2.0 * par[3] + par[4]) * 0.33333333f32;
    par[3] = (par[4] + 2.0 * par[5]) * 0.33333333f32;
    par[4] = (par[6] + par[7]) * 0.5f32;
    par[5] = (par[8] + par[9]) * 0.5f32;
    par[6] = par[10];
    par[7] = par[11];
    par[8] = (par[12] + par[13]) * 0.5f32;
    par[9] = (par[14] + par[15]) * 0.5f32;
    par[10] = par[16];
    par[11] = par[17];
    par[12] = par[18];
    par[13] = par[19];
    par[14] = (par[20] + par[21]) * 0.5f32;
    par[15] = (par[22] + par[23]) * 0.5f32;
    par[16] = (par[24] + par[25]) * 0.5f32;
    par[17] = (par[26] + par[27]) * 0.5f32;
    par[18] = (par[28] + par[29] + par[30] + par[31]) * 0.25f32;
    par[19] = (par[32] + par[33]) * 0.5f32;
}

fn map_val_20_to_34(par: &mut [f32; PS_MAX_NR_IIDICC]) {
    par[33] = par[19];
    par[32] = par[19];
    par[31] = par[18];
    par[30] = par[18];
    par[29] = par[18];
    par[28] = par[18];
    par[27] = par[17];
    par[26] = par[17];
    par[25] = par[16];
    par[24] = par[16];
    par[23] = par[15];
    par[22] = par[15];
    par[21] = par[14];
    par[20] = par[14];
    par[19] = par[13];
    par[18] = par[12];
    par[17] = par[11];
    par[16] = par[10];
    par[15] = par[9];
    par[14] = par[9];
    par[13] = par[8];
    par[12] = par[8];
    par[11] = par[7];
    par[10] = par[6];
    par[9] = par[5];
    par[8] = par[5];
    par[7] = par[4];
    par[6] = par[4];
    par[5] = par[3];
    par[4] = (par[2] + par[3]) * 0.5f32;
    par[3] = par[2];
    par[2] = par[1];
    par[1] = (par[0] + par[1]) * 0.5f32;
}

fn remap34(
    par_mapped: &mut [[i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
    par: &[[i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
    num_par: i32,
    num_env: usize,
    full: bool,
) {
    if num_par == 20 || num_par == 11 {
        for e in 0..num_env {
            map_idx_20_to_34(&mut par_mapped[e], &par[e], full);
        }
    } else if num_par == 10 || num_par == 5 {
        for e in 0..num_env {
            map_idx_10_to_34(&mut par_mapped[e], &par[e], full);
        }
    }
}

fn remap20(
    par_mapped: &mut [[i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
    par: &[[i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
    num_par: i32,
    num_env: usize,
    full: bool,
) {
    if num_par == 34 || num_par == 17 {
        for e in 0..num_env {
            map_idx_34_to_20(&mut par_mapped[e], &par[e], full);
        }
    } else if num_par == 10 || num_par == 5 {
        for e in 0..num_env {
            map_idx_10_to_20(&mut par_mapped[e], &par[e], full);
        }
    }
}

fn ipdopd_reset(ipd_hist: &mut [i8; PS_MAX_NR_IIDICC], opd_hist: &mut [i8; PS_MAX_NR_IIDICC]) {
    for i in 0..PS_MAX_NR_IPDOPD {
        opd_hist[i] = 0;
        ipd_hist[i] = 0;
    }
}

// ---------- 立体声混合 ----------

fn stereo_interpolate(
    l: &mut [[f32; 2]],
    r: &mut [[f32; 2]],
    h: &[[f32; 4]; 2],
    h_step: &[[f32; 4]; 2],
    len: usize,
    ipdopd: bool,
) {
    if !ipdopd {
        let mut h0 = h[0][0];
        let mut h1 = h[0][1];
        let mut h2 = h[0][2];
        let mut h3 = h[0][3];
        let hs0 = h_step[0][0];
        let hs1 = h_step[0][1];
        let hs2 = h_step[0][2];
        let hs3 = h_step[0][3];
        for n in 0..len {
            let l_re = l[n][0];
            let l_im = l[n][1];
            let r_re = r[n][0];
            let r_im = r[n][1];
            h0 += hs0;
            h1 += hs1;
            h2 += hs2;
            h3 += hs3;
            l[n][0] = h0 * l_re + h2 * r_re;
            l[n][1] = h0 * l_im + h2 * r_im;
            r[n][0] = h1 * l_re + h3 * r_re;
            r[n][1] = h1 * l_im + h3 * r_im;
        }
    } else {
        let mut h00 = h[0][0];
        let mut h10 = h[1][0];
        let mut h01 = h[0][1];
        let mut h11 = h[1][1];
        let mut h02 = h[0][2];
        let mut h12 = h[1][2];
        let mut h03 = h[0][3];
        let mut h13 = h[1][3];
        let hs00 = h_step[0][0];
        let hs10 = h_step[1][0];
        let hs01 = h_step[0][1];
        let hs11 = h_step[1][1];
        let hs02 = h_step[0][2];
        let hs12 = h_step[1][2];
        let hs03 = h_step[0][3];
        let hs13 = h_step[1][3];
        for n in 0..len {
            let l_re = l[n][0];
            let l_im = l[n][1];
            let r_re = r[n][0];
            let r_im = r[n][1];
            h00 += hs00;
            h01 += hs01;
            h02 += hs02;
            h03 += hs03;
            h10 += hs10;
            h11 += hs11;
            h12 += hs12;
            h13 += hs13;
            l[n][0] = h00 * l_re + h02 * r_re - h10 * l_im - h12 * r_im;
            l[n][1] = h00 * l_im + h02 * r_im + h10 * l_re + h12 * r_re;
            r[n][0] = h01 * l_re + h03 * r_re - h11 * l_im - h13 * r_im;
            r[n][1] = h01 * l_im + h03 * r_im + h11 * l_re + h13 * r_re;
        }
    }
}

fn stereo_processing(
    common: &PsCommon,
    h11: &mut [[[f32; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
    h12: &mut [[[f32; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
    h21: &mut [[[f32; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
    h22: &mut [[[f32; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
    opd_hist: &mut [i8; PS_MAX_NR_IIDICC],
    ipd_hist: &mut [i8; PS_MAX_NR_IIDICC],
    l: &mut [[[f32; 2]; PS_QMF_TIME_SLOTS]; PS_MAX_SSB],
    r: &mut [[[f32; 2]; PS_QMF_TIME_SLOTS]; PS_MAX_SSB],
    is34: bool,
) {
    let idx = usize::from(is34);
    let k_to_i: &[i8] = if is34 { &K_TO_I_34 } else { &K_TO_I_20 };
    let lut = if common.icc_mode < 3 { &HA } else { &HB };

    if common.num_env_old != 0 {
        let o = common.num_env_old.min(PS_MAX_NUM_ENV);
        for b in 0..PS_MAX_NR_IIDICC {
            h11[0][0][b] = h11[0][o][b];
            h11[1][0][b] = h11[1][o][b];
            h12[0][0][b] = h12[0][o][b];
            h12[1][0][b] = h12[1][o][b];
            h21[0][0][b] = h21[0][o][b];
            h21[1][0][b] = h21[1][o][b];
            h22[0][0][b] = h22[0][o][b];
            h22[1][0][b] = h22[1][o][b];
        }
    }

    let orig_iid = common.iid_par;
    let orig_icc = common.icc_par;
    let orig_ipd = common.ipd_par;
    let orig_opd = common.opd_par;
    let mut iid_mapped = orig_iid;
    let mut icc_mapped = orig_icc;
    let mut ipd_mapped = orig_ipd;
    let mut opd_mapped = orig_opd;
    let num_env = common.num_env;
    if is34 {
        remap34(&mut iid_mapped, &orig_iid, common.nr_iid_par, num_env, true);
        remap34(&mut icc_mapped, &orig_icc, common.nr_icc_par, num_env, true);
        if common.enable_ipdopd {
            remap34(
                &mut ipd_mapped,
                &orig_ipd,
                common.nr_ipdopd_par,
                num_env,
                false,
            );
            remap34(
                &mut opd_mapped,
                &orig_opd,
                common.nr_ipdopd_par,
                num_env,
                false,
            );
        }
    } else {
        remap20(&mut iid_mapped, &orig_iid, common.nr_iid_par, num_env, true);
        remap20(&mut icc_mapped, &orig_icc, common.nr_icc_par, num_env, true);
        if common.enable_ipdopd {
            remap20(
                &mut ipd_mapped,
                &orig_ipd,
                common.nr_ipdopd_par,
                num_env,
                false,
            );
            remap20(
                &mut opd_mapped,
                &orig_opd,
                common.nr_ipdopd_par,
                num_env,
                false,
            );
        }
    }
    if is34 && common.is34bands_old == 0 {
        map_val_20_to_34(&mut h11[0][0]);
        map_val_20_to_34(&mut h11[1][0]);
        map_val_20_to_34(&mut h12[0][0]);
        map_val_20_to_34(&mut h12[1][0]);
        map_val_20_to_34(&mut h21[0][0]);
        map_val_20_to_34(&mut h21[1][0]);
        map_val_20_to_34(&mut h22[0][0]);
        map_val_20_to_34(&mut h22[1][0]);
        ipdopd_reset(ipd_hist, opd_hist);
    }
    if !is34 && common.is34bands_old != 0 {
        map_val_34_to_20(&mut h11[0][0]);
        map_val_34_to_20(&mut h11[1][0]);
        map_val_34_to_20(&mut h12[0][0]);
        map_val_34_to_20(&mut h12[1][0]);
        map_val_34_to_20(&mut h21[0][0]);
        map_val_34_to_20(&mut h21[1][0]);
        map_val_34_to_20(&mut h22[0][0]);
        map_val_34_to_20(&mut h22[1][0]);
        ipdopd_reset(ipd_hist, opd_hist);
    }

    for e in 0..num_env {
        for b in 0..NR_PAR_BANDS[idx] {
            let iid_idx = i32::from(iid_mapped[e][b]) + 7 + 23 * common.iid_quant;
            let icc_idx = i32::from(icc_mapped[e][b]);
            let (mut h11v, mut h12v, mut h21v, mut h22v) = if iid_idx >= 0 && icc_idx >= 0 {
                lut.get(iid_idx as usize)
                    .and_then(|row| row.get(icc_idx as usize))
                    .map(|v| (v[0], v[1], v[2], v[3]))
                    .unwrap_or((0.0, 0.0, 0.0, 0.0))
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };
            if common.enable_ipdopd && b < NR_IPDOPD_BANDS[idx] {
                let opd_idx = i32::from(opd_hist[b]) * 8 + i32::from(opd_mapped[e][b]);
                let ipd_idx = i32::from(ipd_hist[b]) * 8 + i32::from(ipd_mapped[e][b]);
                let oi = (opd_idx & 0x1FF) as usize;
                let ii = (ipd_idx & 0x1FF) as usize;
                let opd_re = PD_RE_SMOOTH[oi];
                let opd_im = PD_IM_SMOOTH[oi];
                let ipd_re = PD_RE_SMOOTH[ii];
                let ipd_im = PD_IM_SMOOTH[ii];
                opd_hist[b] = (opd_idx & 0x3F) as i8;
                ipd_hist[b] = (ipd_idx & 0x3F) as i8;
                let ipd_adj_re = opd_re * ipd_re + opd_im * ipd_im;
                let ipd_adj_im = opd_im * ipd_re - opd_re * ipd_im;
                let h11i = h11v * opd_im;
                h11v *= opd_re;
                let h12i = h12v * ipd_adj_im;
                h12v *= ipd_adj_re;
                let h21i = h21v * opd_im;
                h21v *= opd_re;
                let h22i = h22v * ipd_adj_im;
                h22v *= ipd_adj_re;
                h11[1][e + 1][b] = h11i;
                h12[1][e + 1][b] = h12i;
                h21[1][e + 1][b] = h21i;
                h22[1][e + 1][b] = h22i;
            }
            h11[0][e + 1][b] = h11v;
            h12[0][e + 1][b] = h12v;
            h21[0][e + 1][b] = h21v;
            h22[0][e + 1][b] = h22v;
        }
        for k in 0..NR_BANDS[idx] {
            let mut h = [[0.0f32; 4]; 2];
            let mut h_step = [[0.0f32; 4]; 2];
            let start = common.border_position[e];
            let stop = common.border_position[e + 1];
            let width = 1.0f32
                / if stop != start {
                    (stop - start) as f32
                } else {
                    1.0
                };
            let b = usize::from(k_to_i[k] as u8);
            h[0][0] = h11[0][e][b];
            h[0][1] = h12[0][e][b];
            h[0][2] = h21[0][e][b];
            h[0][3] = h22[0][e][b];
            if common.enable_ipdopd {
                let negate = if is34 && (9..=13).contains(&k) || !is34 && k <= 1 {
                    -1.0f32
                } else {
                    1.0f32
                };
                h[1][0] = negate * h11[1][e][b];
                h[1][1] = negate * h12[1][e][b];
                h[1][2] = negate * h21[1][e][b];
                h[1][3] = negate * h22[1][e][b];
            }
            h_step[0][0] = (h11[0][e + 1][b] - h[0][0]) * width;
            h_step[0][1] = (h12[0][e + 1][b] - h[0][1]) * width;
            h_step[0][2] = (h21[0][e + 1][b] - h[0][2]) * width;
            h_step[0][3] = (h22[0][e + 1][b] - h[0][3]) * width;
            if common.enable_ipdopd {
                h_step[1][0] = (h11[1][e + 1][b] - h[1][0]) * width;
                h_step[1][1] = (h12[1][e + 1][b] - h[1][1]) * width;
                h_step[1][2] = (h21[1][e + 1][b] - h[1][2]) * width;
                h_step[1][3] = (h22[1][e + 1][b] - h[1][3]) * width;
            }
            if stop - start != 0 {
                let off = (1 + start) as usize;
                let len = (stop - start) as usize;
                stereo_interpolate(
                    &mut l[k][off..off + len],
                    &mut r[k][off..off + len],
                    &h,
                    &h_step,
                    len,
                    common.enable_ipdopd,
                );
            }
        }
    }
}
