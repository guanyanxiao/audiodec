//! Layer III 粒度组：侧信息、比例因子、霍夫曼、立体声、重排、抗混叠。
//!
//! 算术与分支对齐 ISO/IEC 11172-3 / 13818-3 参考结构（数值表见 `tables`）。

use super::bits::BitReader;
use super::frame::{FrameHeader, Version};
use super::tables::{
    AA, EXPFRAC, LINBITS, MOD, PAN, POW43, PREAMP, SCFC_DECODE, SCF_LONG, SCF_MIXED,
    SCF_PARTITIONS, SCF_SHORT, TAB32, TAB33, TABINDEX, TABS,
};

/// 起始块（长窗）。
/// 短块（18 样点窗）。
pub(crate) const BLOCK_SHORT: u8 = 2;
/// 终止块。
pub(crate) const BLOCK_STOP: u8 = 3;

/// 一个 granule 通道的侧信息。
#[derive(Debug, Clone, Copy)]
pub(crate) struct GrInfo {
    pub(crate) part_23_length: u16,
    pub(crate) big_values: u16,
    pub(crate) global_gain: u8,
    pub(crate) scalefac_compress: u16,
    pub(crate) sfbtab: &'static [u8],
    pub(crate) n_long_sfb: usize,
    pub(crate) n_short_sfb: usize,
    pub(crate) block_type: u8,
    pub(crate) mixed_block_flag: bool,
    pub(crate) region_count: [u8; 3],
    pub(crate) table_select: [u8; 3],
    pub(crate) preflag: bool,
    pub(crate) scalefac_scale: u8,
    pub(crate) count1_table: u8,
    pub(crate) scfsi: u8,
    pub(crate) subblock_gain: [u8; 3],
}

impl GrInfo {
    const fn zero() -> Self {
        Self {
            part_23_length: 0,
            big_values: 0,
            global_gain: 0,
            scalefac_compress: 0,
            sfbtab: &SCF_LONG[0],
            n_long_sfb: 22,
            n_short_sfb: 0,
            block_type: 0,
            mixed_block_flag: false,
            region_count: [0; 3],
            table_select: [0; 3],
            preflag: false,
            scalefac_scale: 0,
            count1_table: 0,
            scfsi: 0,
            subblock_gain: [0; 3],
        }
    }
}

/// 一帧侧信息（MPEG-1 最多 4 个 granule 通道）。
pub(crate) struct SideInfo {
    pub(crate) main_data_begin: usize,
    pub(crate) gr: [GrInfo; 4],
}

