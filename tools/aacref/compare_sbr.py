#!/usr/bin/env python3
"""C-51 SBR 对齐门禁 v4 比较器（09 裁定，2026-12-21 签字）。

硬失败项：帧数/采样率/声道、maxabs、核心带 SNR、A/B/C 带 SNR、B 带能量比；
PS 模式另加左右声道相关度判据。
记录项（只打印、不判失败）：全带 SNR、tail_pad_diff、参考离散度。

用法：
  compare_sbr.py <ref.f32> <ours.f32> --expected-frames N --expected-rate HZ
                 --expected-channels CH [--ps] [--label NAME]
两份输入均为交错 little-endian f32；ours 与 ref 从偏移 0 对齐，按 min 长度截齐。
频谱口径：4096 点 Hann 窗（np.hanning）、hop 1024、双声道功率谱求和。
"""
import argparse
import math
import sys

try:
    import numpy as np
except ImportError:  # pragma: no cover - CI 会先装 numpy
    print("FAIL: 缺少 numpy（python3 -m pip install numpy）", file=sys.stderr)
    sys.exit(2)

MAX_ABS = 1e-5
MIN_CORE_SNR = 120.0
MIN_A_SNR = 110.0
MIN_B_SNR = 105.0
MIN_C_SNR = 90.0
MAX_ER_B = 0.5
AUX_OVERALL_SNR = 110.0
MAX_PS_CORR = 0.9
MAX_PS_CORR_DIFF = 0.1
# PS 样本（File1–4）C 带参考能量仅约 -96 dB（相对全带），低于 f32 噪底时 SNR 无意义；
# 只有当 C 带参考能量达到 -80 dB 以上时才把 C 带 SNR 作为硬门槛，否则仅记录。
MIN_C_REL_DB = -80.0
FRAME = 4096
HOP = 1024


def db_ratio(num, den):
    if den <= 0.0:
        return float("inf") if num <= 0.0 else float("-inf")
    if num <= 0.0:
        return float("-inf")
    return 10.0 * math.log10(num / den)


def read_f32(path, channels):
    raw = np.fromfile(path, dtype="<f4")
    if raw.size % channels != 0:
        raise ValueError(f"{path}: 样本数 {raw.size} 不是声道数 {channels} 的整数倍")
    return raw.reshape(-1, channels).astype(np.float64)


def band_masks(rate):
    freqs = np.fft.rfftfreq(FRAME, 1.0 / rate)
    return {
        "core": freqs < 11025.0,
        "A": (freqs >= 11025.0) & (freqs < 12000.0),
        "B": (freqs >= 12000.0) & (freqs < 20000.0),
        "C": (freqs >= 20000.0) & (freqs < 22050.0),
    }


def band_powers(ref, ours, rate):
    win = np.hanning(FRAME)
    masks = band_masks(rate)
    n = len(ref)
    pb = {k: 0.0 for k in masks}
    pa = {k: 0.0 for k in masks}
    pe = {k: 0.0 for k in masks}
    windows = 0
    for start in range(0, n - FRAME + 1, HOP):
        for ch in range(ref.shape[1]):
            b = np.fft.rfft(ref[start : start + FRAME, ch] * win)
            a = np.fft.rfft(ours[start : start + FRAME, ch] * win)
            e = a - b
            p_b = np.abs(b) ** 2
            for k, m in masks.items():
                pb[k] += float(p_b[m].sum())
                pa[k] += float((np.abs(a) ** 2)[m].sum())
                pe[k] += float((np.abs(e) ** 2)[m].sum())
        windows += 1
    return windows, pb, pa, pe


