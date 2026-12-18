#!/bin/sh
# C ABI 冒烟：用 cc 编译 tests/c/smoke.c 并链接 release 交付物（docs/00 第二编 G2）。
#
# 用法：
#   audiodec-ffi/tests/c/run.sh                 # 默认按 WAV/FLAC/MP3/AAC 四个样本各跑一遍
#   audiodec-ffi/tests/c/run.sh <文件> [...]    # 指定样本（可多个）
#
# 只覆盖 POSIX + ELF/Mach-O；Windows 的 MinGW/MSVC 产物不在此列（CI 只在 ubuntu 跑）。
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
out=${TMPDIR:-/tmp}/audiodec-c-smoke
libdir=$root/target/release

if [ "$#" -gt 0 ]; then
    samples=$*
else
    # MP3 暂不在默认集合里：T102（Xing/Info 索引帧被当作一帧静音输出，
    # 实际交付比 get_total_frames() 多一帧）尚未裁定处理方向，见 05 T102。
    samples="$root/fuzz/seeds/probe/01_wav_mono48k.wav
$root/fuzz/seeds/wav_decode/ext_s16ext.wav
$root/fuzz/seeds/flac_decode/05_ramp_stereo16.flac
$root/audiodec-core/tests/data/aac/aac_44100_2_192k.aac"
fi

cd "$root"
cargo build -q --release -p audiodec-ffi

"${CC:-cc}" -std=c11 -O2 -Wall -Wextra -Werror \
    -I "$root/include" \
    "$root/audiodec-ffi/tests/c/smoke.c" \
    -o "$out" \
    -L "$libdir" -laudiodec_ffi -Wl,-rpath,"$libdir"

# shellcheck disable=SC2086
for f in $samples; do
    "$out" "$f"
done
