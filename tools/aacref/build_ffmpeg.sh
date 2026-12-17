#!/usr/bin/env bash
# 取 FFmpeg（钉到 n7.1 提交）并编译 decode_ref 需要的静态库。
# 用途：CI 的 aac-pcm-tol 门禁。第三方源码只落在临时目录，不进仓库、不进产物。
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="${1:-/tmp/aacref}"
COMMIT="b08d7969c550a804a59511c7b83f2dd8cc0499b8" # tag n7.1
SRC="$WORK/ffmpeg"

mkdir -p "$WORK"
if [ ! -d "$SRC/.git" ]; then
    git clone --filter=blob:none --no-checkout https://github.com/FFmpeg/FFmpeg.git "$SRC"
    git -C "$SRC" checkout -q "$COMMIT"
fi

cd "$SRC"
if [ ! -f ffbuild/config.mak ]; then
    ./configure \
        --disable-everything \
        --disable-programs \
        --disable-doc \
        --disable-network \
        --disable-asm \
        --enable-decoder=aac \
        --enable-parser=aac \
        --enable-demuxer=aac \
        --enable-protocol=file
fi
make -j"$(nproc)" libavcodec/libavcodec.a libavformat/libavformat.a libavutil/libavutil.a

cc -O1 -o "$WORK/decode_ref" "$HERE/decode_ref.c" \
    -I"$SRC" -I"$SRC/ffbuild" \
    "$SRC/libavformat/libavformat.a" "$SRC/libavcodec/libavcodec.a" "$SRC/libavutil/libavutil.a" \
    -lm -lz -lpthread
echo "decode_ref → $WORK/decode_ref"