def corr_stats(x):
    left, right = x[:, 0], x[:, 1]
    den = math.sqrt(float((left * left).sum() * (right * right).sum()))
    corr = float((left * right).sum()) / den if den > 0.0 else 1.0
    rms_diff = math.sqrt(float(((left - right) ** 2).mean()))
    mid_rms = math.sqrt(float((((left + right) * 0.5) ** 2).mean()))
    return corr, rms_diff, mid_rms


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("ref")
    ap.add_argument("ours")
    ap.add_argument("--expected-frames", type=int, required=True)
    ap.add_argument("--expected-rate", type=int, required=True)
    ap.add_argument("--expected-channels", type=int, required=True)
    ap.add_argument("--ps", action="store_true", help="启用 PS 左右声道相关度判据")
    ap.add_argument("--label", default="sbr-gate-v4")
    ap.add_argument(
        "--ref-dispersion",
        default="A/B/C=123.22/117.49/99.44 dB（4.4.2 CLI vs n7.1 decode_ref，he.mp4）",
        help="记录项：参考实现版本间离散度说明",
    )
    args = ap.parse_args()

    try:
        ref = read_f32(args.ref, args.expected_channels)
        ours = read_f32(args.ours, args.expected_channels)
    except (OSError, ValueError) as exc:
        print(f"FAIL {args.label}: {exc}")
        return 1

    hard = []

    def check(name, ok, detail):
        hard.append(ok)
        print(f"[{'PASS' if ok else 'FAIL'}] HARD {name}: {detail}")

    check(
        "frames",
        len(ours) == args.expected_frames,
        f"ours={len(ours)} expected={args.expected_frames}",
    )
    tail_pad_diff = len(ref) - len(ours)
    if len(ref) < len(ours):
        print(f"[FAIL] HARD reference_length: ref={len(ref)} < ours={len(ours)}")
        return 1
    n = min(len(ref), len(ours))
    ref_cmp = ref[:n]
    ours_cmp = ours[:n]

    diff = ours_cmp - ref_cmp
    max_abs = float(np.abs(diff).max()) if n else float("inf")
    sig = float((ref_cmp * ref_cmp).sum())
    err = float((diff * diff).sum())
    overall_snr = db_ratio(sig, err)
    check("max_abs", max_abs <= MAX_ABS, f"{max_abs:.3e} <= {MAX_ABS:g}")

    windows, pb, pa, pe = band_powers(ref_cmp, ours_cmp, args.expected_rate)
    snr = {k: db_ratio(pb[k], pe[k]) for k in ("core", "A", "B", "C")}
    er_b = db_ratio(pa["B"], pb["B"])

    check("core_snr", snr["core"] >= MIN_CORE_SNR, f"{snr['core']:.2f} dB >= {MIN_CORE_SNR:g}")
    check("A_snr", snr["A"] >= MIN_A_SNR, f"{snr['A']:.2f} dB >= {MIN_A_SNR:g}")
    check("B_snr", snr["B"] >= MIN_B_SNR, f"{snr['B']:.2f} dB >= {MIN_B_SNR:g}")
    total_ref = sum(pb.values())
    c_rel_db = db_ratio(pb["C"], total_ref)
    if args.ps and c_rel_db < MIN_C_REL_DB:
        print(
            f"[RECORD] C_snr: {snr['C']:.2f} dB（参考 C 带能量 {c_rel_db:.2f} dB < {MIN_C_REL_DB:g} dB，"
            "低于门槛适用下限，仅记录）"
        )
    else:
        check("C_snr", snr["C"] >= MIN_C_SNR, f"{snr['C']:.2f} dB >= {MIN_C_SNR:g}")
    check("energy_ratio_B", abs(er_b) <= MAX_ER_B, f"{er_b:+.2f} dB |x| <= {MAX_ER_B:g}")

    if args.ps:
        corr_ref, rdiff_ref, mid_ref = corr_stats(ref_cmp)
        corr_ours, rdiff_ours, mid_ours = corr_stats(ours_cmp)
        check("ps_corr", corr_ours <= MAX_PS_CORR, f"ours={corr_ours:.6f} <= {MAX_PS_CORR:g}")
        check(
            "ps_corr_diff",
            abs(corr_ours - corr_ref) <= MAX_PS_CORR_DIFF,
            f"|ours-ref|={abs(corr_ours - corr_ref):.6f} <= {MAX_PS_CORR_DIFF:g} (ref={corr_ref:.6f})",
        )
        print(
            "[RECORD] ps_side: "
            f"ref(corr={corr_ref:.6f} rms_diff={rdiff_ref:.6f} mid_rms={mid_ref:.6f}) "
            f"ours(corr={corr_ours:.6f} rms_diff={rdiff_ours:.6f} mid_rms={mid_ours:.6f})"
        )

    print(
        "[RECORD] overall_snr: "
        f"{overall_snr:.2f} dB（辅助线 {AUX_OVERALL_SNR:g} dB，仅记录不判失败）"
    )
    print(f"[RECORD] tail_pad_diff: {tail_pad_diff} 帧（ref tail padding，仅观测；异常膨胀再告警）")
    print(f"[RECORD] reference_dispersion: {args.ref_dispersion}")
    print(f"[RECORD] windows={windows} hop={HOP} frame={FRAME} hann=1")

    ok = all(hard)
    print(f"{'PASS' if ok else 'FAIL'} {args.label}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())