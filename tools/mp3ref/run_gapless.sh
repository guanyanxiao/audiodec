#!/bin/sh
# C-41 逐位门禁：我们的 mp3dump 输出 vs minimp3 两档（裸循环 / 高层 API）。
# 用法：tools/mp3ref/run_gapless.sh [种子目录，默认 fuzz/seeds/mp3_decode]
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
seeds=${1:-"$root/fuzz/seeds/mp3_decode"}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

cargo build -q --manifest-path "$root/Cargo.toml" -p audiodec --example mp3dump
dump="$root/target/debug/examples/mp3dump"
ref="$tmp/mp3ref"
cc -O2 -std=c11 -Wall -Wextra -Werror -I "$root/tools/mp3ref" \
    -o "$ref" "$root/tools/mp3ref/ref.c"

fail=0
for mp3 in "$seeds"/t*.mp3; do
    name=$(basename "$mp3")
    "$dump" "$mp3" > "$tmp/ours.f32" 2> "$tmp/ours.err"
    "$ref" raw "$mp3" "$tmp/raw.f32"
    "$ref" ex "$mp3" "$tmp/ex.f32"
    info=$("$ref" info "$mp3")
    spf=$(echo "$info" | cut -f1)
    ch=$(echo "$info" | cut -f2)
    delay=$(echo "$info" | cut -f4)
    pad=$(echo "$info" | cut -f5)
    printf '%-12s ' "$name"
    if python3 "$root/tools/mp3ref/compare_gapless.py" \
        "$tmp/ours.f32" "$tmp/raw.f32" "$tmp/ex.f32" "$spf" "$delay" "$pad" "$ch"; then
        :
    else
        fail=1
    fi
done

if [ "$fail" -ne 0 ]; then
    echo "结果：存在不一致（C-41）"
    exit 1
fi
echo "结果：全部样本双口径逐位一致（C-41）"
