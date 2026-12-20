#!/bin/sh
# C-45 门禁：WAV 的 RF64（超 4GB 容器）逐字节对拍 ffmpeg。
#
# 覆盖三件事：
#   1) ffmpeg 真产出的 RF64（`-rf64 always`，`data` 长度字段写 0xFFFFFFFF，真实值在 `ds64`）；
#   2) 同一段音频的 RIFF 与 RF64 解出同一串 PCM（容器换壳不改样本）；
#   3) 8-bit / float32 两种位深各一遍，避免只在 16 bit 上碰巧对。
#
# 说明：4GB 以上的真实文件不在这里造（要占盘 4GB+ 且对拍同样内容无新信息），
# "ds64 声称超过实际文件长度"的钳制行为由 tests/wav_rf64.rs 的合成用例守。
#
# 用法：tools/wavref/run_rf64.sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

cargo build -q --manifest-path "$root/Cargo.toml" -p audiodec --example wavdump
dump="$root/target/debug/examples/wavdump"

fail=0

for spec in "s16:pcm_s16le" "u8:pcm_u8" "f32:pcm_f32le"; do
    name=${spec%%:*}
    codec=${spec##*:}
    ffmpeg -v error -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=2" \
        -ac 2 -c:a "$codec" "$tmp/$name-riff.wav" -y
    ffmpeg -v error -i "$tmp/$name-riff.wav" -c:a "$codec" -rf64 always "$tmp/$name-rf64.wav" -y

    ffmpeg -v error -i "$tmp/$name-riff.wav" -f s16le -acodec pcm_s16le "$tmp/$name-riff.ref" -y
    ffmpeg -v error -i "$tmp/$name-rf64.wav" -f s16le -acodec pcm_s16le "$tmp/$name-rf64.ffm" -y
    "$dump" "$tmp/$name-rf64.wav" "$tmp/$name-rf64.ours" 2> /dev/null

    printf '%-4s ' "$name"
    if cmp -s "$tmp/$name-riff.ref" "$tmp/$name-rf64.ffm" \
        && cmp -s "$tmp/$name-riff.ref" "$tmp/$name-rf64.ours"; then
        echo "bit-exact OK ($(wc -c < "$tmp/$name-riff.ref") 字节，RIFF=FFmpeg=ours)"
    else
        echo "不一致"
        fail=1
    fi
done

exit $fail
