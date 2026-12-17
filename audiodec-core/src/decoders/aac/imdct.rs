//! IMDCT（长窗 2048 点、短窗 256 点）。
//!
//! AAC 的逆变换是 MDCT-IV：`y[n] = Σ_{k<M} X[k]·cos((π/M)(k+1/2)(n+1/2+M/2))`，`n < 2M`。
//! 直接算要 `2M·M` 次乘加（长窗 200 万次），实时性不达标，所以按下式化成一次 `2M` 点复 FFT：
//!
//! 令 `φ_n = π(2n+M+1)/(2M)`，则 `y[n] = Re{ e^{iφ_n/2} · Σ_k X[k]·e^{iφ_n k} }`；
//! 再把 `e^{iφ_n k}` 拆成"网格项 × 预旋转"：`e^{iφ_n k} = e^{i2πnk/(2M)}·e^{iπ(M+1)k/(2M)}`，
//! 于是内层求和就是长度 `2M` 的 IDFT（只有前 `M` 个点非零）。
//!
//! 旋转因子全部来自 `cos_tab`（`cos(2πi/8192)`）查表：`sin(θ) = cos(θ - π/2)` 等价于下标前移 2048。

use super::cos_tab::{COS, COS_LEN};
use crate::error::DecodeError;

/// 长窗 IMDCT 输出长度（`2M`，`M = 1024`）。
pub const LONG_LEN: usize = 2048;
/// 短窗 IMDCT 输出长度（`2M`，`M = 128`）。
pub const SHORT_LEN: usize = 256;

/// 复 FFT（未归一化，核 `e^{-i2πnk/N}`），长度必须是 2 的幂。
#[allow(clippy::indexing_slicing)] // 下标都是 `mod COS_LEN` 的余数或位反转后的合法位置
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let bits = n.trailing_zeros();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if j > i {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let step = COS_LEN / len;
        let half = len / 2;
        for start in (0..n).step_by(len) {
            for k in 0..half {
                let idx = k * step;
                let wr = COS[idx];
                let wi = -COS[(idx + 3 * COS_LEN / 4) % COS_LEN];
                let a = start + k;
                let b = a + half;
                let br = re[b] * wr - im[b] * wi;
                let bi = re[b] * wi + im[b] * wr;
                re[b] = re[a] - br;
                im[b] = im[a] - bi;
                re[a] += br;
                im[a] += bi;
            }
        }
        len <<= 1;
    }
}

/// 未归一化 IDFT（核 `e^{+i2πnk/N}`），用共轭绕道复用 `fft`。
fn idft(re: &mut [f32], im: &mut [f32]) {
    for v in im.iter_mut() {
        *v = -*v;
    }
    fft(re, im);
    for v in im.iter_mut() {
        *v = -*v;
    }
}

/// `M` 点频谱 → `2M` 点时域（不含窗与叠加）。`M` 取 1024（长窗）或 128（短窗）。
#[allow(clippy::indexing_slicing)] // 长度由调用点固定，下标都由 `m`/`n` 推出且取过模
pub fn imdct(input: &[f32], out: &mut [f32]) -> Result<(), DecodeError> {
    let m = input.len();
    if out.len() != 2 * m || !m.is_power_of_two() || m > LONG_LEN / 2 {
        return Err(DecodeError::Internal);
    }
    let n = 2 * m;
    // 预旋转步长：ψ_k = 2πk(M+1)/(4M)
    let psi_step = (m + 1) * (COS_LEN / (4 * m));
    // 后旋转步长：φ_n/2 = 2π(2n+M+1)/(8M)
    let phi_step = COS_LEN / (8 * m);
    let quarter = 3 * COS_LEN / 4;

    let mut re = [0.0f32; LONG_LEN];
    let mut im = [0.0f32; LONG_LEN];
    for (k, &x) in input.iter().enumerate() {
        let idx = (k * psi_step) % COS_LEN;
        re[k] = x * COS[idx];
        im[k] = x * COS[(idx + quarter) % COS_LEN];
    }
    idft(&mut re[..n], &mut im[..n]);
    for (i, slot) in out.iter_mut().enumerate() {
        let idx = ((2 * i + m + 1) * phi_step) % COS_LEN;
        *slot = re[i] * COS[idx] - im[i] * COS[(idx + quarter) % COS_LEN];
    }
    Ok(())
}
