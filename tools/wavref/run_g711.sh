#!/bin/sh
# C-43 门禁：WAV 的 G.711（A-law / µ-law）逐字节对拍 ffmpeg。
#
# 覆盖两件事：
#   1) 256 个码值的全表（单声道、8 kHz，码值 0x00..0xFF 顺序摆放）；
#   2) 44.1 kHz 立体声正弦的真实码流（含块对齐、seek 无关的顺序解码）。
#
# 用法：tools/wavref/run_g711.sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

cargo build -q --manifest-path "$root/Cargo.toml" -p audiodec --example wavdump
dump="$root/target/debug/examples/wavdump"

fail=0

# 1) 全码表：直接拼 WAV 头，不经过任何编码器，码值就是我们要测的输入。
python3 - "$tmp" <<'PY'
import struct, sys
out = sys.argv[1]
for name, tag in (("alaw", 6), ("mulaw", 7)):
    fmt = struct.pack("<HHIIHH", tag, 1, 8000, 8000, 1, 8)
    data = bytes(range(256))
    body = (b"WAVE" + b"fmt " + struct.pack("<I", len(fmt)) + fmt
            + b"data" + struct.pack("<I", len(data)) + data)
    open(f"{out}/{name}_codes.wav", "wb").write(b"RIFF" + struct.pack("<I", len(body)) + body)
PY

# 2) 真实码流。
ffmpeg -v error -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=2" \
    -ac 2 -c:a pcm_s16le "$tmp/src.wav" -y
ffmpeg -v error -i "$tmp/src.wav" -c:a pcm_alaw "$tmp/alaw_tone.wav" -y
ffmpeg -v error -i "$tmp/src.wav" -c:a pcm_mulaw "$tmp/mulaw_tone.wav" -y

for name in alaw_codes mulaw_codes alaw_tone mulaw_tone; do
    ffmpeg -v error -i "$tmp/$name.wav" -f s16le -acodec pcm_s16le "$tmp/$name.ref" -y
    "$dump" "$tmp/$name.wav" "$tmp/$name.ours" 2> /dev/null
    printf '%-12s ' "$name"
    if cmp -s "$tmp/$name.ref" "$tmp/$name.ours"; then
        echo "bit-exact OK ($(wc -c < "$tmp/$name.ref") 字节)"
    else
        echo "不一致"
        fail=1
    fi
done

exit $fail
