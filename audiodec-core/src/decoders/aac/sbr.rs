//! SBR（频带复制，ISO/IEC 14496-3 4.A）解码：位流解析、QMF 分析/合成、高频生成。
//!
//! 口径（09 C-51 v4 + 复议）：带内 `EXT_SBR_DATA`/`EXT_SBR_DATA_CRC` 是最后防线，
//! 检出即进入 SBR 解码（输出 2× 采样率、2048 样点/帧）；解析出 PS 扩展（`bs_extension_id == 2`）
//! 即返回 [`DecodeError::HeAacPsUnsupported`]（HE-AACv2 拒收保留）。帧内位流解析失败按参考实现
//! 「turnoff」降级为纯上采样（QMF 分析→合成），不让整帧失败。

#![allow(clippy::needless_range_loop, clippy::excessive_precision)]
#![allow(clippy::indexing_slicing)] // 数组边界由 14496-3 表尺寸与解析期校验共同保证

use alloc::boxed::Box;

use super::bits::BitReader;
use super::pns::sqrt_f32;
use super::ps::PsState;
use super::sbrtab::{
    SbrHuff, MDCT64_COS, NOISE_TABLE, QMF_WINDOW_DS, QMF_WINDOW_US, SBR_HUFF, SBR_OFFSET,
};
use crate::error::DecodeError;

/// SBR 输出帧长（样点/声道）。
pub const SBR_FRAME_SAMPLES: usize = 2048;
/// 合成滤波器组环形缓冲长度（`(1280-128)*2`）。
const SBR_SYNTH_BUF: usize = 2304;
/// 高频时间轴相对低频的偏移（14496-3 表 4.A.19）。
const ENV_ADJ: usize = 2;
const NOISE_FLOOR_OFFSET: i32 = 6;
/// 解析期循环上界由 14496-3 语法固定：包络最多 5 个、噪声底最多 2 个。
const MAX_ENV: usize = 5;
const MAX_NOISE: usize = 2;
/// 64 点逆 MDCT 的参考缩放（与基准实现同口径：-2·32768 / 1/(64·32768)）。
const MDCT_ANALYSIS_SCALE: f32 = -2.0 * 32768.0;
const MDCT_SYNTH_SCALE: f32 = 1.0 / (64.0 * 32768.0);

const FLT_MIN: f32 = 1.175_494_4e-38;
const FLT_EPSILON: f32 = 1.192_092_9e-7;

/// 元素类型（14496-3 表 4.4.1）。
pub const ELEM_SCE: u8 = 0;
pub const ELEM_CPE: u8 = 1;
pub const ELEM_CCE: u8 = 2;

/// `bs_frame_class`。
const FIXFIX: u8 = 0;
const FIXVAR: u8 = 1;
const VARFIX: u8 = 2;
const VARVAR: u8 = 3;

const CEIL_LOG2: [u8; 6] = [0, 1, 2, 2, 3, 3];

/// 频谱参数（变化即触发 `sbr_reset`；初值与 turnoff 后为全 0xFF）。
#[derive(Clone, Copy, PartialEq, Eq)]
struct SpectrumParams {
    start_freq: u8,
    stop_freq: u8,
    xover_band: u8,
    freq_scale: u8,
    alter_scale: u8,
    noise_bands: u8,
}

impl SpectrumParams {
    const INVALID: Self = Self {
        start_freq: 0xFF,
        stop_freq: 0xFF,
        xover_band: 0xFF,
        freq_scale: 0xFF,
        alter_scale: 0xFF,
        noise_bands: 0xFF,
    };
}

/// 头级状态与频率表（两个声道共享）。
struct SbrCfg {
    sample_rate: u32,
    start: bool,
    ready_for_dequant: bool,
    id_aac: u8,
    reset: bool,
    spectrum: SpectrumParams,
    bs_amp_res_header: bool,
    bs_limiter_bands: u8,
    bs_limiter_gains: u8,
    bs_interpol_freq: bool,
    bs_smoothing_mode: bool,
    bs_coupling: bool,
    k: [i32; 3],
    kx: [i32; 2],
    m: [i32; 2],
    kx_and_m_pushed: bool,
    n_master: i32,
    n: [i32; 2],
    n_q: i32,
    n_lim: i32,
    f_master: [i32; 49],
    f_tablelow: [i32; 25],
    f_tablehigh: [i32; 49],
    f_tablenoise: [i32; 6],
    f_tablelim: [i32; 30],
    num_patches: i32,
    patch_num_subbands: [i32; 6],
    patch_start_subband: [i32; 6],
}

/// 单声道 SBR 数据（解析结果 + 跨帧状态）。
struct SbrData {
    bs_frame_class: u8,
    bs_add_harmonic_flag: bool,
    bs_num_env: usize,
    bs_freq_res: [u8; MAX_ENV + 4],
    bs_num_noise: usize,
    bs_df_env: [u8; MAX_ENV],
    bs_df_noise: [u8; MAX_NOISE],
    bs_invf_mode: [[u8; 5]; 2],
    bs_add_harmonic: [u8; 48],
    bs_amp_res: bool,
    synth_buf: [f32; SBR_SYNTH_BUF],
    synth_off: i32,
    analysis: [f32; 1312],
    e_a: [i32; 2],
    bw_array: [f32; 5],
    w: [[[[f32; 2]; 32]; 32]; 2],
    ypos: usize,
    y: [[[[f32; 2]; 64]; 38]; 2],
    g_temp: [[f32; 48]; 42],
    q_temp: [[f32; 48]; 42],
    s_indexmapped: [[u8; 48]; 9],
    env_facs_q: [[u8; 48]; 9],
    env_facs: [[f32; 48]; 9],
    noise_facs_q: [[u8; 5]; 3],
    noise_facs: [[f32; 5]; 3],
    t_env: [u8; 9],
    t_env_num_env_old: u8,
    t_q: [u8; 3],
    f_indexnoise: u32,
    f_indexsine: u32,
}

impl SbrData {
    fn new() -> Self {
        Self {
            bs_frame_class: 0,
            bs_add_harmonic_flag: false,
            bs_num_env: 0,
            bs_freq_res: [0; MAX_ENV + 4],
            bs_num_noise: 0,
            bs_df_env: [0; MAX_ENV],
            bs_df_noise: [0; MAX_NOISE],
            bs_invf_mode: [[0; 5]; 2],
            bs_add_harmonic: [0; 48],
            bs_amp_res: false,
            synth_buf: [0.0; SBR_SYNTH_BUF],
            synth_off: SBR_SYNTH_BUF as i32 - (1280 - 128),
            analysis: [0.0; 1312],
            e_a: [0, -1],
            bw_array: [0.0; 5],
            w: [[[[0.0; 2]; 32]; 32]; 2],
            ypos: 0,
            y: [[[[0.0; 2]; 64]; 38]; 2],
            g_temp: [[0.0; 48]; 42],
            q_temp: [[0.0; 48]; 42],
            s_indexmapped: [[0; 48]; 9],
            env_facs_q: [[0; 48]; 9],
            env_facs: [[0.0; 48]; 9],
            noise_facs_q: [[0; 5]; 3],
            noise_facs: [[0.0; 5]; 3],
            t_env: [0; 9],
            t_env_num_env_old: 0,
            t_q: [0; 3],
            f_indexnoise: 0,
            f_indexsine: 0,
        }
    }
}

/// 帧内工作区（跨声道共用；内容每帧重算）。
struct SbrWork {
    x_low: [[[f32; 2]; 40]; 32],
    x_high: [[[f32; 2]; 40]; 64],
    x: [[[[f32; 64]; 38]; 2]; 2],
    alpha0: [[f32; 2]; 64],
    alpha1: [[f32; 2]; 64],
    e_origmapped: [[f32; 48]; 8],
    q_mapped: [[f32; 48]; 8],
    s_mapped: [[u8; 48]; 8],
    e_curr: [[f32; 48]; 8],
    q_m: [[f32; 48]; 8],
    s_m: [[f32; 48]; 8],
    gain: [[f32; 48]; 8],
    z: [f32; 320],
    mdct_buf: [[f32; 64]; 2],
    g_filt: [f32; 48],
    q_filt: [f32; 48],
}

impl SbrWork {
    fn new() -> Self {
        Self {
            x_low: [[[0.0; 2]; 40]; 32],
            x_high: [[[0.0; 2]; 40]; 64],
            x: [[[[0.0; 64]; 38]; 2]; 2],
            alpha0: [[0.0; 2]; 64],
            alpha1: [[0.0; 2]; 64],
            e_origmapped: [[0.0; 48]; 8],
            q_mapped: [[0.0; 48]; 8],
            s_mapped: [[0; 48]; 8],
            e_curr: [[0.0; 48]; 8],
            q_m: [[0.0; 48]; 8],
            s_m: [[0.0; 48]; 8],
            gain: [[0.0; 48]; 8],
            z: [0.0; 320],
            mdct_buf: [[0.0; 64]; 2],
            g_filt: [0.0; 48],
            q_filt: [0.0; 48],
        }
    }
}

/// SBR 解码器状态（单个音频元素，最多 2 声道）。
pub struct SbrState {
    cfg: SbrCfg,
    data: [SbrData; 2],
    work: SbrWork,
    ps: Box<PsState>,
}

impl SbrState {
    pub fn new() -> Box<Self> {
        Box::new(Self {
            cfg: SbrCfg {
                sample_rate: 0,
                start: false,
                ready_for_dequant: false,
                id_aac: 0,
                reset: false,
                spectrum: SpectrumParams::INVALID,
                bs_amp_res_header: false,
                bs_limiter_bands: 0,
                bs_limiter_gains: 0,
                bs_interpol_freq: false,
                bs_smoothing_mode: false,
                bs_coupling: false,
                k: [0; 3],
                kx: [32, 32],
                m: [0; 2],
                kx_and_m_pushed: false,
                n_master: 0,
                n: [0; 2],
                n_q: 0,
                n_lim: 0,
                f_master: [0; 49],
                f_tablelow: [0; 25],
                f_tablehigh: [0; 49],
                f_tablenoise: [0; 6],
                f_tablelim: [0; 30],
                num_patches: 0,
                patch_num_subbands: [0; 6],
                patch_start_subband: [0; 6],
            },
            data: [SbrData::new(), SbrData::new()],
            work: SbrWork::new(),
            ps: PsState::new(),
        })
    }
}