/// 读侧信息。
pub(crate) fn read_side_info(br: &mut BitReader<'_>, hdr: &FrameHeader) -> Result<SideInfo, ()> {
    let mono = hdr.channels() == 1;
    let mut gr_count = if mono { 1usize } else { 2 };
    let mpeg1 = hdr.version == Version::Mpeg1;
    let mut scfsi: u32 = 0;
    let main_data_begin: usize;
    if mpeg1 {
        gr_count *= 2;
        main_data_begin = br.peek(9) as usize;
        br.skip(9);
        scfsi = br.peek(7 + gr_count as u32);
        br.skip(7 + gr_count as u32);
    } else {
        let v = br.peek(8 + gr_count as u32);
        br.skip(8 + gr_count as u32);
        main_data_begin = (v >> gr_count) as usize;
    }

    let row = hdr.sfb_row;
    let mut grs = [GrInfo::zero(); 4];
    let mut part_23_sum: usize = 0;
    let mut idx = 0usize;
    loop {
        if mono {
            scfsi <<= 4;
        }
        let mut g = GrInfo::zero();
        g.part_23_length = br.peek(12) as u16;
        br.skip(12);
        part_23_sum += usize::from(g.part_23_length);
        g.big_values = br.peek(9) as u16;
        br.skip(9);
        if g.big_values > 288 {
            return Err(());
        }
        g.global_gain = br.peek(8) as u8;
        br.skip(8);
        let sc_bits = if mpeg1 { 4 } else { 9 };
        let sc = br.peek(sc_bits);
        br.skip(sc_bits);
        g.scalefac_compress = sc as u16;
        g.sfbtab = SCF_LONG.get(row).unwrap_or(&SCF_LONG[0]);
        g.n_long_sfb = 22;
        g.n_short_sfb = 0;
        if br.peek(1) == 1 {
            br.skip(1);
            g.block_type = br.peek(2) as u8;
            br.skip(2);
            if g.block_type == 0 {
                return Err(());
            }
            g.mixed_block_flag = br.peek(1) == 1;
            br.skip(1);
            g.region_count[0] = 7;
            g.region_count[1] = 255;
            if g.block_type == 2 {
                scfsi &= 0x0F0F;
                if !g.mixed_block_flag {
                    g.region_count[0] = 8;
                    g.sfbtab = SCF_SHORT.get(row).unwrap_or(&SCF_SHORT[0]);
                    g.n_long_sfb = 0;
                    g.n_short_sfb = 39;
                } else {
                    g.sfbtab = SCF_MIXED.get(row).unwrap_or(&SCF_MIXED[0]);
                    g.n_long_sfb = if mpeg1 { 8 } else { 6 };
                    g.n_short_sfb = 30;
                }
            }
            let mut tables = br.peek(10);
            br.skip(10);
            tables <<= 5;
            for gain in g.subblock_gain.iter_mut() {
                *gain = br.peek(3) as u8;
                br.skip(3);
            }
            g.table_select[0] = (tables >> 10) as u8;
            g.table_select[1] = ((tables >> 5) & 31) as u8;
            g.table_select[2] = (tables & 31) as u8;
        } else {
            br.skip(1);
            g.block_type = 0;
            g.mixed_block_flag = false;
            let tables = br.peek(15);
            br.skip(15);
            g.table_select[0] = (tables >> 10) as u8;
            g.table_select[1] = ((tables >> 5) & 31) as u8;
            g.table_select[2] = (tables & 31) as u8;
            g.region_count[0] = br.peek(4) as u8;
            br.skip(4);
            g.region_count[1] = br.peek(3) as u8;
            br.skip(3);
            g.region_count[2] = 255;
        }
        g.preflag = if mpeg1 {
            let p = br.peek(1) == 1;
            br.skip(1);
            p
        } else {
            g.scalefac_compress >= 500
        };
        g.scalefac_scale = br.peek(1) as u8;
        br.skip(1);
        g.count1_table = br.peek(1) as u8;
        br.skip(1);
        g.scfsi = ((scfsi >> 12) & 15) as u8;
        scfsi <<= 4;
        if let Some(slot) = grs.get_mut(idx) {
            *slot = g;
        }
        idx += 1;
        gr_count -= 1;
        if gr_count == 0 {
            break;
        }
    }

    if part_23_sum + br.pos() > br.limit() + main_data_begin * 8 {
        return Err(());
    }
    Ok(SideInfo {
        main_data_begin,
        gr: grs,
    })
}

/// 读比例因子；`ist_pos` 用 255 表示 -1。
pub(crate) fn read_scalefactors(
    scf: &mut [u8; 40],
    ist_pos: &mut [u8; 40],
    scf_size: &[u8; 4],
    scf_count: &[u8],
    br: &mut BitReader<'_>,
    mut scfsi: i32,
) {
    let mut off = 0usize;
    for i in 0..4 {
        let cnt = usize::from(scf_count.get(i).copied().unwrap_or(0));
        if cnt == 0 {
            break;
        }
        if scfsi & 8 != 0 {
            for k in 0..cnt {
                let v = ist_pos.get(off + k).copied().unwrap_or(0);
                if let Some(d) = scf.get_mut(off + k) {
                    *d = v;
                }
            }
        } else {
            let bits = u32::from(scf_size.get(i).copied().unwrap_or(0));
            if bits == 0 {
                for k in 0..cnt {
                    if let Some(d) = scf.get_mut(off + k) {
                        *d = 0;
                    }
                    if let Some(d) = ist_pos.get_mut(off + k) {
                        *d = 0;
                    }
                }
            } else {
                let max_scf: i32 = if scfsi < 0 { (1 << bits) - 1 } else { -1 };
                for k in 0..cnt {
                    let s = br.peek(bits);
                    br.skip(bits);
                    if let Some(d) = ist_pos.get_mut(off + k) {
                        *d = if s as i32 == max_scf { 255 } else { s as u8 };
                    }
                    if let Some(d) = scf.get_mut(off + k) {
                        *d = s as u8;
                    }
                }
            }
        }
        off += cnt;
        scfsi *= 2;
    }
    for k in 0..3 {
        if let Some(d) = scf.get_mut(off + k) {
            *d = 0;
        }
    }
}

