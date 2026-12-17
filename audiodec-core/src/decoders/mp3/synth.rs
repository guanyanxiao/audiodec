//! Layer III 多相合成滤波（32 点 DCT-II + 512 抽头窗累加）。
//!
//! 结构与窗表对齐参考实现：`lins` 是 15 段历史 + 每段 64 值的滑动工作区，
//! 所以所有访问都按 `isize` 偏移做，负数偏移落到上一段历史里。

use super::tables::{SEC, WIN};

/// `lins` 工作区长度：15×64 历史 + 32×64 前瞻。
pub(crate) const LINS_LEN: usize = 15 * 64 + 64 * 32;

#[allow(clippy::indexing_slicing, clippy::cast_possible_wrap)]
fn at(buf: &[f32], i: isize) -> f32 {
    if i < 0 {
        return 0.0;
    }
    buf.get(i as usize).copied().unwrap_or(0.0)
}

#[allow(clippy::indexing_slicing, clippy::cast_possible_wrap)]
fn put(buf: &mut [f32], i: isize, v: f32) {
    if i < 0 {
        return;
    }
    if let Some(d) = buf.get_mut(i as usize) {
        *d = v;
    }
}

/// 32 点 DCT-II（`mp3d_DCT_II` 标量路径）。
#[allow(clippy::indexing_slicing)]
pub(crate) fn dct_ii(grbuf: &mut [f32], n: usize) {
    for k in 0..n {
        let mut t = [[0.0f32; 8]; 4];
        for i in 0..8 {
            let x0 = grbuf.get(k + i * 18).copied().unwrap_or(0.0);
            let x1 = grbuf.get(k + (15 - i) * 18).copied().unwrap_or(0.0);
            let x2 = grbuf.get(k + (16 + i) * 18).copied().unwrap_or(0.0);
            let x3 = grbuf.get(k + (31 - i) * 18).copied().unwrap_or(0.0);
            let t0 = x0 + x3;
            let t1 = x1 + x2;
            let t2 = (x1 - x2) * SEC.get(3 * i).copied().unwrap_or(0.0);
            let t3 = (x0 - x3) * SEC.get(3 * i + 1).copied().unwrap_or(0.0);
            let c = SEC.get(3 * i + 2).copied().unwrap_or(0.0);
            t[0][i] = t0 + t1;
            t[1][i] = (t0 - t1) * c;
            t[2][i] = t3 + t2;
            t[3][i] = (t3 - t2) * c;
        }

        for row in t.iter_mut() {
            let (mut x0, mut x1, mut x2, mut x3) = (row[0], row[1], row[2], row[3]);
            let (mut x4, mut x5, mut x6, mut x7) = (row[4], row[5], row[6], row[7]);
            let mut xt = x0 - x7;
            x0 += x7;
            x7 = x1 - x6;
            x1 += x6;
            x6 = x2 - x5;
            x2 += x5;
            x5 = x3 - x4;
            x3 += x4;
            x4 = x0 - x3;
            x0 += x3;
            x3 = x1 - x2;
            x1 += x2;
            row[0] = x0 + x1;
            row[4] = (x0 - x1) * 0.707_106_77;
            x5 += x6;
            x6 = (x6 + x7) * 0.707_106_77;
            x7 += xt;
            x3 = (x3 + x4) * 0.707_106_77;
            x5 -= x7 * 0.198_912_37;
            x7 += x5 * 0.382_683_43;
            x5 -= x7 * 0.198_912_37;
            x0 = xt - x6;
            xt += x6;
            row[1] = (xt + x7) * 0.509_795_6;
            row[2] = (x4 + x3) * 0.541_196_1;
            row[3] = (x0 - x5) * 0.601_344_9;
            row[5] = (x0 + x5) * 0.899_976_2;
            row[6] = (x4 - x3) * 1.306_563;
            row[7] = (xt - x7) * 2.562_915_6;
        }

        let mut off = k;
        for i in 0..7 {
            let s = t[3][i] + t[3][i + 1];
            if let Some(d) = grbuf.get_mut(off) {
                *d = t[0][i];
            }
            if let Some(d) = grbuf.get_mut(off + 18) {
                *d = t[2][i] + s;
            }
            if let Some(d) = grbuf.get_mut(off + 36) {
                *d = t[1][i] + t[1][i + 1];
            }
            if let Some(d) = grbuf.get_mut(off + 54) {
                *d = t[2][i + 1] + s;
            }
            off += 4 * 18;
        }
        if let Some(d) = grbuf.get_mut(off) {
            *d = t[0][7];
        }
        if let Some(d) = grbuf.get_mut(off + 18) {
            *d = t[2][7] + t[3][7];
        }
        if let Some(d) = grbuf.get_mut(off + 36) {
            *d = t[1][7];
        }
        if let Some(d) = grbuf.get_mut(off + 54) {
            *d = t[3][7];
        }
    }
}

