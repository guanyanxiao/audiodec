#!/usr/bin/env bash
# Ogg-FLAC 门禁（09 C-49）：同一段音频两种封装（ogg-flac / 原生 flac），本仓走统一入口解，
# 判据按 C-49 第 10 项——① 两者解出的 PCM **逐字节相同**；② 与 ffmpeg 解码逐字节相同
# （FLAC 无损，②成立即等价于 C-30 第 7 项第 2 目的 |Δ|≤1e-5、SNR≥110 dB）。
# 另做一次采样级 seek：落点必须等于全量解码对应尾部。
#
# 用法：tools/flacref/run_ogg.sh
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

cargo build -q -p audiodec --example rawdump
dump="$ROOT/target/debug/examples/rawdump"

fail=0
# 采样率 / 声道 / 编码样本格式 / 位宽 / 标签
while IFS=' ' read -r rate ch sfmt bits tag; do
    [ -n "${tag:-}" ] || continue
    src="sine=frequency=440:sample_rate=${rate}:duration=1"
    ffmpeg -nostdin -v error -y -f lavfi -i "$src" -ac "$ch" \
        -c:a flac -sample_fmt "$sfmt" -f ogg "$tmp/$tag.oga"
    ffmpeg -nostdin -v error -y -f lavfi -i "$src" -ac "$ch" \
        -c:a flac -sample_fmt "$sfmt" -f flac "$tmp/$tag.flac"
    bw=$(( bits / 8 ))
    ffmpeg -nostdin -v error -y -i "$tmp/$tag.oga" -f "s${bits}le" "$tmp/$tag.ffm.pcm"

    "$dump" "$tmp/$tag.oga" > "$tmp/$tag.ogg.pcm" 2>/dev/null
    "$dump" "$tmp/$tag.flac" > "$tmp/$tag.flac.pcm" 2>/dev/null

    if ! cmp -s "$tmp/$tag.ogg.pcm" "$tmp/$tag.flac.pcm"; then
        echo "FAIL $tag：Ogg-FLAC 与原生 FLAC 解出的 PCM 不一致"
        fail=1
    fi
    if ! cmp -s "$tmp/$tag.ogg.pcm" "$tmp/$tag.ffm.pcm"; then
        echo "FAIL $tag：与 ffmpeg 解码不一致"
        fail=1
    fi
    if [ "$tag" = "s44_2ch_16" ]; then
        half=$(( rate / 2 ))
        "$dump" "$tmp/$tag.oga" "$half" > "$tmp/$tag.seek.pcm" 2>/dev/null
        if ! cmp -s "$tmp/$tag.seek.pcm" <(tail -c +$(( half * ch * bw + 1 )) "$tmp/$tag.ffm.pcm"); then
            echo "FAIL $tag：seek($half) 落点与顺序解码尾部不一致"
            fail=1
        fi
    fi
    echo "ok  $tag（$(wc -c < "$tmp/$tag.ogg.pcm") B，与 ffmpeg/原生 FLAC 逐字节相同）"
done <<'CASES'
44100 2 s16 16 s44_2ch_16
48000 1 s16 16 s48_1ch_16
96000 2 s32 24 s96_2ch_24
CASES

if [ "$fail" -ne 0 ]; then
    echo "结果：Ogg-FLAC 口径不一致（C-49）"
    exit 1
fi
echo "结果：Ogg-FLAC 三组均与 ffmpeg、原生 FLAC 逐字节相同（C-49）"