/// `y * 2^(exp_q2/4)`。
pub(crate) fn ldexp_q2(mut y: f32, mut exp_q2: i32) -> f32 {
    loop {
        let e = exp_q2.min(30 * 4);
        let frac = EXPFRAC.get((e & 3) as usize).copied().unwrap_or(1.0);
        y *= frac * ((1u32 << 30) >> (e >> 2)) as f32;
        exp_q2 -= e;
        if exp_q2 <= 0 {
            return y;
        }
    }
}

/// `x^(4/3)`（`L3_pow_43`）。
#[allow(clippy::cast_precision_loss)]
pub(crate) fn pow_43(x: i32) -> f32 {
    if x < 129 {
        return POW43.get((16 + x) as usize).copied().unwrap_or(0.0);
    }
    let mut mult: f32 = 256.0;
    let mut x = x;
    if x < 1024 {
        mult = 16.0;
        x <<= 3;
    }
    let sign = (2 * x) & 64;
    let frac = ((x & 63) - sign) as f32 / ((x & !63) + sign) as f32;
    let idx = (x + sign) >> 6;
    POW43.get((16 + idx) as usize).copied().unwrap_or(0.0)
        * (1.0 + frac * (4.0 / 3.0 + frac * (2.0 / 9.0)))
        * mult
}

/// 解比例因子并算每带宽增益。
#[allow(clippy::indexing_slicing)]
pub(crate) fn decode_scalefactors(
    hdr: &FrameHeader,
    ch: usize,
    ist_pos: &mut [u8; 40],
    br: &mut BitReader<'_>,
    gr: &GrInfo,
    scf: &mut [f32; 40],
) {
    let kind = usize::from(gr.n_short_sfb != 0) + usize::from(gr.n_long_sfb == 0);
    let mut partition: &[u8] = SCF_PARTITIONS.get(kind).unwrap_or(&SCF_PARTITIONS[0]);
    let mut scf_size = [0u8; 4];
    let mut iscf = [0u8; 40];
    let scf_shift = u32::from(gr.scalefac_scale) + 1;
    let mut scfsi = i32::from(gr.scfsi);
    let mpeg1 = hdr.version == Version::Mpeg1;

    if mpeg1 {
        let part = usize::from(
            SCFC_DECODE
                .get(usize::from(gr.scalefac_compress))
                .copied()
                .unwrap_or(0),
        );
        scf_size[0] = (part >> 2) as u8;
        scf_size[1] = (part >> 2) as u8;
        scf_size[2] = (part & 3) as u8;
        scf_size[3] = (part & 3) as u8;
    } else {
        let ist = usize::from(hdr.i_stereo && ch == 1);
        let mut sfc = i32::from(gr.scalefac_compress) >> ist;
        let mut k = ist * 12;
        while sfc >= 0 && k + 4 <= MOD.len() {
            let mut modprod: i32 = 1;
            let mut i = 3i32;
            while i >= 0 {
                let m = i32::from(MOD.get(k + i as usize).copied().unwrap_or(1)).max(1);
                scf_size[i as usize] = ((sfc / modprod) % m) as u8;
                modprod *= m;
                i -= 1;
            }
            sfc -= modprod;
            k += 4;
        }
        partition = partition.get(k.min(24)..).unwrap_or(&[]);
        scfsi = -16;
    }

    read_scalefactors(&mut iscf, ist_pos, &scf_size, partition, br, scfsi);

    if gr.n_short_sfb != 0 {
        let sh = 3 - i32::try_from(scf_shift).unwrap_or(1);
        let mut i = 0usize;
        while i < gr.n_short_sfb {
            for w in 0..3 {
                let idx = gr.n_long_sfb + i + w;
                if idx < 40 {
                    let add = if sh >= 0 {
                        (gr.subblock_gain[w] as i32) << sh
                    } else {
                        (gr.subblock_gain[w] as i32) >> (-sh)
                    };
                    iscf[idx] = u8::try_from((i32::from(iscf[idx]) + add).max(0)).unwrap_or(0);
                }
            }
            i += 3;
        }
    } else if gr.preflag {
        for i in 0..10 {
            let idx = 11 + i;
            if idx < 40 {
                iscf[idx] = iscf[idx].saturating_add(PREAMP.get(i).copied().unwrap_or(0));
            }
        }
    }

    let gain_exp: i32 = i32::from(gr.global_gain) - 4 - 210 - if hdr.ms_stereo { 2 } else { 0 };
    let max_scfi: i32 = (255 - 4 - 210 + 3) & !3;
    let gain = ldexp_q2(
        ((1u32 << (max_scfi / 4)) as i32) as f32,
        max_scfi - gain_exp,
    );
    let n = (gr.n_long_sfb + gr.n_short_sfb).min(40);
    for i in 0..n {
        let v = iscf.get(i).copied().unwrap_or(0);
        let g = ldexp_q2(gain, i32::from(v) << scf_shift);
        if let Some(d) = scf.get_mut(i) {
            *d = g;
        }
    }
    for d in scf.iter_mut().skip(n) {
        *d = 0.0;
    }
}

