#!/usr/bin/env bash
# C-51 SBR 对齐门禁 v4：固定样本 he.mp4（sha256 锁定）对拍 ffmpeg n7.1 decode_ref。
# 用法：bash tools/aacref/run_sbr_gate.sh [证据目录 /tmp/c51-evidence] [aacref 工作目录 /tmp/aacref]
# 判据见 09 C-51 §六与 2026-12-21 签字补记；compare_sbr.py 打印 HARD / RECORD 两类字段。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
EVID="${1:-/tmp/c51-evidence}"
WORK="${2:-${AACREF_DIR:-/tmp/aacref}}"
cd "$ROOT"

command -v ffmpeg >/dev/null || {
    echo "FAIL HARD ffmpeg: 需要 ffmpeg CLI 无损抽 ADTS（-c:a copy -f adts）" >&2
    exit 1
}

if [ ! -f "$EVID/he.mp4" ]; then
    bash tools/evidence/fetch_c51.sh "$EVID"
fi
echo "[gate] sha256 校验"
(cd "$EVID" && sha256sum -c "$ROOT/tools/evidence/c51.sha256") || {
    echo "FAIL HARD sha256: 证据文件校验失败" >&2
    exit 1
}

if [ ! -x "$WORK/decode_ref" ]; then
    echo "[gate] 构建 n7.1 decode_ref"
    bash tools/aacref/build_ffmpeg.sh "$WORK"
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# decode_ref 只带 ADTS demuxer：用 ffmpeg 无损抽音轨（不重编码），再交给 n7.1 参考解码器。
echo "[gate] ffmpeg 无损抽 ADTS"
ffmpeg -v error -y -i "$EVID/he.mp4" -c:a copy -f adts "$tmp/he.aac" || {
    echo "FAIL HARD ffmpeg_extract: 无法从 he.mp4 无损抽 ADTS" >&2
    exit 1
}
echo "[gate] n7.1 decode_ref 解码参考"
"$WORK/decode_ref" "$tmp/he.aac" "$tmp/ref.f32" || {
    echo "FAIL HARD decode_ref: n7.1 参考解码失败" >&2
    exit 1
}

echo "[gate] cargo build pcmf32"
if ! cargo build -q -p audiodec --example pcmf32 2>"$tmp/build.log"; then
    echo "FAIL HARD cargo_build: pcmf32 构建失败：" >&2
    cat "$tmp/build.log" >&2
    exit 1
fi

if ! ./target/debug/examples/pcmf32 "$EVID/he.mp4" >"$tmp/ours.f32" 2>"$tmp/ours.log"; then
    echo "FAIL HARD pcmf32: 本库解码 he.mp4 失败：" >&2
    cat "$tmp/ours.log" >&2
    exit 1
fi

if ! grep -qx "MP4: 44100 Hz / 2 ch / 32 bit" "$tmp/ours.log"; then
    echo "FAIL HARD rate_channels: pcmf32 报告与样本清单（44100 Hz / 2 ch）不符：" >&2
    cat "$tmp/ours.log" >&2
    exit 1
fi
echo "[PASS] HARD rate_channels: MP4: 44100 Hz / 2 ch / 32 bit"

python3 tools/aacref/compare_sbr.py "$tmp/ref.f32" "$tmp/ours.f32" \
    --expected-frames 879866 --expected-rate 44100 --expected-channels 2 \
    --label sbr-gate-v4