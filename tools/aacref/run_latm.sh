#!/usr/bin/env bash
# LATM/LOAS 门禁（09 C-48）：同一段音频的两种封装，本仓走**统一入口**解，与 ffmpeg 对拍。
#
# 判据沿用 09 C-30 第 7 项第 2 目：逐采样 |Δ| ≤ 1e-5 且整段 SNR ≥ 110 dB。
# 同时跑 ADTS 一路作为回归——容器判定改了，ADTS 口径不许动。
#
# 用法：tools/aacref/run_latm.sh
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

cargo build -q -p audiodec --example aacdump
dump="$ROOT/target/debug/examples/aacdump"

fail=0
# 采样率 / 声道 / 码率 / 标签
while IFS=' ' read -r rate ch kbps tag; do
    [ -n "${tag:-}" ] || continue
    src="sine=frequency=440:sample_rate=${rate}:duration=1"
    ffmpeg -nostdin -v error -y -f lavfi -i "$src" -ac "$ch" -c:a aac -b:a "${kbps}k" -f latm "$tmp/$tag.latm"
    ffmpeg -nostdin -v error -y -f lavfi -i "$src" -ac "$ch" -c:a aac -b:a "${kbps}k" -f adts "$tmp/$tag.aac"

    for ext in latm aac; do
        ffmpeg -nostdin -v error -y -i "$tmp/$tag.$ext" -f f32le -acodec pcm_f32le "$tmp/$tag.$ext.ref.f32"
        "$dump" "$tmp/$tag.$ext" > "$tmp/$tag.$ext.ours.f32" 2>/dev/null
        python3 tools/aacref/compare_pcm.py \
            "$tmp/$tag.$ext.ref.f32" "$tmp/$tag.$ext.ours.f32" "$ch" "$tag.$ext" || fail=1
    done
done <<'CASES'
44100 2 128 s44_2ch_128k
48000 1 64 s48_1ch_64k
22050 2 96 s22_2ch_96k
CASES

if [ "$fail" -ne 0 ]; then
    echo "结果：LATM 口径不一致（C-48）"
    exit 1
fi
echo "结果：LATM/LOAS 与 ADTS 两路全部满足 C-30 判据（C-48）"