/// 霍夫曼解码 + 反量化，写 576 个频域样点。
#[allow(clippy::indexing_slicing)]
pub(crate) fn huffman(
    dst: &mut [f32],
    br: &mut BitReader<'_>,
    gr: &GrInfo,
    scf: &[f32; 40],
    limit: usize,
) {
    let sfb_tab = gr.sfbtab;
    let mut dst_i = 0usize;
    let mut sfb_i = 0usize;
    let mut scf_i = 0usize;
    let mut big_val_cnt: i32 = i32::from(gr.big_values);
    let mut ireg = 0usize;
    let mut one: f32 = 0.0;

    'big: while big_val_cnt > 0 && br.pos() <= limit {
        let tab_num = usize::from(gr.table_select.get(ireg).copied().unwrap_or(0)) & 31;
        let mut left = i32::from(gr.region_count.get(ireg).copied().unwrap_or(0));
        ireg += 1;
        let base = i32::from(TABINDEX.get(tab_num).copied().unwrap_or(0));
        let linbits = u32::from(LINBITS.get(tab_num).copied().unwrap_or(0));
        loop {
            let w_sfb = i32::from(sfb_tab.get(sfb_i).copied().unwrap_or(0));
            sfb_i += 1;
            let np = w_sfb / 2;
            if np == 0 {
                break 'big;
            }
            let mut pairs = big_val_cnt.min(np);
            one = scf.get(scf_i).copied().unwrap_or(0.0);
            scf_i += 1;
            loop {
                let mut w = 5u32;
                let mut leaf = i32::from(
                    TABS.get((base + br.peek(w) as i32) as usize)
                        .copied()
                        .unwrap_or(0),
                );
                if br.pos() > limit {
                    break;
                }
                while leaf < 0 {
                    br.skip(w);
                    w = (leaf as u32) & 7;
                    let nx = br.peek(w) as i32 - (leaf >> 3);
                    leaf = i32::from(TABS.get((base + nx) as usize).copied().unwrap_or(0));
                }
                br.skip(((leaf as u32) >> 8) & 0xFFFF);
                let mut lf = leaf;
                for _ in 0..2 {
                    let lsb = lf & 0x0F;
                    let v = if lsb == 15 && linbits > 0 {
                        let ext = br.peek(linbits);
                        br.skip(linbits);
                        let neg = br.peek(1) == 1;
                        let total = 15 + ext as i32;
                        let p = pow_43(total);
                        if neg {
                            -p * one
                        } else {
                            p * one
                        }
                    } else {
                        let neg = br.peek(1) == 1;
                        let idx = if neg { lsb } else { 16 + lsb };
                        POW43.get(idx as usize).copied().unwrap_or(0.0) * one
                    };
                    if let Some(d) = dst.get_mut(dst_i) {
                        *d = v;
                    }
                    dst_i += 1;
                    if lsb != 0 {
                        br.skip(1);
                    }
                    lf >>= 4;
                }
                pairs -= 1;
                if pairs <= 0 {
                    break;
                }
            }
            big_val_cnt -= np;
            left -= 1;
            if big_val_cnt <= 0 || left < 0 {
                break;
            }
        }
    }

    // count1：四元组区
    let codebook: &[u8] = if gr.count1_table != 0 { &TAB33 } else { &TAB32 };
    let mut np: i32 = 1 - big_val_cnt;
    loop {
        let l0 = codebook.get(br.peek(4) as usize).copied().unwrap_or(0);
        let leaf = if l0 & 8 == 0 {
            let extra = u32::from(l0 & 3);
            let sh = 4 + extra;
            let idx = usize::from(l0 >> 3) + (br.peek(sh) & ((1u32 << extra) - 1)) as usize;
            codebook.get(idx).copied().unwrap_or(0)
        } else {
            l0
        };
        if leaf & 7 == 0 {
            break;
        }
        br.skip(u32::from(leaf & 7));
        if br.pos() > limit {
            break;
        }
        let mut stop = false;
        for g in 0..2 {
            np -= 1;
            if np == 0 {
                let w = i32::from(sfb_tab.get(sfb_i).copied().unwrap_or(0));
                sfb_i += 1;
                np = w / 2;
                if np == 0 {
                    stop = true;
                    break;
                }
                one = scf.get(scf_i).copied().unwrap_or(0.0);
                scf_i += 1;
            }
            for s in 0..2 {
                if leaf & (128u8 >> (g * 2 + s)) != 0 {
                    let v = if br.peek(1) == 1 { -one } else { one };
                    if let Some(d) = dst.get_mut(dst_i + g * 2 + s) {
                        *d = v;
                    }
                    br.skip(1);
                }
            }
        }
        dst_i += 4;
        if stop {
            break;
        }
    }
    br.seek(limit);
}

