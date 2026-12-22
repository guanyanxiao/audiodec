#!/usr/bin/env bash
# MP4 容器门禁（09 C-50 第 4/6 项）：priming 对拍 + ALAC 无损逐字节。
#
# ① AAC-LC（`b.m4a`，`elst.media_time = 1024`）：本库裁 priming 后与 ffmpeg 解码
#    对齐（偏移 0）SNR ≥ 120 dB、maxdiff ≤ 1e-6；
# ② 同一对数据按"偏移 1024 帧"（= 少裁一帧 priming）必须被①同一套阈值判失败；
#    这一条保证①不是空转：如果哪天 priming 不裁了，①会按②的样子掉下来。
# ③ ALAC（`a.m4a` 16 bit、`c.m4a` 24 bit）：无损，与 ffmpeg 解出的 PCM 逐字节相同。
#
# 用法：tools/mp4ref/run_mp4.sh
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

DATA="audiodec-core/tests/data/mp4"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

cargo build -q -p audiodec --example rawdump
dump="$ROOT/target/debug/examples/rawdump"

echo "① AAC-LC priming 对齐（ffmpeg 为参考，偏移 0）"
ffmpeg -nostdin -v error -y -i "$DATA/b.m4a" -f s32le "$tmp/b.ffm.s32"
"$dump" "$DATA/b.m4a" > "$tmp/b.our.s32" 2>/dev/null
python3 tools/mp4ref/snr.py "$tmp/b.our.s32" "$tmp/b.ffm.s32" \
    --channels 2 --offset 0 --min-snr 120 --max-diff 1e-6

echo "② 反向对照：偏移 1024 帧（少裁一帧 priming）必须被判失败"
if python3 tools/mp4ref/snr.py "$tmp/b.our.s32" "$tmp/b.ffm.s32" \
    --channels 2 --offset 1024 --min-snr 120 --max-diff 1e-6; then
    echo "FAIL 偏移 1024 帧竟然还达标：①的门禁抓不到未裁 priming"
    exit 1
fi
echo "ok  未裁 priming 会被①同一条门禁判失败"

echo "③ ALAC 无损逐字节（16 bit / 24 bit）"
for pair in "a.m4a s16le 16" "c.m4a s24le 24"; do
    set -- $pair
    name=$1
    fmt=$2
    bits=$3
    ffmpeg -nostdin -v error -y -i "$DATA/$name" -f "$fmt" "$tmp/$name.pcm"
    "$dump" "$DATA/$name" > "$tmp/$name.our.pcm" 2>/dev/null
    if ! cmp -s "$tmp/$name.our.pcm" "$tmp/$name.pcm"; then
        echo "FAIL $name：与 ffmpeg 解码不逐字节相同"
        exit 1
    fi
    echo "ok  $name（$bits bit，$(wc -c < "$tmp/$name.our.pcm") B，与 ffmpeg 逐字节相同）"
done

echo "④ C-56 fMP4 AAC 单/多/DASH 对拍（ffmpeg 为参考）"
ffmpeg -nostdin -v error -y -i "$DATA/frag_aac.mp4" -f s32le "$tmp/frag_aac.ffm.s32"
for name in frag_aac frag_aac_multi frag_aac_dash; do
    "$dump" "$DATA/$name.mp4" > "$tmp/$name.our.s32" 2>/dev/null
    python3 tools/mp4ref/snr.py "$tmp/$name.our.s32" "$tmp/frag_aac.ffm.s32" \
        --channels 2 --offset 0 --min-snr 120 --max-diff 1e-6
done

echo "⑤ C-56 fMP4 ALAC 无损逐字节"
ffmpeg -nostdin -v error -y -i "$DATA/frag_alac.mp4" -f s16le "$tmp/frag_alac.ffm.pcm"
"$dump" "$DATA/frag_alac.mp4" > "$tmp/frag_alac.our.pcm" 2>/dev/null
if ! cmp -s "$tmp/frag_alac.our.pcm" "$tmp/frag_alac.ffm.pcm"; then
    echo "FAIL frag_alac：与 ffmpeg 解码不逐字节相同"
    exit 1
fi
if ! cmp -s "$tmp/frag_alac.our.pcm" "$DATA/a.s16le"; then
    echo "FAIL frag_alac：与 C-50 a.s16le 不逐字节相同"
    exit 1
fi
echo "ok  frag_alac（16 bit，$(wc -c < "$tmp/frag_alac.our.pcm") B，与 ffmpeg 及 C-50 参考逐字节相同）"

echo "结果：C-50 第 4 项 + C-56 口径通过"