const SCALE: f32 = 1.0 / 32768.0;

/// 首尾两列的定长累加（`mp3d_synth_pair`）。
#[allow(clippy::indexing_slicing, clippy::cast_possible_wrap)]
fn synth_pair(pcm: &mut [f32], base: usize, nch: usize, lins: &[f32], zb: isize) {
    let g = |k: isize| at(lins, zb + k);
    let mut a = (g(14 * 64) - g(0)) * 29.0;
    a += (g(64) + g(13 * 64)) * 213.0;
    a += (g(12 * 64) - g(2 * 64)) * 459.0;
    a += (g(3 * 64) + g(11 * 64)) * 2037.0;
    a += (g(10 * 64) - g(4 * 64)) * 5153.0;
    a += (g(5 * 64) + g(9 * 64)) * 6574.0;
    a += (g(8 * 64) - g(6 * 64)) * 37489.0;
    a += g(7 * 64) * 75038.0;
    if let Some(d) = pcm.get_mut(base) {
        *d = a * SCALE;
    }

    let zb = zb + 2;
    let g = |k: isize| at(lins, zb + k);
    let mut a = g(14 * 64) * 104.0;
    a += g(12 * 64) * 1567.0;
    a += g(10 * 64) * 9727.0;
    a += g(8 * 64) * 64019.0;
    a += g(6 * 64) * (-9975.0);
    a += g(4 * 64) * (-45.0);
    a += g(2 * 64) * 146.0;
    a += g(0) * (-5.0);
    if let Some(d) = pcm.get_mut(base + 16 * nch) {
        *d = a * SCALE;
    }
}

