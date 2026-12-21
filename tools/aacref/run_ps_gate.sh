#!/usr/bin/env bash
# C-51 PS（HE-AAC v2）对齐门禁 v4：四份固定样本 File1–4（sha256 锁定）对拍 ffmpeg n7.1 decode_ref。
# 用法：bash tools/aacref/run_ps_gate.sh [证据目录 /tmp/c51-evidence] [aacref 工作目录 /tmp/aacref]
# 判据见 09 C-51 §六与 1.4.0 PS 签字补记；硬/记录项由 compare_sbr.py --ps 打印。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
EVID="${1:-/tmp/c51-evidence}"
WORK="${2:-${AACREF_DIR:-/tmp/aacref}}"
cd "$ROOT"

command -v ffmpeg >/dev/null || {
    echo "FAIL HARD ffmpeg: 需要 ffmpeg CLI 无损抽 ADTS（-c:a copy -f adts）" >&2
    exit 1
}

if [ ! -f "$EVID/File4.mp4" ]; then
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

if ! cargo build -q -p audiodec --example pcmf32 2>"$tmp/build.log"; then
    echo "FAIL HARD cargo_build: pcmf32 构建失败：" >&2
    cat "$tmp/build.log" >&2
    exit 1
fi

for idx in 1 2 3 4; do
    if [ "$idx" = 1 ]; then
        src="$EVID/File1.aac"
        ref_in="$src"
        fmt_tag="AAC"
    else
        src="$EVID/File${idx}.mp4"
        ref_in="$tmp/File${idx}.aac"
        fmt_tag="MP4"
        echo "[gate] File${idx}: ffmpeg 无损抽 ADTS"
        ffmpeg -v error -y -i "$src" -c:a copy -f adts "$ref_in" || {
            echo "FAIL HARD ffmpeg_extract: 无法从 File${idx}.mp4 无损抽 ADTS" >&2
            exit 1
        }
    fi
    echo "[gate] File${idx}: n7.1 参考解码 + 本库解码"
    "$WORK/decode_ref" "$ref_in" "$tmp/ref_${idx}.f32" 2>"$tmp/ref_${idx}.log" || {
        echo "FAIL HARD decode_ref: File${idx} 参考解码失败" >&2
        cat "$tmp/ref_${idx}.log" >&2
        exit 1
    }
    ./target/debug/examples/pcmf32 "$src" >"$tmp/ours_${idx}.f32" 2>"$tmp/ours_${idx}.log" || {
        echo "FAIL HARD pcmf32: File${idx} 本库解码失败" >&2
        cat "$tmp/ours_${idx}.log" >&2
        exit 1
    }
    if ! grep -qx "${fmt_tag}: 44100 Hz / 2 ch / 32 bit" "$tmp/ours_${idx}.log"; then
        echo "FAIL HARD rate_channels: File${idx} 报告与样本清单（44100 Hz / 2 ch）不符：" >&2
        cat "$tmp/ours_${idx}.log" >&2
        exit 1
    fi
    echo "[PASS] HARD rate_channels: File${idx} ${fmt_tag}: 44100 Hz / 2 ch / 32 bit"

    python3 tools/aacref/compare_sbr.py "$tmp/ref_${idx}.f32" "$tmp/ours_${idx}.f32" \
        --expected-frames 346112 --expected-rate 44100 --expected-channels 2 \
        --ps --label "ps-gate-v4 File${idx}" \
        --ref-dispersion "PS File1/2（两者 C 带能量约 -96 dB）：4.4.2 CLI vs n7.1 整体 136.85/136.71 dB、A/B/C 132.52/130.08/55.90 与 132.38/130.00/55.93 dB"
done

echo "PASS ps-gate-v4 (File1–4)"