impl Default for SbrState {
    fn default() -> Self {
        *Self::new()
    }
}

/// `exp2fi`：整数 → 2^x 的浮点位构造（14496-3 语义，与参考实现逐位一致）。
fn exp2fi(x: i32) -> f32 {
    if (-126..=128).contains(&x) {
        f32::from_bits(((x + 127) as u32) << 23)
    } else if x > 128 {
        f32::INFINITY
    } else if x > -150 {
        f32::from_bits(1u32 << (x + 149))
    } else {
        0.0
    }
}

/// `no_std` 下的 f64 向下取整。
fn floor_f64(v: f64) -> f64 {
    let t = v as i64 as f64;
    if t > v {
        t - 1.0
    } else {
        t
    }
}

/// `lrintf`（默认舍入：四舍六入五成双）。
fn lrintf(x: f32) -> i32 {
    let v = f64::from(x);
    let fl = floor_f64(v);
    let diff = v - fl;
    let r = if diff > 0.5 {
        fl + 1.0
    } else if diff < 0.5 {
        fl
    } else if (fl as i64) & 1 != 0 {
        fl + 1.0
    } else {
        fl
    };
    r as i32
}

/// `log2` 的 `no_std` 实现：指数拆分 + atanh 级数（f64，误差远小于 f32 ulp）。
fn log2_f64(x: f64) -> f64 {
    let bits = x.to_bits();
    let mut e = ((bits >> 52) & 0x7ff) as i64 - 1023;
    let mut m = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000);
    if m > core::f64::consts::SQRT_2 {
        m *= 0.5;
        e += 1;
    }
    let z = (m - 1.0) / (m + 1.0);
    let z2 = z * z;
    let mut term = z;
    let mut sum = z;
    let mut k = 3u32;
    while k < 41 {
        term *= z2;
        sum += term / f64::from(k);
        k += 2;
    }
    (e as f64) + 2.0 * sum / core::f64::consts::LN_2
}

/// `exp2` 的 `no_std` 实现（f64，指数拆分 + 泰勒级数）。
fn exp2_f64(t: f64) -> f64 {
    let fi = floor_f64(t);
    let i = fi as i64;
    let x = (t - fi) * core::f64::consts::LN_2;
    let mut term = 1.0;
    let mut sum = 1.0;
    for k in 1..40u32 {
        term *= x / f64::from(k);
        sum += term;
    }
    if (-1022..=1023).contains(&i) {
        sum * f64::from_bits(((i + 1023) as u64) << 52)
    } else if i > 1023 {
        f64::INFINITY
    } else {
        0.0
    }
}

fn log2f(x: f32) -> f32 {
    log2_f64(f64::from(x)) as f32
}

fn powf(x: f32, y: f32) -> f32 {
    exp2_f64(f64::from(y) * log2_f64(f64::from(x))) as f32
}

/// `make_bands`：在 `[start, stop)` 上按几何级数切成 `num_bands` 段（14496-3 4.A.5.4）。
fn make_bands(bands: &mut [i32], start: i32, stop: i32, num_bands: i32) -> bool {
    if num_bands <= 0 || (num_bands as usize) > bands.len() {
        return false;
    }
    let n = num_bands as usize;
    let base = powf(stop as f32 / start as f32, 1.0 / num_bands as f32);
    let mut prod = start as f32;
    let mut previous = start;
    for slot in bands.iter_mut().take(n - 1) {
        prod *= base;
        let present = lrintf(prod);
        *slot = present - previous;
        previous = present;
    }
    bands[n - 1] = stop - previous;
    true
}

fn sort_i32(v: &mut [i32]) {
    v.sort_unstable();
}

/// 解一个 SBR 霍夫曼符号（表见 [`super::sbrtab::SBR_HUFF`]）。
fn huff_decode(br: &mut BitReader<'_>, tab: &SbrHuff) -> Result<i32, DecodeError> {
    let n = tab.codes.len();
    let max_len = tab.lens.last().copied().unwrap_or(0);
    let mut code = 0u32;
    let mut start = 0usize;
    for len in 1..=max_len {
        code = (code << 1) | br.read(1)?;
        while start < n && tab.lens[start] < len {
            start += 1;
        }
        let mut end = start;
        while end < n && tab.lens[end] == len {
            end += 1;
        }
        for idx in start..end {
            if tab.codes[idx] == code {
                return Ok(i32::from(
                    *tab.syms.get(idx).ok_or(DecodeError::InvalidData)?,
                ));
            }
        }
    }
    Err(DecodeError::InvalidData)
}

// ---------- 位流解析 ----------