/// 一个 32 点子带块（`mp3d_synth`）。
#[allow(
    clippy::indexing_slicing,
    clippy::cast_possible_wrap,
    clippy::too_many_lines
)]
fn synth(xl: &[f32], pcm: &mut [f32], pcm_base: usize, nch: usize, lins: &mut [f32], lbase: isize) {
    let xr_off = 576 * (nch - 1);
    let zbase = lbase + 15 * 64;
    let dstr = pcm_base + (nch - 1);
    let dstl = pcm_base;

    put(
        lins,
        zbase + 4 * 15,
        xl.get(18 * 16).copied().unwrap_or(0.0),
    );
    put(
        lins,
        zbase + 4 * 15 + 1,
        xl.get(xr_off + 18 * 16).copied().unwrap_or(0.0),
    );
    put(lins, zbase + 4 * 15 + 2, xl.first().copied().unwrap_or(0.0));
    put(
        lins,
        zbase + 4 * 15 + 3,
        xl.get(xr_off).copied().unwrap_or(0.0),
    );

    put(
        lins,
        zbase + 4 * 31,
        xl.get(1 + 18 * 16).copied().unwrap_or(0.0),
    );
    put(
        lins,
        zbase + 4 * 31 + 1,
        xl.get(xr_off + 1 + 18 * 16).copied().unwrap_or(0.0),
    );
    put(lins, zbase + 4 * 31 + 2, xl.get(1).copied().unwrap_or(0.0));
    put(
        lins,
        zbase + 4 * 31 + 3,
        xl.get(xr_off + 1).copied().unwrap_or(0.0),
    );

    synth_pair(pcm, dstr, nch, lins, lbase + 4 * 15 + 1);
    synth_pair(pcm, dstr + 32 * nch, nch, lins, lbase + 4 * 15 + 64 + 1);
    synth_pair(pcm, dstl, nch, lins, lbase + 4 * 15);
    synth_pair(pcm, dstl + 32 * nch, nch, lins, lbase + 4 * 15 + 64);

    for i in (0..=14).rev() {
        let base = 4 * i as isize;
        put(
            lins,
            zbase + base,
            xl.get(18 * (31 - i)).copied().unwrap_or(0.0),
        );
        put(
            lins,
            zbase + base + 1,
            xl.get(xr_off + 18 * (31 - i)).copied().unwrap_or(0.0),
        );
        put(
            lins,
            zbase + base + 2,
            xl.get(1 + 18 * (31 - i)).copied().unwrap_or(0.0),
        );
        put(
            lins,
            zbase + base + 3,
            xl.get(xr_off + 1 + 18 * (31 - i)).copied().unwrap_or(0.0),
        );

        put(
            lins,
            zbase + base + 64,
            xl.get(1 + 18 * (1 + i)).copied().unwrap_or(0.0),
        );
        put(
            lins,
            zbase + base + 64 + 1,
            xl.get(xr_off + 1 + 18 * (1 + i)).copied().unwrap_or(0.0),
        );
        put(
            lins,
            zbase + base - 64 + 2,
            xl.get(18 * (1 + i)).copied().unwrap_or(0.0),
        );
        put(
            lins,
            zbase + base - 64 + 3,
            xl.get(xr_off + 18 * (1 + i)).copied().unwrap_or(0.0),
        );

        let mut a = [0.0f32; 4];
        let mut b = [0.0f32; 4];
        for k in 0..8i32 {
            let wi = (14 - i) * 16 + (k as usize) * 2;
            let w0 = WIN.get(wi).copied().unwrap_or(0.0);
            let w1 = WIN.get(wi + 1).copied().unwrap_or(0.0);
            let vz_off = zbase + base - 64 * k as isize;
            let vy_off = zbase + base - 64 * (15 - k) as isize;
            for j in 0..4isize {
                let vz = at(lins, vz_off + j);
                let vy = at(lins, vy_off + j);
                let jj = j as usize;
                match k {
                    0 => {
                        b[jj] = vz * w1 + vy * w0;
                        a[jj] = vz * w0 - vy * w1;
                    }
                    2 | 4 | 6 => {
                        b[jj] += vz * w1 + vy * w0;
                        a[jj] += vz * w0 - vy * w1;
                    }
                    _ => {
                        b[jj] += vz * w1 + vy * w0;
                        a[jj] += vy * w1 - vz * w0;
                    }
                }
            }
        }

        let w15 = (15 - i) * nch;
        let w17 = (17 + i) * nch;
        let w47 = (47 - i) * nch;
        let w49 = (49 + i) * nch;
        if let Some(d) = pcm.get_mut(dstr + w15) {
            *d = a[1] * SCALE;
        }
        if let Some(d) = pcm.get_mut(dstr + w17) {
            *d = b[1] * SCALE;
        }
        if let Some(d) = pcm.get_mut(dstl + w15) {
            *d = a[0] * SCALE;
        }
        if let Some(d) = pcm.get_mut(dstl + w17) {
            *d = b[0] * SCALE;
        }
        if let Some(d) = pcm.get_mut(dstr + w47) {
            *d = a[3] * SCALE;
        }
        if let Some(d) = pcm.get_mut(dstr + w49) {
            *d = b[3] * SCALE;
        }
        if let Some(d) = pcm.get_mut(dstl + w47) {
            *d = a[2] * SCALE;
        }
        if let Some(d) = pcm.get_mut(dstl + w49) {
            *d = b[2] * SCALE;
        }
    }
}

/// 一个 granule 的合成（`mp3d_synth_granule`）。
#[allow(clippy::indexing_slicing, clippy::cast_possible_wrap)]
pub(crate) fn synth_granule(
    qmf: &mut [f32],
    grbuf: &mut [f32],
    nbands: usize,
    nch: usize,
    pcm: &mut [f32],
    lins: &mut [f32],
) {
    for ch in 0..nch {
        let off = ch * 576;
        if let Some(g) = grbuf.get_mut(off..off + 576) {
            dct_ii(g, nbands);
        }
    }

    for (i, v) in qmf.iter().take(15 * 64).enumerate() {
        if let Some(d) = lins.get_mut(i) {
            *d = *v;
        }
    }
    for i in 0..64 * nbands {
        if let Some(d) = lins.get_mut(15 * 64 + i) {
            *d = 0.0;
        }
    }

    let mut b = 0usize;
    while b < nbands {
        let g = grbuf.get(b..).unwrap_or(&[]);
        synth(g, pcm, 32 * nch * b, nch, lins, (b * 64) as isize);
        b += 2;
    }

    if nch == 1 {
        let mut i = 0usize;
        while i < 15 * 64 {
            let v = lins.get(nbands * 64 + i).copied().unwrap_or(0.0);
            if let Some(d) = qmf.get_mut(i) {
                *d = v;
            }
            i += 2;
        }
    } else {
        for i in 0..15 * 64 {
            let v = lins.get(nbands * 64 + i).copied().unwrap_or(0.0);
            if let Some(d) = qmf.get_mut(i) {
                *d = v;
            }
        }
    }
}
