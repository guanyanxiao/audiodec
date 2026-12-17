#!/usr/bin/env python3
"""按 09 C-30 第 7 项判据比较两份交错 f32 PCM。

用法：compare_pcm.py <参考.f32> <本仓.f32> <声道数> [标签]
判据：逐采样 |Δ| ≤ 1e-5 且整段 SNR ≥ 110 dB（09 C-30 第 7 项第 2 目）。
参考侧首帧可能与次帧重复（解码器预热），脚本在 0..2 帧内自动找最佳对齐并打印所用偏移。
"""
import struct
import sys

MAX_ABS = 1e-5
MIN_SNR = 110.0
FRAME = 1024


def read_pcm(path, nch):
    raw = open(path, "rb").read()
    n = len(raw) // 4
    vals = struct.unpack_from("<%df" % n, raw, 0)
    frames = n // (FRAME * nch)
    return vals, frames


def compare(ref, ours, nch, offset, frames):
    stride = FRAME * nch
    tot_sig = 0.0
    tot_err = 0.0
    worst = 0.0
    worst_at = (0, 0)
    for k in range(frames):
        j = k + offset
        if j >= len(ref):
            break
        for i in range(FRAME * nch):
            a = ours[k * stride + i]
            b = ref[j * stride + i]
            d = a - b
            tot_sig += b * b
            tot_err += d * d
            if abs(d) > worst:
                worst = abs(d)
                worst_at = (k, i // nch)
    snr = 99.0 if tot_err == 0 else 10.0 * __import__("math").log10(tot_sig / tot_err)
    return snr, worst, worst_at


def main():
    if len(sys.argv) < 4:
        print("用法：compare_pcm.py <参考.f32> <本仓.f32> <声道数> [标签]", file=sys.stderr)
        return 2
    ref_path, ours_path, nch = sys.argv[1], sys.argv[2], int(sys.argv[3])
    label = sys.argv[4] if len(sys.argv) > 4 else ours_path
    ref, ref_frames = read_pcm(ref_path, nch)
    ours, our_frames = read_pcm(ours_path, nch)
    if ref_frames == 0 or our_frames == 0:
        print("FAIL %s：空 PCM" % label)
        return 1
    frames = min(our_frames, ref_frames)
    best = None
    for offset in (0, 1, 2):
        if ref_frames - offset < frames:
            continue
        snr, worst, at = compare(ref, ours, nch, offset, frames)
        if best is None or snr > best[0]:
            best = (snr, worst, at, offset)
    snr, worst, at, offset = best
    ok = worst <= MAX_ABS and snr >= MIN_SNR
    print(
        "%s %-28s 帧=%d 偏移=%d SNR=%.2f dB 最大绝对差=%.3e (帧%d 采样%d) 判据[|Δ|≤%g, SNR≥%g]"
        % ("PASS" if ok else "FAIL", label, frames, offset, snr, worst, at[0], at[1], MAX_ABS, MIN_SNR)
    )
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
