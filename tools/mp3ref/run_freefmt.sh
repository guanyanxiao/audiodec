#!/bin/sh
# C-47 门禁：MP3 free-format（码率索引 0）的帧长必须从相邻同步字间距定出。
#
# ffmpeg 对 free-format 支持是残缺的（对自造静音样本直接 "Could not seek"，见 09 C-47 证据），
# 所以这里不拿 ffmpeg 解 free-format 当参照，改用**同一段真实音频的两种封装**：
#   1) ffmpeg 出 32 kHz / 128 kbps CBR（144×128000/32000 = 576 字节整，全帧等长、无 padding）；
#   2) 把每帧的码率索引 4 位清零（其余字节一字不动）→ 帧长不再写在头里，成了 free-format；
#   3) 两种封装的 PCM 必须**逐字节相同**——内容没变，变的只是"帧长从哪来"。
#
# 判据三条：
#   A. 两份 PCM 大小相同且 cmp 全等（帧长探测没有漂移）；
#   B. 与 ffmpeg 解 CBR 的样点数相同、最大样本差 <1e-5（确认参照本身没错）；
#   C. 帧数 = ffprobe 时长 × 采样率（`total_frames` 口径不被 free-format 破坏）。
#
# 用法：tools/mp3ref/run_freefmt.sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

cargo build -q --manifest-path "$root/Cargo.toml" -p audiodec --example mp3dump
dump="$root/target/debug/examples/mp3dump"

ffmpeg -v error -y -f lavfi -i "sine=frequency=440:sample_rate=32000:duration=1" \
    -ac 2 -c:a libmp3lame -b:a 128k "$tmp/cbr.mp3"

python3 - "$tmp" <<'PY'
import sys
tmp = sys.argv[1]
data = bytearray(open(f"{tmp}/cbr.mp3", "rb").read())
i = 0
if data[:3] == b"ID3":
    i = 10 + ((data[6] << 21) | (data[7] << 14) | (data[8] << 7) | data[9])
sizes = set()
while i + 4 <= len(data) and data[i] == 0xFF and (data[i + 1] & 0xE0) == 0xE0:
    b2 = data[i + 2]
    br, sr_idx, pad = (b2 >> 4) & 0xF, (b2 >> 2) & 3, (b2 >> 1) & 1
    if br == 0:
        break
    kbps = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0][br]
    sr = [44100, 48000, 32000][sr_idx]
    flen = (144 * kbps * 1000) // sr + pad
    sizes.add(flen)
    data[i + 2] = b2 & 0x0F  # 码率索引清零 → free-format，帧长与其余字节不变
    i += flen
assert len(sizes) == 1, f"样本必须全帧等长（free-format 不允许 padding 抖动）：{sorted(sizes)}"
open(f"{tmp}/free.mp3", "wb").write(bytes(data))
open(f"{tmp}/flen.txt", "w").write(str(sizes.pop()))
PY
flen=$(cat "$tmp/flen.txt")

ffmpeg -v error -y -i "$tmp/cbr.mp3" -f f32le -acodec pcm_f32le "$tmp/cbr.ffm"
"$dump" "$tmp/cbr.mp3" > "$tmp/cbr.ours" 2> "$tmp/cbr.err"
"$dump" "$tmp/free.mp3" > "$tmp/free.ours" 2> "$tmp/free.err"

total=$(sed -n 's/^total_frames: Some(\([0-9]*\)).*/\1/p' "$tmp/free.err")
frames=$(sed -n 's/^decoded frames: \([0-9]*\)/\1/p' "$tmp/free.err")
printf 'free-format 帧长=%s 字节  total_frames=%s  交付帧=%s\n' "$flen" "$total" "$frames"

fail=0
[ "$(wc -c < "$tmp/cbr.ours")" = "$(wc -c < "$tmp/free.ours")" ] || { echo "两份 PCM 大小不同"; fail=1; }
cmp -s "$tmp/cbr.ours" "$tmp/free.ours" && echo "A. CBR 与 free-format 解出逐字节相同（$(wc -c < "$tmp/cbr.ours") 字节）" \
    || { echo "A. CBR 与 free-format 解出不一致"; fail=1; }
[ "$(wc -c < "$tmp/cbr.ours")" = "$(wc -c < "$tmp/cbr.ffm")" ] && echo "B. 与 ffmpeg 样点数相同" \
    || { echo "B. 与 ffmpeg 样点数不同"; fail=1; }
python3 - "$tmp/cbr.ffm" "$tmp/cbr.ours" <<'PY' || fail=1
import struct, sys
a = open(sys.argv[1], "rb").read()
b = open(sys.argv[2], "rb").read()
n = min(len(a), len(b)) // 4
worst = 0.0
for i in range(n):
    x = struct.unpack_from("<f", a, i * 4)[0]
    y = struct.unpack_from("<f", b, i * 4)[0]
    worst = max(worst, abs(x - y))
print(f"   最大样本差 {worst:.3e}")
sys.exit(0 if worst < 1e-5 else 1)
PY
[ "$total" = "32000" ] && [ "$frames" = "32000" ] && echo "C. total_frames 与交付帧都是 32,000（1 s @ 32 kHz）" \
    || { echo "C. 帧数口径不对（期望 32000）"; fail=1; }

if [ "$fail" -ne 0 ]; then
    echo "结果：free-format 口径不一致（C-47）"
    exit 1
fi
echo "结果：free-format 帧长探测与内容对拍全部通过（C-47）"