/// 中/侧立体声。
pub(crate) fn midside_stereo(l: &mut [f32], r: &mut [f32], n: usize) {
    for i in 0..n {
        let a = l.get(i).copied().unwrap_or(0.0);
        let b = r.get(i).copied().unwrap_or(0.0);
        if let Some(d) = l.get_mut(i) {
            *d = a + b;
        }
        if let Some(d) = r.get_mut(i) {
            *d = a - b;
        }
    }
}

fn intensity_band(left: &mut [f32], r: &mut [f32], n: usize, kl: f32, kr: f32) {
    for i in 0..n {
        let v = left.get(i).copied().unwrap_or(0.0);
        if let Some(d) = left.get_mut(i) {
            *d = v * kl;
        }
        if let Some(d) = r.get_mut(i) {
            *d = v * kr;
        }
    }
}

#[allow(clippy::indexing_slicing)]
fn stereo_top_band(right: &[f32], sfb: &[u8], nbands: usize) -> [i32; 3] {
    let mut max_band = [-1i32; 3];
    let mut off = 0usize;
    for i in 0..nbands {
        let w = usize::from(sfb.get(i).copied().unwrap_or(0));
        for k in (0..w).step_by(2) {
            let a = right.get(off + k).copied().unwrap_or(0.0);
            let b = right.get(off + k + 1).copied().unwrap_or(0.0);
            if a != 0.0 || b != 0.0 {
                max_band[i % 3] = i as i32;
                break;
            }
        }
        off += w;
    }
    max_band
}

#[allow(clippy::indexing_slicing, clippy::cast_sign_loss)]
#[allow(clippy::approx_constant)]
fn stereo_process(
    l: &mut [f32],
    r: &mut [f32],
    ist_pos: &[u8; 40],
    sfb: &[u8],
    hdr: &FrameHeader,
    max_band: [i32; 3],
    mpeg2_sh: u32,
) {
    let mpeg1 = hdr.version == Version::Mpeg1;
    let max_pos: u32 = if mpeg1 { 7 } else { 64 };
    let mut off = 0usize;
    let mut i = 0usize;
    while let Some(&w8) = sfb.get(i) {
        if w8 == 0 {
            break;
        }
        let w = usize::from(w8);
        let ipos = u32::from(ist_pos.get(i).copied().unwrap_or(255));
        let mb = max_band.get(i % 3).copied().unwrap_or(-1);
        if i as i32 > mb && ipos < max_pos {
            let s: f32 = if hdr.ms_stereo { 1.414_213_6 } else { 1.0 };
            let (kl, kr) = if mpeg1 {
                let k = (2 * ipos) as usize;
                (
                    PAN.get(k).copied().unwrap_or(0.5) * s,
                    PAN.get(k + 1).copied().unwrap_or(0.5) * s,
                )
            } else {
                let mut kl = 1.0f32;
                let mut kr = ldexp_q2(1.0, (((ipos + 1) >> 1) << mpeg2_sh) as i32) * s;
                if ipos & 1 != 0 {
                    kl = kr;
                    kr = 1.0 * s;
                }
                (kl, kr)
            };
            let (ls, rs) = (l.get_mut(off..off + w), r.get_mut(off..off + w));
            if let (Some(ls), Some(rs)) = (ls, rs) {
                intensity_band(ls, rs, w, kl, kr);
            }
        } else if hdr.ms_stereo {
            let (ls, rs) = (l.get_mut(off..off + w), r.get_mut(off..off + w));
            if let (Some(ls), Some(rs)) = (ls, rs) {
                midside_stereo(ls, rs, w);
            }
        }
        off += w;
        i += 1;
    }
}

