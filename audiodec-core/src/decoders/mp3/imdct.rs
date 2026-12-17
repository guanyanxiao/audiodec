//! Layer III 反 MDCT：36 点（长窗）、12 点（短窗）与符号翻转。

use super::granule::{BLOCK_SHORT, BLOCK_STOP};
use super::tables::{MDCT_WINDOW, TWID3, TWID9};

/// 9 点 DCT-III（`L3_dct3_9`）。
#[allow(clippy::indexing_slicing)]
fn dct3_9(y: &mut [f32; 9]) {
    let s0 = y[0];
    let s2 = y[2];
    let mut s4 = y[4];
    let s6 = y[6];
    let s8 = y[8];
    let t0 = s0 + s6 * 0.5;
    let s0 = s0 - s6;
    let t4 = (s4 + s2) * 0.939_692_6;
    let t2 = (s8 + s2) * 0.766_044_44;
    let s6 = (s4 - s8) * 0.173_648_18;
    s4 += s8 - s2;

    let s2 = s0 - s4 * 0.5;
    y[4] = s4 + s0;
    let s8 = t0 - t2 + s6;
    let s0 = t0 - t4 + t2;
    let s4 = t0 + t4 - s6;

    let mut s1 = y[1];
    let mut s3 = y[3];
    let mut s5 = y[5];
    let s7 = y[7];

    s3 *= 0.866_025_4;
    let t0 = (s5 + s1) * 0.984_807_7;
    let t4 = (s5 - s7) * 0.342_020_14;
    let t2 = (s1 + s7) * 0.642_787_61;
    s1 = (s1 - s5 - s7) * 0.866_025_4;

    s5 = t0 - s3 - t2;
    let s7 = t4 - s3 - t0;
    s3 = t4 + s3 - t2;

    y[0] = s4 - s7;
    y[1] = s2 + s1;
    y[2] = s0 - s3;
    y[3] = s8 + s5;
    y[5] = s8 - s5;
    y[6] = s0 + s3;
    y[7] = s2 - s1;
    y[8] = s4 + s7;
}

/// 36 点反 MDCT（`L3_imdct36`）。
#[allow(clippy::indexing_slicing)]
fn imdct36(grbuf: &mut [f32], overlap: &mut [f32], window: &[f32; 18], nbands: usize) {
    for j in 0..nbands {
        let g = j * 18;
        let o = j * 9;
        let mut co = [0.0f32; 9];
        let mut si = [0.0f32; 9];
        co[0] = -grbuf.get(g).copied().unwrap_or(0.0);
        si[0] = grbuf.get(g + 17).copied().unwrap_or(0.0);
        for i in 0..4 {
            let a = grbuf.get(g + 4 * i + 1).copied().unwrap_or(0.0);
            let b = grbuf.get(g + 4 * i + 2).copied().unwrap_or(0.0);
            si[8 - 2 * i] = a - b;
            co[1 + 2 * i] = a + b;
            let c = grbuf.get(g + 4 * i + 4).copied().unwrap_or(0.0);
            let d = grbuf.get(g + 4 * i + 3).copied().unwrap_or(0.0);
            si[7 - 2 * i] = c - d;
            co[2 + 2 * i] = -(d + c);
        }
        dct3_9(&mut co);
        dct3_9(&mut si);

        si[1] = -si[1];
        si[3] = -si[3];
        si[5] = -si[5];
        si[7] = -si[7];

        for i in 0..9 {
            let ovl = overlap.get(o + i).copied().unwrap_or(0.0);
            let c = co.get(i).copied().unwrap_or(0.0);
            let s = si.get(i).copied().unwrap_or(0.0);
            let r0 = TWID9.get(i).copied().unwrap_or(0.0);
            let r1 = TWID9.get(9 + i).copied().unwrap_or(0.0);
            let w0 = window.get(i).copied().unwrap_or(0.0);
            let w1 = window.get(9 + i).copied().unwrap_or(0.0);
            let sum = c * r1 + s * r0;
            if let Some(d) = overlap.get_mut(o + i) {
                *d = c * r0 - s * r1;
            }
            if let Some(d) = grbuf.get_mut(g + i) {
                *d = ovl * w0 - sum * w1;
            }
            if let Some(d) = grbuf.get_mut(g + 17 - i) {
                *d = ovl * w1 + sum * w0;
            }
        }
    }
}

/// 3 点 IDCT（`L3_idct3`）。
fn idct3(x0: f32, x1: f32, x2: f32) -> [f32; 3] {
    let m1 = x1 * 0.866_025_4;
    let a1 = x0 - x2 * 0.5;
    [a1 + m1, x0 + x2, a1 - m1]
}

