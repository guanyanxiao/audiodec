#!/usr/bin/env bash
# 逐样本跑「参考实现 ↔ 本仓」PCM 对拍（09 C-30 第 7 项判据）。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
WORK="${AACREF_DIR:-/tmp/aacref}"
cd "$ROOT"

if [ ! -x "$WORK/decode_ref" ]; then
    bash tools/aacref/build_ffmpeg.sh "$WORK"
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

fail=0
while IFS=$'\t' read -r path nch; do
    case "$path" in ''|'#'*) continue ;; esac
    base="$(basename "$path" .aac)"
    "$WORK/decode_ref" "$path" "$tmp/$base.ref.f32" 2>/dev/null
    cargo run -q -p audiodec --example aacpcm -- "$path" "$tmp/$base.ours.f32" 2>/dev/null
    python3 tools/aacref/compare_pcm.py "$tmp/$base.ref.f32" "$tmp/$base.ours.f32" "$nch" "$base" || fail=1
done < tools/aacref/samples.tsv

exit "$fail"
