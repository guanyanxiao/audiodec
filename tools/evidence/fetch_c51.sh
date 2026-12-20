#!/usr/bin/env bash
# C-51 证据素材下载 + sha256 校验（09 C-51 §八）。
# 样本来自 samples.ffmpeg.org，许可不明 → 不入仓二进制；证据源 = URL + sha256 清单。
# 用法：bash tools/evidence/fetch_c51.sh [目标目录，默认 /tmp/c51-evidence]
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
DEST="${1:-/tmp/c51-evidence}"
BASE1="https://samples.ffmpeg.org/A-codecs/AAC/ct_nero-heaac.mp4"
BASE2="https://samples.ffmpeg.org/A-codecs/AAC/aacPlusDecoderCheckPackage_v2.1/bitstreams"

mkdir -p "$DEST"
fetch() { # <url> <文件名>
    local url="$1" name="$2"
    if [ -f "$DEST/$name" ] && grep -q " $name\$" "$HERE/c51.sha256" \
        && (cd "$DEST" && grep " $name\$" "$HERE/c51.sha256" | sha256sum -c --status -); then
        return 0
    fi
    echo "下载 $name …"
    curl -fsSL --retry 3 --max-time 180 -o "$DEST/$name" "$url"
}
fetch "$BASE1" he.mp4
for n in File1.aac File2.mp4 File3.mp4 File4.mp4; do
    fetch "$BASE2/$n" "$n"
done
cd "$DEST"
sha256sum -c "$HERE/c51.sha256"