/// 强度立体声。
#[allow(clippy::indexing_slicing, clippy::cast_sign_loss)]
pub(crate) fn intensity_stereo(
    hdr: &FrameHeader,
    l: &mut [f32],
    r: &mut [f32],
    ist_pos: &mut [u8; 40],
    gr0: &GrInfo,
    gr1_scalefac_compress: u32,
) {
    let n_sfb = (gr0.n_long_sfb + gr0.n_short_sfb).min(39);
    let max_blocks = if gr0.n_short_sfb != 0 { 3usize } else { 1 };
    let mut max_band = stereo_top_band(r, gr0.sfbtab, n_sfb);
    if gr0.n_long_sfb != 0 {
        let m = max_band[0].max(max_band[1]).max(max_band[2]);
        max_band = [m; 3];
    }
    for i in 0..max_blocks {
        let default_pos = if hdr.version == Version::Mpeg1 {
            3u8
        } else {
            0u8
        };
        let itop = n_sfb + i;
        let prev = itop.saturating_sub(max_blocks);
        let v = if max_band.get(i).copied().unwrap_or(-1) >= prev as i32 {
            default_pos
        } else {
            ist_pos.get(prev).copied().unwrap_or(0)
        };
        if let Some(d) = ist_pos.get_mut(itop) {
            *d = v;
        }
    }
    stereo_process(
        l,
        r,
        ist_pos,
        gr0.sfbtab,
        hdr,
        max_band,
        gr1_scalefac_compress & 1,
    );
}

/// 短块重排：目标区以 `n_long*18` 为起点。
pub(crate) fn reorder(dst: &mut [f32], scratch: &mut [f32], sfb: &[u8]) {
    let mut src = 0usize;
    let mut o = 0usize;
    let mut p = 0usize;
    loop {
        let len = usize::from(sfb.get(p).copied().unwrap_or(0));
        if len == 0 {
            break;
        }
        for i in 0..len {
            for w in 0..3 {
                let v = dst.get(src + w * len + i).copied().unwrap_or(0.0);
                if let Some(d) = scratch.get_mut(o) {
                    *d = v;
                }
                o += 1;
            }
        }
        src += 3 * len;
        p += 3;
    }
    for k in 0..o {
        let v = scratch.get(k).copied().unwrap_or(0.0);
        if let Some(d) = dst.get_mut(k) {
            *d = v;
        }
    }
}

/// 抗混叠。
pub(crate) fn antialias(grbuf: &mut [f32], nbands: usize) {
    for b in 0..nbands {
        let base = b * 18;
        for i in 0..8 {
            let u = grbuf.get(base + 18 + i).copied().unwrap_or(0.0);
            let d = grbuf.get(base + 17 - i).copied().unwrap_or(0.0);
            let c0 = AA
                .first()
                .and_then(|row| row.get(i))
                .copied()
                .unwrap_or(1.0);
            let c1 = AA.get(1).and_then(|row| row.get(i)).copied().unwrap_or(0.0);
            if let Some(s) = grbuf.get_mut(base + 18 + i) {
                *s = u * c0 - d * c1;
            }
            if let Some(s) = grbuf.get_mut(base + 17 - i) {
                *s = u * c1 + d * c0;
            }
        }
    }
}
