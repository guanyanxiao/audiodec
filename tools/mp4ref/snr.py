#!/usr/bin/env python3
"""两路 32 bit 整数 PCM 的 SNR / 最大差（09 C-50 第 4 项门禁用）。

用法：snr.py <本库 pcm> <参考 pcm> [--channels N] [--offset N]
             [--min-snr dB] [--max-diff x]

`--offset` 是"参考相对本库"的帧偏移：正数表示参考向后错 N 帧（用来复现"少裁 priming"的错）。
不给阈值只打印数字。
"""
import argparse
import array
import math
import sys


def read_s32(path):
    a = array.array("i")
    with open(path, "rb") as f:
        a.frombytes(f.read())
    if sys.byteorder == "big":
        a.byteswap()
    return a


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("ours")
    ap.add_argument("reference")
    ap.add_argument("--channels", type=int, default=2)
    ap.add_argument("--offset", type=int, default=0)
    ap.add_argument("--min-snr", type=float)
    ap.add_argument("--max-diff", type=float)
    args = ap.parse_args()

    a = read_s32(args.ours)
    b = read_s32(args.reference)
    ch = args.channels
    shift = args.offset * ch
    if shift >= len(b):
        print(f"FAIL 偏移 {args.offset} 帧超出参考长度")
        return 2
    n = min(len(a), len(b) - shift)
    n -= n % ch
    if n <= 0:
        print("FAIL 没有可比重叠区")
        return 2
    sig = 0.0
    err = 0.0
    peak = 0
    for i in range(n):
        x = a[i]
        y = b[i + shift]
        sig += float(x) * x
        d = x - y
        err += float(d) * d
        peak = max(peak, abs(d))
    snr = math.inf if err == 0.0 else 10.0 * math.log10(sig / err)
    maxdiff = peak / 2147483648.0
    print(
        f"frames ours={len(a) // ch} ref={len(b) // ch} overlap={n // ch} "
        f"offset={args.offset} SNR={snr:.2f} dB maxdiff={maxdiff:.3e}"
    )
    bad = []
    if args.min_snr is not None and not snr >= args.min_snr:
        bad.append(f"SNR {snr:.2f} < {args.min_snr}")
    if args.max_diff is not None and not maxdiff <= args.max_diff:
        bad.append(f"maxdiff {maxdiff:.3e} > {args.max_diff}")
    if bad:
        print("FAIL " + "；".join(bad))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