impl SbrState {
    /// 解析一个 `EXT_SBR_DATA` 负载（`bit` 为负载起点位偏移，`bits = cnt*8 - 4`）。
    ///
    /// 单声道核心下的 PS 扩展（`bs_extension_id == 2`）解析进 [`PsState`]；
    /// 解析错误一律按参考实现 turnoff 降级为纯上采样（PS 扩展自身失败只退化为左右复制）。
    pub fn decode_extension(
        &mut self,
        payload: &[u8],
        bit: usize,
        bits: usize,
        crc: bool,
        id_aac: u8,
        core_sample_rate: u32,
    ) -> Result<(), DecodeError> {
        if payload.len() * 8 < bit || bits < 4 {
            self.turnoff();
            return Ok(());
        }
        if self.cfg.sample_rate == 0 {
            self.cfg.sample_rate = core_sample_rate * 2;
            self.cfg.id_aac = id_aac;
        }
        let cnt = (bits + 4) / 8;
        let mut br = BitReader::at(payload, bit);
        match self.decode_extension_inner(&mut br, crc, cnt, id_aac) {
            Err(_) => {
                self.turnoff();
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    fn decode_extension_inner(
        &mut self,
        br: &mut BitReader<'_>,
        crc: bool,
        cnt: usize,
        id_aac: u8,
    ) -> Result<(), DecodeError> {
        let mut num_sbr_bits = 0usize;
        self.cfg.reset = false;
        if crc {
            br.read(10)?;
            num_sbr_bits += 10;
        }
        self.cfg.kx[0] = self.cfg.kx[1];
        self.cfg.m[0] = self.cfg.m[1];
        self.cfg.kx_and_m_pushed = true;
        num_sbr_bits += 1;
        if br.read(1)? == 1 {
            num_sbr_bits += self.read_header(br)?;
        }
        if self.cfg.reset {
            self.reset();
        }
        if self.cfg.start {
            num_sbr_bits += self.read_data(br, id_aac)?;
        }
        let num_align_bits = ((cnt << 3).wrapping_sub(4).wrapping_sub(num_sbr_bits)) & 7;
        let bytes_read = (num_sbr_bits + num_align_bits + 4) >> 3;
        if bytes_read > cnt {
            self.turnoff();
        }
        Ok(())
    }

    /// turnoff：停用高频生成，退回纯上采样（与参考实现同一组默认值）。
    fn turnoff(&mut self) {
        self.cfg.start = false;
        self.cfg.ready_for_dequant = false;
        self.cfg.kx[1] = 32;
        self.cfg.m[1] = 0;
        self.data[0].e_a[1] = -1;
        self.data[1].e_a[1] = -1;
        self.cfg.spectrum = SpectrumParams::INVALID;
    }

    fn read_header(&mut self, br: &mut BitReader<'_>) -> Result<usize, DecodeError> {
        let start_bit = br.bits_read();
        let cfg = &mut self.cfg;
        cfg.start = true;
        cfg.ready_for_dequant = false;
        let old_spectrum = cfg.spectrum;
        let old_limiter_bands = cfg.bs_limiter_bands;
        cfg.bs_amp_res_header = br.read(1)? == 1;
        let mut sp = SpectrumParams {
            start_freq: br.read(4)? as u8,
            stop_freq: br.read(4)? as u8,
            xover_band: br.read(3)? as u8,
            freq_scale: 2,
            alter_scale: 1,
            noise_bands: 2,
        };
        br.read(2)?; // bs_reserved
        let extra1 = br.read(1)?;
        let extra2 = br.read(1)?;
        if extra1 == 1 {
            sp.freq_scale = br.read(2)? as u8;
            sp.alter_scale = br.read(1)? as u8;
            sp.noise_bands = br.read(2)? as u8;
        }
        cfg.spectrum = sp;
        if sp != old_spectrum {
            cfg.reset = true;
        }
        if extra2 == 1 {
            cfg.bs_limiter_bands = br.read(2)? as u8;
            cfg.bs_limiter_gains = br.read(2)? as u8;
            cfg.bs_interpol_freq = br.read(1)? == 1;
            cfg.bs_smoothing_mode = br.read(1)? == 1;
        } else {
            cfg.bs_limiter_bands = 2;
            cfg.bs_limiter_gains = 2;
            cfg.bs_interpol_freq = true;
            cfg.bs_smoothing_mode = true;
        }
        if cfg.bs_limiter_bands != old_limiter_bands && !cfg.reset {
            cfg.make_f_tablelim();
        }
        Ok(br.bits_read() - start_bit)
    }

    fn reset(&mut self) {
        let ok1 = self.cfg.make_f_master();
        if !ok1 {
            self.turnoff();
            return;
        }
        if !self.cfg.make_f_derived() {
            self.turnoff();
        }
    }

    fn read_data(&mut self, br: &mut BitReader<'_>, id_aac: u8) -> Result<usize, DecodeError> {
        let start_bit = br.bits_read();
        self.cfg.id_aac = id_aac;
        self.cfg.ready_for_dequant = true;
        let res = if id_aac == ELEM_SCE || id_aac == ELEM_CCE {
            self.read_sce(br)
        } else if id_aac == ELEM_CPE {
            self.read_cpe(br)
        } else {
            Err(DecodeError::Unsupported)
        };
        res?;
        if br.read(1)? == 1 {
            let mut num_bits_left = br.read(4)? as i32;
            if num_bits_left == 15 {
                num_bits_left += br.read(8)? as i32;
            }
            num_bits_left <<= 3;
            while num_bits_left > 7 {
                num_bits_left -= 2;
                let ext_id = br.read(2)?;
                if ext_id == 2 && id_aac == ELEM_SCE && num_bits_left >= 0 {
                    // EXTENSION_ID_PS：单声道核心 + PS 扩展 = HE-AACv2（1.4.0）。
                    // 解析失败时参考实现消耗剩余位并把 start 清 0（本帧左右复制）。
                    let used = self.ps.read_data(br, num_bits_left as usize);
                    num_bits_left -= used as i32;
                } else {
                    // CPE（立体声核心）里的 id=2 与其余保留扩展：按参考实现跳过剩余位。
                    br.skip(num_bits_left.max(0) as usize)?;
                    num_bits_left = 0;
                }
            }
            if num_bits_left < 0 {
                return Err(DecodeError::InvalidData);
            }
            if num_bits_left > 0 {
                br.skip(num_bits_left as usize)?;
            }
        }
        Ok(br.bits_read() - start_bit)
    }

    fn read_sce(&mut self, br: &mut BitReader<'_>) -> Result<(), DecodeError> {
        if br.read(1)? == 1 {
            br.read(4)?; // bs_reserved
        }
        self.read_grid(0, br)?;
        self.read_dtdf(0, br)?;
        self.read_invf(0, br)?;
        self.read_envelope(0, br)?;
        self.read_noise(0, br)?;
        self.read_harmonic(0, br)?;
        Ok(())
    }

    fn read_harmonic(&mut self, ch: usize, br: &mut BitReader<'_>) -> Result<(), DecodeError> {
        let flag = br.read(1)? == 1;
        self.data[ch].bs_add_harmonic_flag = flag;
        if flag {
            let n1 = self.cfg.n[1] as usize;
            for slot in self.data[ch].bs_add_harmonic.iter_mut().take(n1) {
                *slot = br.read(1)? as u8;
            }
        }
        Ok(())
    }

    fn read_cpe(&mut self, br: &mut BitReader<'_>) -> Result<(), DecodeError> {
        if br.read(1)? == 1 {
            br.read(8)?; // bs_reserved
        }
        let coupling = br.read(1)? == 1;
        self.cfg.bs_coupling = coupling;
        if coupling {
            self.read_grid(0, br)?;
            let (a, b) = self.data.split_at_mut(1);
            copy_sbr_grid(&mut b[0], &a[0]);
            self.read_dtdf(0, br)?;
            self.read_dtdf(1, br)?;
            self.read_invf(0, br)?;
            let mode0 = self.data[0].bs_invf_mode[0];
            self.data[1].bs_invf_mode[1] = self.data[1].bs_invf_mode[0];
            self.data[1].bs_invf_mode[0] = mode0;
            self.read_envelope(0, br)?;
            self.read_noise(0, br)?;
            self.read_envelope(1, br)?;
            self.read_noise(1, br)?;
        } else {
            self.read_grid(0, br)?;
            self.read_grid(1, br)?;
            self.read_dtdf(0, br)?;
            self.read_dtdf(1, br)?;
            self.read_invf(0, br)?;
            self.read_invf(1, br)?;
            self.read_envelope(0, br)?;
            self.read_envelope(1, br)?;
            self.read_noise(0, br)?;
            self.read_noise(1, br)?;
        }
        self.read_harmonic(0, br)?;
        self.read_harmonic(1, br)?;
        Ok(())
    }

    fn read_grid(&mut self, ch: usize, br: &mut BitReader<'_>) -> Result<(), DecodeError> {
        let SbrState { cfg, data, .. } = self;
        let d = &mut data[ch];
        let old_num_env = d.bs_num_env;
        d.bs_freq_res[0] = d.bs_freq_res[d.bs_num_env];
        d.bs_amp_res = cfg.bs_amp_res_header;
        d.t_env_num_env_old = d.t_env[old_num_env];

        let abs_bord_trail_base: i32 = 16;
        let mut abs_bord_trail = abs_bord_trail_base;
        let mut bs_pointer: i32 = 0;
        let bs_frame_class = br.read(2)? as u8;
        #[allow(unused_assignments)]
        let mut num_rel_lead = 0usize;
        match bs_frame_class {
            FIXFIX => {
                let num_env = 1usize << br.read(2)?;
                if num_env > MAX_ENV {
                    return Err(DecodeError::InvalidData);
                }
                d.bs_num_env = num_env;
                num_rel_lead = num_env - 1;
                if num_env == 1 {
                    d.bs_amp_res = false;
                }
                d.t_env[0] = 0;
                d.t_env[num_env] = abs_bord_trail as u8;
                abs_bord_trail = (abs_bord_trail + (num_env as i32 >> 1)) / num_env as i32;
                for i in 0..num_rel_lead {
                    d.t_env[i + 1] = (i32::from(d.t_env[i]) + abs_bord_trail) as u8;
                }
                d.bs_freq_res[1] = br.read(1)? as u8;
                for i in 1..d.bs_num_env {
                    d.bs_freq_res[i + 1] = d.bs_freq_res[1];
                }
            }
            FIXVAR => {
                abs_bord_trail += br.read(2)? as i32;
                let num_rel_trail = br.read(2)? as usize;
                d.bs_num_env = num_rel_trail + 1;
                d.t_env[0] = 0;
                d.t_env[d.bs_num_env] = abs_bord_trail as u8;
                for i in 0..num_rel_trail {
                    let step = 2 * br.read(2)? as i32 + 2;
                    let prev = i32::from(d.t_env[d.bs_num_env - i]);
                    d.t_env[d.bs_num_env - 1 - i] = (prev - step) as u8;
                }
                bs_pointer = br.read(u32::from(CEIL_LOG2[d.bs_num_env]))? as i32;
                for i in 0..d.bs_num_env {
                    d.bs_freq_res[d.bs_num_env - i] = br.read(1)? as u8;
                }
            }
            VARFIX => {
                d.t_env[0] = br.read(2)? as u8;
                num_rel_lead = br.read(2)? as usize;
                d.bs_num_env = num_rel_lead + 1;
                d.t_env[d.bs_num_env] = abs_bord_trail as u8;
                for i in 0..num_rel_lead {
                    let step = 2 * br.read(2)? as i32 + 2;
                    d.t_env[i + 1] = (i32::from(d.t_env[i]) + step) as u8;
                }
                bs_pointer = br.read(u32::from(CEIL_LOG2[d.bs_num_env]))? as i32;
                for i in 0..d.bs_num_env {
                    d.bs_freq_res[i + 1] = br.read(1)? as u8;
                }
            }
            VARVAR => {
                d.t_env[0] = br.read(2)? as u8;
                abs_bord_trail += br.read(2)? as i32;
                num_rel_lead = br.read(2)? as usize;
                let num_rel_trail = br.read(2)? as usize;
                let num_env = num_rel_lead + num_rel_trail + 1;
                if num_env > MAX_ENV {
                    return Err(DecodeError::InvalidData);
                }
                d.bs_num_env = num_env;
                d.t_env[num_env] = abs_bord_trail as u8;
                for i in 0..num_rel_lead {
                    let step = 2 * br.read(2)? as i32 + 2;
                    d.t_env[i + 1] = (i32::from(d.t_env[i]) + step) as u8;
                }
                for i in 0..num_rel_trail {
                    let step = 2 * br.read(2)? as i32 + 2;
                    let prev = i32::from(d.t_env[d.bs_num_env - i]);
                    d.t_env[d.bs_num_env - 1 - i] = (prev - step) as u8;
                }
                bs_pointer = br.read(u32::from(CEIL_LOG2[d.bs_num_env]))? as i32;
                for i in 0..d.bs_num_env {
                    d.bs_freq_res[i + 1] = br.read(1)? as u8;
                }
            }
            _ => return Err(DecodeError::InvalidData),
        }
        d.bs_frame_class = bs_frame_class;
        if bs_pointer > d.bs_num_env as i32 + 1 {
            return Err(DecodeError::InvalidData);
        }
        for i in 1..=d.bs_num_env {
            if d.t_env[i - 1] >= d.t_env[i] {
                return Err(DecodeError::InvalidData);
            }
        }
        d.bs_num_noise = usize::from(d.bs_num_env > 1) + 1;
        d.t_q[0] = d.t_env[0];
        d.t_q[d.bs_num_noise] = d.t_env[d.bs_num_env];
        if d.bs_num_noise > 1 {
            let idx = if bs_frame_class == FIXFIX {
                d.bs_num_env >> 1
            } else if bs_frame_class & 1 != 0 {
                // FIXVAR / VARVAR
                let p = (bs_pointer - 1).max(1);
                d.bs_num_env - p as usize
            } else if bs_pointer == 0 {
                1
            } else if bs_pointer == 1 {
                d.bs_num_env - 1
            } else {
                (bs_pointer - 1) as usize
            };
            d.t_q[1] = *d.t_env.get(idx).ok_or(DecodeError::InvalidData)?;
        }
        d.e_a[0] = i32::from(d.e_a[1] != old_num_env as i32);
        d.e_a[0] = -d.e_a[0];
        d.e_a[1] = -1;
        if (bs_frame_class & 1) != 0 && bs_pointer != 0 {
            d.e_a[1] = d.bs_num_env as i32 + 1 - bs_pointer;
        } else if bs_frame_class == VARFIX && bs_pointer > 1 {
            d.e_a[1] = bs_pointer - 1;
        }
        Ok(())
    }

    fn read_dtdf(&mut self, ch: usize, br: &mut BitReader<'_>) -> Result<(), DecodeError> {
        let d = &mut self.data[ch];
        for i in 0..d.bs_num_env {
            d.bs_df_env[i] = br.read(1)? as u8;
        }
        for i in 0..d.bs_num_noise {
            d.bs_df_noise[i] = br.read(1)? as u8;
        }
        Ok(())
    }

    fn read_invf(&mut self, ch: usize, br: &mut BitReader<'_>) -> Result<(), DecodeError> {
        let n_q = self.cfg.n_q;
        let d = &mut self.data[ch];
        d.bs_invf_mode[1] = d.bs_invf_mode[0];
        for slot in d.bs_invf_mode[0].iter_mut().take(n_q as usize) {
            *slot = br.read(2)? as u8;
        }
        Ok(())
    }

    fn read_envelope(&mut self, ch: usize, br: &mut BitReader<'_>) -> Result<(), DecodeError> {
        let SbrState { cfg, data, .. } = self;
        let d = &mut data[ch];
        let delta: i32 = i32::from(ch == 1 && cfg.bs_coupling) + 1;
        let odd = cfg.n[1] & 1;
        let (bits, t_huff, f_huff): (u32, usize, usize) = if cfg.bs_coupling && ch == 1 {
            if d.bs_amp_res {
                (5, 6, 7)
            } else {
                (6, 2, 3)
            }
        } else if d.bs_amp_res {
            (6, 4, 5)
        } else {
            (7, 0, 1)
        };
        let mut env_q = d.env_facs_q;
        for i in 0..d.bs_num_env {
            let fr = d.bs_freq_res[i + 1] as usize;
            let n_env = cfg.n[fr] as usize;
            let fr_prev = d.bs_freq_res[i] as usize;
            if d.bs_df_env[i] != 0 {
                if fr_prev == fr {
                    for j in 0..n_env {
                        let sym = huff_decode(br, &SBR_HUFF[t_huff])?;
                        let v = (i32::from(env_q[i][j]) + delta * sym) as u8;
                        if v > 127 {
                            return Err(DecodeError::InvalidData);
                        }
                        env_q[i + 1][j] = v;
                    }
                } else if fr != 0 {
                    for j in 0..n_env {
                        let k = (j + odd as usize) >> 1;
                        let sym = huff_decode(br, &SBR_HUFF[t_huff])?;
                        let v = (i32::from(env_q[i][k]) + delta * sym) as u8;
                        if v > 127 {
                            return Err(DecodeError::InvalidData);
                        }
                        env_q[i + 1][j] = v;
                    }
                } else {
                    for j in 0..n_env {
                        let k = if j != 0 { 2 * j - odd as usize } else { 0 };
                        let sym = huff_decode(br, &SBR_HUFF[t_huff])?;
                        let v = (i32::from(*env_q[i].get(k).ok_or(DecodeError::InvalidData)?)
                            + delta * sym) as u8;
                        if v > 127 {
                            return Err(DecodeError::InvalidData);
                        }
                        env_q[i + 1][j] = v;
                    }
                }
            } else {
                env_q[i + 1][0] = (delta * br.read(bits)? as i32) as u8;
                if env_q[i + 1][0] > 127 {
                    return Err(DecodeError::InvalidData);
                }
                for j in 1..n_env {
                    let sym = huff_decode(br, &SBR_HUFF[f_huff])?;
                    let v = (i32::from(env_q[i + 1][j - 1]) + delta * sym) as u8;
                    if v > 127 {
                        return Err(DecodeError::InvalidData);
                    }
                    env_q[i + 1][j] = v;
                }
            }
        }
        env_q[0] = env_q[d.bs_num_env];
        d.env_facs_q = env_q;
        Ok(())
    }

    fn read_noise(&mut self, ch: usize, br: &mut BitReader<'_>) -> Result<(), DecodeError> {
        let SbrState { cfg, data, .. } = self;
        let d = &mut data[ch];
        let delta: i32 = i32::from(ch == 1 && cfg.bs_coupling) + 1;
        let (t_huff, f_huff): (usize, usize) = if cfg.bs_coupling && ch == 1 {
            (9, 3)
        } else {
            (8, 5)
        };
        let n_q = cfg.n_q as usize;
        let mut nq = d.noise_facs_q;
        for i in 0..d.bs_num_noise {
            if d.bs_df_noise[i] != 0 {
                for j in 0..n_q {
                    let sym = huff_decode(br, &SBR_HUFF[t_huff])?;
                    let v = (i32::from(nq[i][j]) + delta * sym) as u8;
                    if v > 30 {
                        return Err(DecodeError::InvalidData);
                    }
                    nq[i + 1][j] = v;
                }
            } else {
                nq[i + 1][0] = (delta * br.read(5)? as i32) as u8;
                if nq[i + 1][0] > 30 {
                    return Err(DecodeError::InvalidData);
                }
                for j in 1..n_q {
                    let sym = huff_decode(br, &SBR_HUFF[f_huff])?;
                    let v = (i32::from(nq[i + 1][j - 1]) + delta * sym) as u8;
                    if v > 30 {
                        return Err(DecodeError::InvalidData);
                    }
                    nq[i + 1][j] = v;
                }
            }
        }
        nq[0] = nq[d.bs_num_noise];
        d.noise_facs_q = nq;
        Ok(())
    }

    /// 应用一帧 SBR：输入为 1024 点核心 PCM（±32768 标度），输出 2048 点（同标度）。
    pub fn apply(
        &mut self,
        id_aac: u8,
        in_ch0: &[f32; 1024],
        in_ch1: Option<&[f32; 1024]>,
        out0: &mut [f32; SBR_FRAME_SAMPLES],
        out1: &mut [f32; SBR_FRAME_SAMPLES],
    ) {
        let nch = if id_aac == ELEM_CPE { 2 } else { 1 };
        let SbrState {
            cfg,
            data,
            work,
            ps,
        } = self;
        if id_aac != cfg.id_aac || (cfg.start && !cfg.ready_for_dequant) {
            cfg.start = false;
            cfg.ready_for_dequant = false;
            cfg.kx[1] = 32;
            cfg.m[1] = 0;
            data[0].e_a[1] = -1;
            data[1].e_a[1] = -1;
            cfg.spectrum = SpectrumParams::INVALID;
        }
        if !cfg.kx_and_m_pushed {
            cfg.kx[0] = cfg.kx[1];
            cfg.m[0] = cfg.m[1];
        } else {
            cfg.kx_and_m_pushed = false;
        }
        if cfg.start {
            dequant(cfg, data, id_aac);
            cfg.ready_for_dequant = false;
        }
        for ch in 0..nch {
            let input: &[f32; 1024] = if ch == 0 {
                in_ch0
            } else {
                in_ch1.unwrap_or(in_ch0)
            };
            let pos = data[ch].ypos;
            qmf_analysis(
                &mut data[ch].analysis,
                &mut data[ch].w,
                pos,
                &mut work.z,
                input,
            );
            lf_gen(cfg.kx, &data[ch].w, pos, &mut work.x_low);
            data[ch].ypos = pos ^ 1;
            if cfg.start {
                hf_inverse_filter(&mut work.alpha0, &mut work.alpha1, &work.x_low, cfg.k[0]);
                sbr_chirp(cfg.n_q, &mut data[ch]);
                hf_gen_ch(cfg, &data[ch], work);
                if mapping(cfg, &mut data[ch], work) {
                    env_estimate(cfg, &data[ch], &work.x_high, &mut work.e_curr);
                    gain_calc(cfg, &mut data[ch], work);
                    hf_assemble(cfg, &mut data[ch], work);
                }
            }
            x_gen(cfg, &data[ch], &mut work.x[ch], &work.x_low);
        }
        // 单声道核心 + SBR = 隐含 HE-AACv2（参考实现：m4ac.ps == 1）：对 QMF 频谱做 PS，
        // 无有效 PS 数据（start == false）时左右复制单声道。
        let out_nch = if id_aac == ELEM_SCE { 2 } else { nch };
        if id_aac == ELEM_SCE {
            let top = cfg.kx[1] + cfg.m[1];
            let [x_l, x_r] = &mut work.x;
            if ps.active() {
                ps.apply(x_l, x_r, top);
            } else {
                *x_r = *x_l;
            }
        }
        for ch in 0..out_nch {
            let out: &mut [f32; SBR_FRAME_SAMPLES] = if ch == 0 { out0 } else { out1 };
            qmf_synthesis(
                &mut work.x[ch],
                &mut work.mdct_buf,
                &mut data[ch].synth_buf,
                &mut data[ch].synth_off,
                out,
            );
        }
    }
}

fn copy_sbr_grid(dst: &mut SbrData, src: &SbrData) {
    dst.bs_freq_res[0] = dst.bs_freq_res[dst.bs_num_env];
    dst.t_env_num_env_old = dst.t_env[dst.bs_num_env];
    dst.e_a[0] = i32::from(dst.e_a[1] != dst.bs_num_env as i32);
    dst.e_a[0] = -dst.e_a[0];
    dst.bs_freq_res[1..].copy_from_slice(&src.bs_freq_res[1..]);
    dst.t_env = src.t_env;
    dst.t_q = src.t_q;
    dst.bs_num_env = src.bs_num_env;
    dst.bs_amp_res = src.bs_amp_res;
    dst.bs_num_noise = src.bs_num_noise;
    dst.bs_frame_class = src.bs_frame_class;
    dst.e_a[1] = src.e_a[1];
}

impl SbrCfg {
    fn in_table(table: &[i32], last: usize, needle: i32) -> bool {
        table.iter().take(last + 1).any(|&v| v == needle)
    }

    /// Limiter 频率带表（14496-3 4.A.5.5）。
    fn make_f_tablelim(&mut self) {
        if self.bs_limiter_bands > 0 {
            const BANDS_WARPED: [f32; 3] = [1.3271518, 1.1850928, 1.1198716];
            let lim = BANDS_WARPED[usize::from(self.bs_limiter_bands - 1)];
            let mut patch_borders = [0i32; 7];
            patch_borders[0] = self.kx[1];
            for k in 1..=self.num_patches as usize {
                patch_borders[k] = patch_borders[k - 1] + self.patch_num_subbands[k - 1];
            }
            let n0 = self.n[0] as usize;
            for k in 0..=n0 {
                self.f_tablelim[k] = self.f_tablelow[k];
            }
            let np = self.num_patches as usize;
            self.f_tablelim[n0 + 1..n0 + np].copy_from_slice(&patch_borders[1..np]);
            let total = n0 + self.num_patches as usize;
            sort_i32(&mut self.f_tablelim[..total]);
            self.n_lim = (n0 + self.num_patches as usize - 1) as i32;
            let mut in_ = 1usize;
            let mut out = 0usize;
            while out < self.n_lim as usize {
                if in_ >= total || out >= self.f_tablelim.len() {
                    break;
                }
                if self.f_tablelim[in_] as f32 >= self.f_tablelim[out] as f32 * lim {
                    out += 1;
                    self.f_tablelim[out] = self.f_tablelim[in_];
                    in_ += 1;
                } else if self.f_tablelim[in_] == self.f_tablelim[out]
                    || !Self::in_table(
                        &patch_borders,
                        self.num_patches as usize,
                        self.f_tablelim[in_],
                    )
                {
                    in_ += 1;
                    self.n_lim -= 1;
                } else if !Self::in_table(
                    &patch_borders,
                    self.num_patches as usize,
                    self.f_tablelim[out],
                ) {
                    self.f_tablelim[out] = self.f_tablelim[in_];
                    in_ += 1;
                    self.n_lim -= 1;
                } else {
                    out += 1;
                    self.f_tablelim[out] = self.f_tablelim[in_];
                    in_ += 1;
                }
            }
        } else {
            self.f_tablelim[0] = self.f_tablelow[0];
            self.f_tablelim[1] = self.f_tablelow[self.n[0] as usize];
            self.n_lim = 1;
        }
    }

    fn check_n_master(&self) -> bool {
        self.n_master > 0 && self.spectrum.xover_band < self.n_master as u8
    }

    /// 主频率带表（14496-3 4.A.5.3）。
    fn make_f_master(&mut self) -> bool {
        let sr = self.sample_rate;
        let offset_row = match sr {
            16000 => 0,
            22050 => 1,
            24000 => 2,
            32000 => 3,
            44100 | 48000 | 64000 => 4,
            88200 | 96000 | 128000 | 176400 | 192000 => 5,
            _ => return false,
        };
        let temp: u32 = if sr < 32000 {
            3000
        } else if sr < 64000 {
            4000
        } else {
            5000
        };
        let start_min = ((temp << 7) + (sr >> 1)) / sr;
        let stop_min = ((temp << 8) + (sr >> 1)) / sr;
        let sp = self.spectrum;
        self.k[0] =
            start_min as i32 + i32::from(SBR_OFFSET[offset_row][usize::from(sp.start_freq)]);
        if sp.stop_freq < 14 {
            let mut stop_dk = [0i32; 13];
            if !make_bands(&mut stop_dk, stop_min as i32, 64, 13) {
                return false;
            }
            sort_i32(&mut stop_dk);
            let mut k2 = stop_min as i32;
            for &v in stop_dk.iter().take(usize::from(sp.stop_freq)) {
                k2 += v;
            }
            self.k[2] = k2;
        } else if sp.stop_freq == 14 {
            self.k[2] = 2 * self.k[0];
        } else if sp.stop_freq == 15 {
            self.k[2] = 3 * self.k[0];
        } else {
            return false;
        }
        self.k[2] = self.k[2].min(64);
        let max_qmf_subbands: i32 = if sr <= 32000 {
            48
        } else if sr == 44100 {
            35
        } else if sr >= 48000 {
            32
        } else {
            0
        };
        if self.k[2] - self.k[0] > max_qmf_subbands {
            return false;
        }
        if sp.freq_scale == 0 {
            let dk = i32::from(sp.alter_scale) + 1;
            self.n_master = ((self.k[2] - self.k[0] + (dk & 2)) >> dk) << 1;
            if !self.check_n_master() {
                return false;
            }
            for k in 1..=self.n_master as usize {
                self.f_master[k] = dk;
            }
            let k2diff = self.k[2] - self.k[0] - self.n_master * dk;
            if k2diff < 0 {
                self.f_master[1] -= 1;
                self.f_master[2] -= i32::from(k2diff < -1);
            } else if k2diff != 0 {
                self.f_master[self.n_master as usize] += 1;
            }
            self.f_master[0] = self.k[0];
            for k in 1..=self.n_master as usize {
                self.f_master[k] += self.f_master[k - 1];
            }
        } else {
            let half_bands = 7 - i32::from(sp.freq_scale);
            let two_regions = 49 * self.k[2] > 110 * self.k[0];
            if two_regions {
                self.k[1] = 2 * self.k[0];
            } else {
                self.k[1] = self.k[2];
            }
            let num_bands_0 =
                lrintf(half_bands as f32 * log2f(self.k[1] as f32 / self.k[0] as f32)) * 2;
            if num_bands_0 <= 0 || num_bands_0 as usize > 48 {
                return false;
            }
            let mut vk0 = [0i32; 49];
            if !make_bands(&mut vk0[1..], self.k[0], self.k[1], num_bands_0) {
                return false;
            }
            sort_i32(&mut vk0[1..1 + num_bands_0 as usize]);
            let vdk0_max = vk0[num_bands_0 as usize];
            vk0[0] = self.k[0];
            for k in 1..=num_bands_0 as usize {
                if vk0[k] <= 0 {
                    return false;
                }
                vk0[k] += vk0[k - 1];
            }
            if two_regions {
                let invwarp = if sp.alter_scale != 0 {
                    0.769_230_8f32
                } else {
                    1.0f32
                };
                let num_bands_1 = lrintf(
                    half_bands as f32 * invwarp * log2f(self.k[2] as f32 / self.k[1] as f32),
                ) * 2;
                if num_bands_1 <= 0 || num_bands_1 as usize > 48 {
                    return false;
                }
                let mut vk1 = [0i32; 49];
                if !make_bands(&mut vk1[1..], self.k[1], self.k[2], num_bands_1) {
                    return false;
                }
                let n1 = num_bands_1 as usize;
                let vdk1_min = vk1[1..=n1].iter().copied().min().unwrap_or(0);
                if vdk1_min < vdk0_max {
                    sort_i32(&mut vk1[1..=n1]);
                    let change = (vdk0_max - vk1[1]).min((vk1[n1] - vk1[1]) >> 1);
                    vk1[1] += change;
                    vk1[n1] -= change;
                }
                sort_i32(&mut vk1[1..=n1]);
                vk1[0] = self.k[1];
                for k in 1..=n1 {
                    if vk1[k] <= 0 {
                        return false;
                    }
                    vk1[k] += vk1[k - 1];
                }
                self.n_master = num_bands_0 + num_bands_1;
                if !self.check_n_master() {
                    return false;
                }
                self.f_master[..=num_bands_0 as usize]
                    .copy_from_slice(&vk0[..=num_bands_0 as usize]);
                self.f_master[num_bands_0 as usize + 1..num_bands_0 as usize + 1 + n1]
                    .copy_from_slice(&vk1[1..=n1]);
            } else {
                self.n_master = num_bands_0;
                if !self.check_n_master() {
                    return false;
                }
                self.f_master[..=num_bands_0 as usize]
                    .copy_from_slice(&vk0[..=num_bands_0 as usize]);
            }
        }
        true
    }

    /// 派生频率带表（14496-3 4.A.5.3 后半 + patch 构造 + limiter 表）。
    fn make_f_derived(&mut self) -> bool {
        let xover = self.spectrum.xover_band as usize;
        self.n[1] = self.n_master - xover as i32;
        self.n[0] = (self.n[1] + 1) >> 1;
        let n1 = self.n[1] as usize;
        let n0 = self.n[0] as usize;
        if xover + n1 + 1 > self.f_master.len()
            || n1 + 1 > self.f_tablehigh.len()
            || n0 + 1 > self.f_tablelow.len()
        {
            return false;
        }
        self.f_tablehigh[..=n1].copy_from_slice(&self.f_master[xover..=xover + n1]);
        self.m[1] = self.f_tablehigh[n1] - self.f_tablehigh[0];
        self.kx[1] = self.f_tablehigh[0];
        if self.kx[1] + self.m[1] > 64 || self.kx[1] > 32 || self.kx[1] <= 0 {
            return false;
        }
        self.f_tablelow[0] = self.f_tablehigh[0];
        let temp = self.n[1] & 1;
        for k in 1..=n0 {
            let idx = (2 * k) as i32 - temp;
            if idx < 0 || idx as usize > n1 {
                return false;
            }
            self.f_tablelow[k] = self.f_tablehigh[idx as usize];
        }
        self.n_q = (lrintf(
            f32::from(self.spectrum.noise_bands) * log2f(self.k[2] as f32 / self.kx[1] as f32),
        ))
        .max(1);
        if self.n_q > 5 {
            return false;
        }
        self.f_tablenoise[0] = self.f_tablelow[0];
        let mut temp = 0i32;
        for k in 1..=self.n_q as usize {
            temp += (self.n[0] - temp) / (self.n_q + 1 - k as i32);
            if temp < 0 || temp as usize > n0 {
                return false;
            }
            self.f_tablenoise[k] = self.f_tablelow[temp as usize];
        }
        if !self.hf_calc_npatches() {
            return false;
        }
        self.make_f_tablelim();
        true
    }

    /// patch 构造（14496-3 4.A.6.3 图 4.46）。
    #[allow(unused_assignments)]
    fn hf_calc_npatches(&mut self) -> bool {
        let mut last_k = -1i32;
        let mut last_msb = -1i32;
        let mut sb = 0i32;
        let mut msb = self.k[0];
        let mut usb = self.kx[1];
        let goal_sb = ((1000i32 << 11) + (self.sample_rate as i32 >> 1)) / self.sample_rate as i32;
        self.num_patches = 0;
        let mut k: i32 = if goal_sb < self.kx[1] + self.m[1] {
            let mut kk = 0i32;
            while kk < 49 && self.f_master[kk as usize] < goal_sb {
                kk += 1;
            }
            kk
        } else {
            self.n_master
        };
        loop {
            let mut odd = 0i32;
            if k == last_k && msb == last_msb {
                return false;
            }
            last_k = k;
            last_msb = msb;
            let mut i = k;
            loop {
                if !(i == k || sb > (self.k[0] - 1 + msb - odd)) {
                    break;
                }
                if !(0..49).contains(&i) {
                    return false;
                }
                sb = self.f_master[i as usize];
                odd = (sb + self.k[0]) & 1;
                i -= 1;
            }
            if self.num_patches > 5 {
                return false;
            }
            let np = self.num_patches as usize;
            self.patch_num_subbands[np] = (sb - usb).max(0);
            self.patch_start_subband[np] = self.k[0] - odd - self.patch_num_subbands[np];
            if self.patch_num_subbands[np] > 0 {
                usb = sb;
                msb = sb;
                self.num_patches += 1;
            } else {
                msb = self.kx[1];
            }
            if !(0..49).contains(&k) {
                return false;
            }
            if self.f_master[k as usize] - sb < 3 {
                k = self.n_master;
            }
            if sb == self.kx[1] + self.m[1] {
                break;
            }
        }
        if self.num_patches > 1 {
            let last = (self.num_patches - 1) as usize;
            if self.patch_num_subbands[last] < 3 {
                self.num_patches -= 1;
            }
        }
        true
    }
}

// ---------- 高频生成与输出（应用期） ----------

/// 去量化（14496-3 4.A.2.5）。
fn dequant(cfg: &SbrCfg, data: &mut [SbrData; 2], id_aac: u8) {
    const EXP2_TAB: [f32; 2] = [1.0, core::f32::consts::SQRT_2];
    if id_aac == ELEM_CPE && cfg.bs_coupling {
        let pan_offset: i32 = if data[0].bs_amp_res { 12 } else { 24 };
        let num_env = data[0].bs_num_env;
        for e in 1..=num_env {
            let fr = data[0].bs_freq_res[e] as usize;
            let n_env = cfg.n[fr] as usize;
            for k in 0..n_env {
                let (temp1, temp2) = if data[0].bs_amp_res {
                    (
                        exp2fi(i32::from(data[0].env_facs_q[e][k]) + 7),
                        exp2fi(pan_offset - i32::from(data[1].env_facs_q[e][k])),
                    )
                } else {
                    let q0 = i32::from(data[0].env_facs_q[e][k]);
                    let d1 = pan_offset - i32::from(data[1].env_facs_q[e][k]);
                    (
                        exp2fi((q0 >> 1) + 7) * EXP2_TAB[(q0 & 1) as usize],
                        exp2fi((d1 >> 1) + 7) * EXP2_TAB[(d1 & 1) as usize],
                    )
                };
                let temp1 = if temp1 > 1e20 { 1.0 } else { temp1 };
                let fac = temp1 / (1.0 + temp2);
                data[0].env_facs[e][k] = fac;
                data[1].env_facs[e][k] = fac * temp2;
            }
        }
        for e in 1..=data[0].bs_num_noise {
            for k in 0..cfg.n_q as usize {
                let temp1 = exp2fi(NOISE_FLOOR_OFFSET - i32::from(data[0].noise_facs_q[e][k]) + 1);
                let temp2 = exp2fi(12 - i32::from(data[1].noise_facs_q[e][k]));
                let fac = temp1 / (1.0 + temp2);
                data[0].noise_facs[e][k] = fac;
                data[1].noise_facs[e][k] = fac * temp2;
            }
        }
    } else {
        let nch = if id_aac == ELEM_CPE { 2 } else { 1 };
        for ch in 0..nch {
            for e in 1..=data[ch].bs_num_env {
                let fr = data[ch].bs_freq_res[e] as usize;
                let n_env = cfg.n[fr] as usize;
                for k in 0..n_env {
                    let q = i32::from(data[ch].env_facs_q[e][k]);
                    let mut v = if data[ch].bs_amp_res {
                        exp2fi(q + 6)
                    } else {
                        exp2fi((q >> 1) + 6) * EXP2_TAB[(q & 1) as usize]
                    };
                    if v > 1e20 {
                        v = 1.0;
                    }
                    data[ch].env_facs[e][k] = v;
                }
            }
            for e in 1..=data[ch].bs_num_noise {
                for k in 0..cfg.n_q as usize {
                    data[ch].noise_facs[e][k] =
                        exp2fi(NOISE_FLOOR_OFFSET - i32::from(data[ch].noise_facs_q[e][k]));
                }
            }
        }
    }
}

/// 64 点 MDCT（矩阵式，含缩放常数；64 入 → 64 出，与参考实现 `len=64, inv=1` 一致）。
fn mdct64(input: &[f32; 64], out: &mut [f32; 64], scale: f32) {
    for i in 0..64 {
        let row = &MDCT64_COS[i];
        let mut acc = 0.0f32;
        for j in 0..64 {
            acc += row[j] * input[j];
        }
        out[i] = scale * acc;
    }
}

fn sum64x5(z: &mut [f32; 320]) {
    for k in 0..64 {
        z[k] = z[k] + z[k + 64] + z[k + 128] + z[k + 192] + z[k + 256];
    }
}

fn qmf_pre_shuffle(z: &mut [f32; 320]) {
    z[64] = z[0];
    z[65] = z[1];
    let mut k = 1usize;
    while k < 31 {
        z[64 + 2 * k] = -z[64 - k];
        z[64 + 2 * k + 1] = z[k + 1];
        z[64 + 2 * k + 2] = -z[63 - k];
        z[64 + 2 * k + 3] = z[k + 2];
        k += 2;
    }
    z[64 + 2 * 31] = -z[64 - 31];
    z[64 + 2 * 31 + 1] = z[32];
}

/// QMF 分析滤波：1024 点核心 PCM（±32768）→ 32 个时隙 × 32 子带（复）。
fn qmf_analysis(
    x: &mut [f32; 1312],
    w: &mut [[[[f32; 2]; 32]; 32]; 2],
    buf_idx: usize,
    z: &mut [f32; 320],
    input: &[f32; 1024],
) {
    x.copy_within(1024..1312, 0);
    x[288..1312].copy_from_slice(input);
    for i in 0..32 {
        let xoff = i * 32;
        for k in 0..320 {
            z[k] = QMF_WINDOW_DS[k] * x[xoff + 319 - k];
        }
        sum64x5(z);
        qmf_pre_shuffle(z);
        let mut inp = [0.0f32; 64];
        inp.copy_from_slice(&z[64..128]);
        let mut out = [0.0f32; 64];
        mdct64(&inp, &mut out, MDCT_ANALYSIS_SCALE);
        z[..64].copy_from_slice(&out);
        let mut lin = [0.0f32; 64];
        for k in (0..32).step_by(2) {
            lin[2 * k] = -z[63 - k];
            lin[2 * k + 1] = z[k];
            lin[2 * k + 2] = -z[62 - k];
            lin[2 * k + 3] = z[k + 1];
        }
        for k in 0..32 {
            w[buf_idx][i][k][0] = lin[2 * k];
            w[buf_idx][i][k][1] = lin[2 * k + 1];
        }
    }
}

fn neg_odd_64(x: &mut [f32; 64]) {
    let mut i = 1usize;
    while i < 64 {
        x[i] = -x[i];
        x[i + 2] = -x[i + 2];
        i += 4;
    }
}

/// QMF 合成滤波：32 时隙 × 64 子带 → 2048 点 PCM（±32768 标度）。
fn qmf_synthesis(
    x: &mut [[[f32; 64]; 38]; 2],
    mdct_buf: &mut [[f32; 64]; 2],
    v0: &mut [f32; SBR_SYNTH_BUF],
    v_off: &mut i32,
    out: &mut [f32; SBR_FRAME_SAMPLES],
) {
    for i in 0..32 {
        if *v_off < 128 {
            v0.copy_within(0..1152, 1152);
            *v_off = SBR_SYNTH_BUF as i32 - 1152 - 128;
        } else {
            *v_off -= 128;
        }
        let vo = *v_off as usize;
        neg_odd_64(&mut x[1][i]);
        let mut in0 = [0.0f32; 64];
        let mut in1 = [0.0f32; 64];
        in0.copy_from_slice(&x[0][i][..64]);
        in1.copy_from_slice(&x[1][i][..64]);
        mdct64(&in0, &mut mdct_buf[0], MDCT_SYNTH_SCALE);
        mdct64(&in1, &mut mdct_buf[1], MDCT_SYNTH_SCALE);
        let mut v = [0.0f32; 128];
        for k in 0..64 {
            let s0 = mdct_buf[1][k];
            let s1 = mdct_buf[0][63 - k];
            v[k] = s0 - s1;
            v[127 - k] = s0 + s1;
        }
        v0[vo..vo + 128].copy_from_slice(&v);
        let o = &mut out[i * 64..i * 64 + 64];
        const SEG: [(usize, usize); 10] = [
            (0, 0),
            (192, 64),
            (256, 128),
            (448, 192),
            (512, 256),
            (704, 320),
            (768, 384),
            (960, 448),
            (1024, 512),
            (1216, 576),
        ];
        for n in 0..64 {
            let mut acc = 0.0f32;
            for &(vo_off, w_off) in SEG.iter() {
                acc += v0[vo + vo_off + n] * QMF_WINDOW_US[w_off + n];
            }
            o[n] = acc;
        }
    }
}

/// 低频子带拼接（14496-3 4.A.6.1）。
fn lf_gen(
    kx: [i32; 2],
    w: &[[[[f32; 2]; 32]; 32]; 2],
    buf_idx: usize,
    x_low: &mut [[[f32; 2]; 40]; 32],
) {
    const T_HFGEN: usize = 8;
    const I_F: usize = 32;
    for k in 0..32 {
        x_low[k] = [[0.0; 2]; 40];
    }
    for k in 0..kx[1] as usize {
        for i in T_HFGEN..I_F + T_HFGEN {
            x_low[k][i] = w[buf_idx][i - T_HFGEN][k];
        }
    }
    let prev = 1 - buf_idx;
    for k in 0..kx[0] as usize {
        for i in 0..T_HFGEN {
            x_low[k][i] = w[prev][i + I_F - T_HFGEN][k];
        }
    }
}

/// 线性预测逆滤波系数（14496-3 4.A.6.2）。
fn hf_inverse_filter(
    alpha0: &mut [[f32; 2]; 64],
    alpha1: &mut [[f32; 2]; 64],
    x_low: &[[[f32; 2]; 40]; 32],
    k0: i32,
) {
    for k in 0..k0 as usize {
        let x = &x_low[k];
        let mut phi = [[[0.0f32; 2]; 2]; 3];
        let mut real_sum2 = x[0][0] * x[2][0] + x[0][1] * x[2][1];
        let mut imag_sum2 = x[0][0] * x[2][1] - x[0][1] * x[2][0];
        let mut real_sum1 = 0.0f32;
        let mut imag_sum1 = 0.0f32;
        let mut real_sum0 = 0.0f32;
        for i in 1..38 {
            real_sum0 += x[i][0] * x[i][0] + x[i][1] * x[i][1];
            real_sum1 += x[i][0] * x[i + 1][0] + x[i][1] * x[i + 1][1];
            imag_sum1 += x[i][0] * x[i + 1][1] - x[i][1] * x[i + 1][0];
            real_sum2 += x[i][0] * x[i + 2][0] + x[i][1] * x[i + 2][1];
            imag_sum2 += x[i][0] * x[i + 2][1] - x[i][1] * x[i + 2][0];
        }
        phi[0][1][0] = real_sum2;
        phi[0][1][1] = imag_sum2;
        phi[2][1][0] = real_sum0 + x[0][0] * x[0][0] + x[0][1] * x[0][1];
        phi[1][0][0] = real_sum0 + x[38][0] * x[38][0] + x[38][1] * x[38][1];
        phi[1][1][0] = real_sum1 + x[0][0] * x[1][0] + x[0][1] * x[1][1];
        phi[1][1][1] = imag_sum1 + x[0][0] * x[1][1] - x[0][1] * x[1][0];
        phi[0][0][0] = real_sum1 + x[38][0] * x[39][0] + x[38][1] * x[39][1];
        phi[0][0][1] = imag_sum1 + x[38][0] * x[39][1] - x[38][1] * x[39][0];

        let dk = phi[2][1][0] * phi[1][0][0]
            - (phi[1][1][0] * phi[1][1][0] + phi[1][1][1] * phi[1][1][1]) / 1.000001f32;
        let mut a1 = [0.0f32; 2];
        if dk != 0.0 {
            let temp_real = phi[0][0][0] * phi[1][1][0]
                - phi[0][0][1] * phi[1][1][1]
                - phi[0][1][0] * phi[1][0][0];
            let temp_im = phi[0][0][0] * phi[1][1][1] + phi[0][0][1] * phi[1][1][0]
                - phi[0][1][1] * phi[1][0][0];
            a1[0] = temp_real / dk;
            a1[1] = temp_im / dk;
        }
        let mut a0 = [0.0f32; 2];
        if phi[1][0][0] != 0.0 {
            let temp_real = phi[0][0][0] + a1[0] * phi[1][1][0] + a1[1] * phi[1][1][1];
            let temp_im = phi[0][0][1] + a1[1] * phi[1][1][0] - a1[0] * phi[1][1][1];
            a0[0] = -temp_real / phi[1][0][0];
            a0[1] = -temp_im / phi[1][0][0];
        }
        if a1[0] * a1[0] + a1[1] * a1[1] >= 16.0 || a0[0] * a0[0] + a0[1] * a0[1] >= 16.0 {
            a1 = [0.0; 2];
            a0 = [0.0; 2];
        }
        alpha0[k] = a0;
        alpha1[k] = a1;
    }
}

/// Chirp 因子（14496-3 4.A.6.6）。
fn sbr_chirp(n_q: i32, d: &mut SbrData) {
    const BW_TAB: [f32; 4] = [0.0, 0.75, 0.9, 0.98];
    for i in 0..n_q as usize {
        let m0 = d.bs_invf_mode[0][i];
        let m1 = d.bs_invf_mode[1][i];
        let mut new_bw = if m0 + m1 == 1 {
            0.6
        } else {
            BW_TAB[m0 as usize]
        };
        let old = d.bw_array[i];
        new_bw = if new_bw < old {
            0.75 * new_bw + 0.25 * old
        } else {
            0.90625 * new_bw + 0.09375 * old
        };
        d.bw_array[i] = if new_bw < 0.015625 { 0.0 } else { new_bw };
    }
}

/// 高频生成（14496-3 4.A.6.3）：按 patch 把低频子带搬移到高频并做线性预测外推。/// 单声道高频生成：`apply` 内调用。
fn hf_gen_ch(cfg: &SbrCfg, d: &SbrData, work: &mut SbrWork) {
    let mut g: i32 = 0;
    let mut k = cfg.kx[1];
    let alpha0 = &work.alpha0;
    let alpha1 = &work.alpha1;
    for j in 0..cfg.num_patches as usize {
        for x in 0..cfg.patch_num_subbands[j] {
            let p = cfg.patch_start_subband[j] + x;
            if !(0..32).contains(&p) {
                return;
            }
            while g <= cfg.n_q && k >= cfg.f_tablenoise[g as usize] {
                g += 1;
            }
            g -= 1;
            if g < 0 {
                return;
            }
            let bw = d.bw_array[g as usize];
            let a0 = alpha0[p as usize];
            let a1 = alpha1[p as usize];
            let alpha = [a1[0] * bw * bw, a1[1] * bw * bw, a0[0] * bw, a0[1] * bw];
            let start = 2 * d.t_env[0] as i32;
            let end = 2 * d.t_env[d.bs_num_env] as i32;
            let xl = &work.x_low[p as usize];
            let xh = &mut work.x_high[k as usize];
            for i in start..end {
                let idx = i as usize + ENV_ADJ;
                if !(2..40).contains(&idx) {
                    continue;
                }
                let l0 = xl[idx - 2];
                let l1 = xl[idx - 1];
                let l2 = xl[idx];
                xh[idx][0] = l0[0] * alpha[0] - l0[1] * alpha[1] + l1[0] * alpha[2]
                    - l1[1] * alpha[3]
                    + l2[0];
                xh[idx][1] = l0[1] * alpha[0]
                    + l0[0] * alpha[1]
                    + l1[1] * alpha[2]
                    + l1[0] * alpha[3]
                    + l2[1];
            }
            k += 1;
        }
    }
    let end_k = cfg.m[1] + cfg.kx[1];
    if k < end_k && k >= 0 && end_k <= 64 {
        for kk in k as usize..end_k as usize {
            work.x_high[kk] = [[0.0; 2]; 40];
        }
    }
}

/// 高频映射（14496-3 4.A.6.4）。
fn mapping(cfg: &SbrCfg, d: &mut SbrData, work: &mut SbrWork) -> bool {
    for row in d.s_indexmapped[1..8].iter_mut() {
        *row = [0; 48];
    }
    let kx1 = cfg.kx[1];
    for e in 0..d.bs_num_env {
        let fr = d.bs_freq_res[e + 1] as usize;
        let ilim = cfg.n[fr] as usize;
        let table_hi = fr != 0;
        // 用局部数组避免同时借用 cfg 与 work
        let mut table = [0i32; 49];
        let tablen = if table_hi {
            cfg.n[1] as usize + 1
        } else {
            cfg.n[0] as usize + 1
        };
        for (t, slot) in table.iter_mut().take(tablen).enumerate() {
            *slot = if table_hi {
                cfg.f_tablehigh[t]
            } else {
                cfg.f_tablelow[t]
            };
        }
        if kx1 != table[0] {
            return false;
        }
        for i in 0..ilim {
            for m in table[i]..table[i + 1] {
                let idx = (m - kx1) as usize;
                if idx >= 48 {
                    return false;
                }
                work.e_origmapped[e][idx] = d.env_facs[e + 1][i];
            }
        }
        let k_noise = usize::from(d.bs_num_noise > 1 && d.t_env[e] >= d.t_q[1]);
        for i in 0..cfg.n_q as usize {
            for m in cfg.f_tablenoise[i]..cfg.f_tablenoise[i + 1] {
                let idx = (m - kx1) as usize;
                if idx >= 48 {
                    return false;
                }
                work.q_mapped[e][idx] = d.noise_facs[k_noise + 1][i];
            }
        }
        if d.bs_add_harmonic_flag {
            for i in 0..cfg.n[1] as usize {
                let mid = (cfg.f_tablehigh[i] + cfg.f_tablehigh[i + 1]) >> 1;
                let idx = mid - kx1;
                if !(0..48).contains(&idx) {
                    return false;
                }
                let cond = e as i32 >= d.e_a[1] || d.s_indexmapped[0][idx as usize] == 1;
                d.s_indexmapped[e + 1][idx as usize] = d.bs_add_harmonic[i] * u8::from(cond);
            }
        }
        for i in 0..ilim {
            let mut present = false;
            for m in table[i]..table[i + 1] {
                let idx = (m - kx1) as usize;
                if idx >= 48 {
                    return false;
                }
                if d.s_indexmapped[e + 1][idx] != 0 {
                    present = true;
                    break;
                }
            }
            let start = (table[i] - kx1) as usize;
            let len = (table[i + 1] - table[i]) as usize;
            if start + len > 48 {
                return false;
            }
            for slot in work.s_mapped[e][start..start + len].iter_mut() {
                *slot = u8::from(present);
            }
        }
    }
    d.s_indexmapped[0] = d.s_indexmapped[d.bs_num_env];
    true
}

/// 当前包络能量估计（14496-3 4.A.6.5）。
fn env_estimate(
    cfg: &SbrCfg,
    d: &SbrData,
    x_high: &[[[f32; 2]; 40]; 64],
    e_curr: &mut [[f32; 48]; 8],
) {
    let kx1 = cfg.kx[1];
    if cfg.bs_interpol_freq {
        for e in 0..d.bs_num_env {
            let recip = 0.5f32 / f32::from(d.t_env[e + 1] - d.t_env[e]);
            let ilb = d.t_env[e] as usize * 2 + ENV_ADJ;
            let iub = d.t_env[e + 1] as usize * 2 + ENV_ADJ;
            for m in 0..cfg.m[1] as usize {
                let sum = sum_square(&x_high[(m + kx1 as usize).min(63)], ilb, iub);
                e_curr[e][m] = sum * recip;
            }
        }
    } else {
        for e in 0..d.bs_num_env {
            let env_size = 2 * (d.t_env[e + 1] - d.t_env[e]) as i32;
            let ilb = d.t_env[e] as usize * 2 + ENV_ADJ;
            let iub = d.t_env[e + 1] as usize * 2 + ENV_ADJ;
            let fr = d.bs_freq_res[e + 1] as usize;
            let n_env = cfg.n[fr] as usize;
            for p in 0..n_env {
                let (t0, t1) = if fr != 0 {
                    (cfg.f_tablehigh[p], cfg.f_tablehigh[p + 1])
                } else {
                    (cfg.f_tablelow[p], cfg.f_tablelow[p + 1])
                };
                let den = env_size * (t1 - t0);
                let mut sum = 0.0f32;
                for k in t0..t1 {
                    sum += sum_square(&x_high[k as usize], ilb, iub);
                }
                sum /= den as f32;
                for k in t0..t1 {
                    e_curr[e][(k - kx1) as usize] = sum;
                }
            }
        }
    }
}

fn sum_square(x: &[[f32; 2]; 40], start: usize, end: usize) -> f32 {
    let mut sum0 = 0.0f32;
    let mut sum1 = 0.0f32;
    let mut i = start;
    while i + 1 < end {
        sum0 += x[i][0] * x[i][0];
        sum1 += x[i][1] * x[i][1];
        sum0 += x[i + 1][0] * x[i + 1][0];
        sum1 += x[i + 1][1] * x[i + 1][1];
        i += 2;
    }
    sum0 + sum1
}

/// 增益计算（14496-3 4.A.6.7）。
fn gain_calc(cfg: &SbrCfg, d: &mut SbrData, work: &mut SbrWork) {
    const LIMGAIN: [f32; 4] = [0.70795, 1.0, 1.41254, 1e10];
    let kx1 = cfg.kx[1];
    for e in 0..d.bs_num_env {
        let delta = i32::from(!(e as i32 == d.e_a[1] || e as i32 == d.e_a[0])) as f32;
        for k in 0..cfg.n_lim as usize {
            let lo = (cfg.f_tablelim[k] - kx1) as usize;
            let hi = (cfg.f_tablelim[k + 1] - kx1) as usize;
            if hi > 48 || lo > hi {
                continue;
            }
            let mut sum = [0.0f32; 2];
            for m in lo..hi {
                let temp = work.e_origmapped[e][m] / (1.0 + work.q_mapped[e][m]);
                work.q_m[e][m] = sqrt_f32(temp * work.q_mapped[e][m]);
                work.s_m[e][m] = sqrt_f32(temp * f32::from(d.s_indexmapped[e + 1][m]));
                if work.s_mapped[e][m] == 0 {
                    work.gain[e][m] = sqrt_f32(
                        work.e_origmapped[e][m]
                            / ((1.0 + work.e_curr[e][m]) * (1.0 + work.q_mapped[e][m] * delta)),
                    );
                } else {
                    work.gain[e][m] = sqrt_f32(
                        work.e_origmapped[e][m] * work.q_mapped[e][m]
                            / ((1.0 + work.e_curr[e][m]) * (1.0 + work.q_mapped[e][m])),
                    );
                }
                work.gain[e][m] += FLT_MIN;
            }
            for m in lo..hi {
                sum[0] += work.e_origmapped[e][m];
                sum[1] += work.e_curr[e][m];
            }
            let mut gain_max = LIMGAIN[usize::from(cfg.bs_limiter_gains)]
                * sqrt_f32((FLT_EPSILON + sum[0]) / (FLT_EPSILON + sum[1]));
            gain_max = gain_max.min(100000.0);
            for m in lo..hi {
                let q_m_max = work.q_m[e][m] * gain_max / work.gain[e][m];
                work.q_m[e][m] = work.q_m[e][m].min(q_m_max);
                work.gain[e][m] = work.gain[e][m].min(gain_max);
            }
            sum[0] = 0.0;
            sum[1] = 0.0;
            for m in lo..hi {
                sum[0] += work.e_origmapped[e][m];
                sum[1] += work.e_curr[e][m] * work.gain[e][m] * work.gain[e][m]
                    + work.s_m[e][m] * work.s_m[e][m]
                    + if delta != 0.0 && work.s_m[e][m] == 0.0 {
                        work.q_m[e][m] * work.q_m[e][m]
                    } else {
                        0.0
                    };
            }
            let mut gain_boost = sqrt_f32((FLT_EPSILON + sum[0]) / (FLT_EPSILON + sum[1]));
            gain_boost = gain_boost.min(1.5848932);
            for m in lo..hi {
                work.gain[e][m] *= gain_boost;
                work.q_m[e][m] *= gain_boost;
                work.s_m[e][m] *= gain_boost;
            }
        }
    }
}

/// 高频组装（14496-3 4.A.6.8）。
fn hf_assemble(cfg: &SbrCfg, d: &mut SbrData, work: &mut SbrWork) {
    const H_SMOOTH: [f32; 5] = [
        0.33333333333333,
        0.30150283239582,
        0.21816949906249,
        0.11516383427084,
        0.03183050093751,
    ];
    let h_sl: usize = if cfg.bs_smoothing_mode { 0 } else { 4 };
    let kx = cfg.kx[1] as usize;
    let m_max = cfg.m[1] as usize;
    let mut indexnoise = d.f_indexnoise;
    let mut indexsine = d.f_indexsine;
    let pos = d.ypos;
    if cfg.reset {
        for i in 0..h_sl {
            let dst = i + 2 * d.t_env[0] as usize;
            for m in 0..m_max {
                d.g_temp[dst][m] = work.gain[0][m];
                d.q_temp[dst][m] = work.q_m[0][m];
            }
        }
    } else if h_sl != 0 {
        for i in 0..4 {
            let dst = i + 2 * d.t_env[0] as usize;
            let src = i + 2 * d.t_env_num_env_old as usize;
            d.g_temp[dst] = d.g_temp[src];
            d.q_temp[dst] = d.q_temp[src];
        }
    }
    for e in 0..d.bs_num_env {
        for i in 2 * d.t_env[e] as usize..2 * d.t_env[e + 1] as usize {
            for m in 0..m_max {
                d.g_temp[h_sl + i][m] = work.gain[e][m];
                d.q_temp[h_sl + i][m] = work.q_m[e][m];
            }
        }
    }
    let e_a0 = d.e_a[0];
    let e_a1 = d.e_a[1];
    for e in 0..d.bs_num_env {
        for i in 2 * d.t_env[e] as usize..2 * d.t_env[e + 1] as usize {
            if h_sl != 0 && e as i32 != e_a0 && e as i32 != e_a1 {
                for m in 0..m_max {
                    let mut gf = 0.0f32;
                    let mut qf = 0.0f32;
                    for j in 0..=h_sl {
                        gf += d.g_temp[i + h_sl - j][m] * H_SMOOTH[j];
                        qf += d.q_temp[i + h_sl - j][m] * H_SMOOTH[j];
                    }
                    work.g_filt[m] = gf;
                    work.q_filt[m] = qf;
                }
            } else {
                work.g_filt[..m_max].copy_from_slice(&d.g_temp[i + h_sl][..m_max]);
                work.q_filt[..m_max].copy_from_slice(&d.q_temp[i][..m_max]);
            }
            for m in 0..m_max {
                let g = work.g_filt[m];
                let re = work.x_high[kx + m][i + ENV_ADJ][0] * g;
                let im = work.x_high[kx + m][i + ENV_ADJ][1] * g;
                d.y[pos][i][kx + m][0] = re;
                d.y[pos][i][kx + m][1] = im;
            }
            if e as i32 != e_a0 && e as i32 != e_a1 {
                let phi_sign = 1.0 - 2.0 * (kx as i32 & 1) as f32;
                let (phi0, phi1) = match indexsine & 3 {
                    0 => (1.0f32, 0.0f32),
                    1 => (0.0f32, phi_sign),
                    2 => (-1.0f32, 0.0f32),
                    _ => (0.0f32, -phi_sign),
                };
                let mut noise = indexnoise;
                let mut p1 = phi1;
                for m in 0..m_max {
                    let mut y0 = d.y[pos][i][kx + m][0];
                    let mut y1 = d.y[pos][i][kx + m][1];
                    noise = (noise + 1) & 0x1ff;
                    let s = work.s_m[e][m];
                    if s != 0.0 {
                        y0 += s * phi0;
                        y1 += s * p1;
                    } else {
                        y0 += work.q_filt[m] * NOISE_TABLE[noise as usize][0];
                        y1 += work.q_filt[m] * NOISE_TABLE[noise as usize][1];
                    }
                    d.y[pos][i][kx + m][0] = y0;
                    d.y[pos][i][kx + m][1] = y1;
                    p1 = -p1;
                }
            } else {
                let idx = (indexsine & 1) as usize;
                let a = 1 - ((indexsine as i32 + (kx as i32 & 1)) & 2);
                let b = (a ^ -(idx as i32)) + idx as i32;
                let mut m = 0usize;
                while m + 1 < m_max {
                    d.y[pos][i][kx + m][idx] += work.s_m[e][m] * a as f32;
                    d.y[pos][i][kx + m + 1][idx] += work.s_m[e][m + 1] * b as f32;
                    m += 2;
                }
                if m_max & 1 != 0 {
                    d.y[pos][i][kx + m][idx] += work.s_m[e][m] * a as f32;
                }
            }
            indexnoise = (indexnoise + m_max as u32) & 0x1ff;
            indexsine = (indexsine + 1) & 3;
        }
    }
    d.f_indexnoise = indexnoise;
    d.f_indexsine = indexsine;
}

/// 合成前拼图（14496-3 4.A.6.9）：X[0/1][38][64]。
fn x_gen(cfg: &SbrCfg, d: &SbrData, x: &mut [[[f32; 64]; 38]; 2], x_low: &[[[f32; 2]; 40]; 32]) {
    const I_F: usize = 32;
    let i_temp = (2 * d.t_env_num_env_old as i32 - I_F as i32).max(0) as usize;
    for part in x.iter_mut() {
        for row in part.iter_mut() {
            *row = [0.0; 64];
        }
    }
    let pos = d.ypos;
    let kx0 = cfg.kx[0] as usize;
    let kx1 = cfg.kx[1] as usize;
    let m0 = cfg.m[0] as usize;
    let m1 = cfg.m[1] as usize;
    for k in 0..kx0.min(32) {
        for i in 0..i_temp {
            x[0][i][k] = x_low[k][i + ENV_ADJ][0];
            x[1][i][k] = x_low[k][i + ENV_ADJ][1];
        }
    }
    for k in kx0..(kx0 + m0).min(64) {
        for i in 0..i_temp {
            x[0][i][k] = d.y[1 - pos][i + I_F][k][0];
            x[1][i][k] = d.y[1 - pos][i + I_F][k][1];
        }
    }
    for k in 0..kx1.min(32) {
        for i in i_temp..38 {
            x[0][i][k] = x_low[k][i + ENV_ADJ][0];
            x[1][i][k] = x_low[k][i + ENV_ADJ][1];
        }
    }
    for k in kx1..(kx1 + m1).min(64) {
        for i in i_temp..I_F {
            x[0][i][k] = d.y[pos][i][k][0];
            x[1][i][k] = d.y[pos][i][k][1];
        }
    }
}