/// 12 点反 MDCT：返回（新 overlap 三值，6 个环内样点）。
#[allow(clippy::indexing_slicing)]
fn imdct12(x: &[f32], xo: usize, ov: [f32; 3]) -> ([f32; 3], [f32; 6]) {
    let g = |k: usize| x.get(xo + k).copied().unwrap_or(0.0);
    let mut co = idct3(-g(0), g(6) + g(3), g(12) + g(9));
    let mut si = idct3(g(15), g(12) - g(9), g(6) - g(3));
    si[1] = -si[1];
    let mut new_ov = [0.0f32; 3];
    let mut dst = [0.0f32; 6];
    for i in 0..3 {
        let ovl = ov[i];
        let sum = co[i] * TWID3[3 + i] + si[i] * TWID3[i];
        new_ov[i] = co[i] * TWID3[i] - si[i] * TWID3[3 + i];
        dst[i] = ovl * TWID3[2 - i] - sum * TWID3[5 - i];
        dst[5 - i] = ovl * TWID3[5 - i] + sum * TWID3[2 - i];
    }
    let _ = &mut co;
    (new_ov, dst)
}

/// 短块反 MDCT（`L3_imdct_short`）。
#[allow(clippy::indexing_slicing, clippy::needless_range_loop)]
fn imdct_short(grbuf: &mut [f32], overlap: &mut [f32], nbands: usize) {
    for j in 0..nbands {
        let g = j * 18;
        let o = j * 9;
        let mut tmp = [0.0f32; 18];
        for k in 0..18 {
            tmp[k] = grbuf.get(g + k).copied().unwrap_or(0.0);
        }
        for k in 0..6 {
            let v = overlap.get(o + k).copied().unwrap_or(0.0);
            if let Some(d) = grbuf.get_mut(g + k) {
                *d = v;
            }
        }
        let mut ov6 = [0.0f32; 3];
        for k in 0..3 {
            ov6[k] = overlap.get(o + 6 + k).copied().unwrap_or(0.0);
        }
        // 第 1 窗 → grbuf[6..12]
        let (nv, d) = imdct12(&tmp, 0, ov6);
        ov6 = nv;
        for k in 0..6 {
            if let Some(s) = grbuf.get_mut(g + 6 + k) {
                *s = d[k];
            }
        }
        // 第 2 窗 → grbuf[12..18]
        let (nv, d) = imdct12(&tmp, 1, ov6);
        ov6 = nv;
        for k in 0..6 {
            if let Some(s) = grbuf.get_mut(g + 12 + k) {
                *s = d[k];
            }
        }
        // 第 3 窗 → overlap[0..6]（目标与 overlap 同位，先写 overlap 再写 dst）
        let (nv, d) = imdct12(&tmp, 2, ov6);
        ov6 = nv;
        for k in 0..3 {
            if let Some(s) = overlap.get_mut(o + 6 + k) {
                *s = ov6[k];
            }
        }
        for k in 0..6 {
            if let Some(s) = overlap.get_mut(o + k) {
                *s = d[k];
            }
        }
    }
}

/// 奇带宽符号翻转（`L3_change_sign`）。
#[allow(clippy::indexing_slicing)]
pub(crate) fn change_sign(grbuf: &mut [f32]) {
    for b in 0..16 {
        let g = 18 + b * 36;
        for i in 1..18 {
            if i % 2 == 1 {
                if let Some(v) = grbuf.get_mut(g + i) {
                    *v = -*v;
                }
            }
        }
    }
}

/// 一个 granule 通道的反 MDCT（`L3_imdct_gr`）。
#[allow(clippy::indexing_slicing)]
pub(crate) fn imdct_granule(
    grbuf: &mut [f32],
    overlap: &mut [f32],
    block_type: u8,
    n_long_bands: usize,
) {
    if n_long_bands > 0 {
        imdct36(grbuf, overlap, &MDCT_WINDOW[0], n_long_bands);
    }
    let rest = 32usize.saturating_sub(n_long_bands);
    let g_off = 18 * n_long_bands;
    let o_off = 9 * n_long_bands;
    if block_type == BLOCK_SHORT {
        if let (Some(g), Some(o)) = (grbuf.get_mut(g_off..), overlap.get_mut(o_off..)) {
            imdct_short(g, o, rest);
        }
    } else {
        let w = if block_type == BLOCK_STOP { 1 } else { 0 };
        if let (Some(g), Some(o)) = (grbuf.get_mut(g_off..), overlap.get_mut(o_off..)) {
            imdct36(g, o, &MDCT_WINDOW[w], rest);
        }
    }
}
