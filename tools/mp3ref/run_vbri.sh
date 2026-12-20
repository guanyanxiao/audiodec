#!/bin/sh
# C-46 门禁：VBRI 索引帧必须整帧跳过，与 ffmpeg 的帧数逐一对齐。
#
# ffmpeg/ffprobe 不写 VBRI（只写 Xing/Info），Fraunhofer 编码器又拿不到，
# 所以样本自己造：取一段真 CBR mp3 的帧，在最前面插一帧合法帧头 + VBRI 头
# （VBRI 固定在帧首 +36），VBRI 的 frames 字段填真实音频帧数。
#
# 判据两条，缺一不可：
#   1) 我们的总帧数 = ffmpeg 的时长 × 采样率（容器换成 VBRI 不改时长）；
#   2) 我们交付的样点数 = ffmpeg 解出的样点数（差一帧就是这里红）。
#
# 用法：tools/mp3ref/run_vbri.sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

cargo build -q --manifest-path "$root/Cargo.toml" -p audiodec --example mp3dump
dump="$root/target/debug/examples/mp3dump"

ffmpeg -v error -y -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=1" \
    -ac 2 -c:a libmp3lame -b:a 128k "$tmp/base.mp3"

python3 - "$tmp" <<'PY'
import struct, sys
tmp = sys.argv[1]
data = open(f"{tmp}/base.mp3", "rb").read()
i = 0
if data[:3] == b"ID3":
    i = 10 + ((data[6] << 21) | (data[7] << 14) | (data[8] << 7) | data[9])
frames = []
while i + 4 <= len(data) and data[i] == 0xFF and (data[i + 1] & 0xE0) == 0xE0:
    b1, b2 = data[i + 1], data[i + 2]
    ver, layer = (b1 >> 3) & 3, (b1 >> 1) & 3
    br = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0][(b2 >> 4) & 0xF] * 1000
    sr = {3: [44100, 48000, 32000, 0]}[ver][(b2 >> 2) & 3]
    flen = (144 * br) // sr + ((b2 >> 1) & 1)
    frames.append(data[i:i + flen])
    i += flen
assert len(frames) > 2 and layer == 1, "样本必须是 MPEG-1 Layer III"
k = len(frames) - 1  # 索引帧之外的音频帧数
idx = bytearray(frames[0][:4]) + bytearray(len(frames[0]) - 4)
idx[36:40] = b"VBRI"
struct.pack_into(">HHHII", idx, 40, 1, 0, 0, sum(map(len, frames)), k)
open(f"{tmp}/vbri.mp3", "wb").write(bytes(idx) + b"".join(frames[1:]))
open(f"{tmp}/k.txt", "w").write(str(k))
PY

k=$(cat "$tmp/k.txt")
ffmpeg -v error -y -i "$tmp/vbri.mp3" -f f32le -acodec pcm_f32le "$tmp/ffm.pcm"
"$dump" "$tmp/vbri.mp3" > "$tmp/ours.pcm" 2> "$tmp/ours.err"
total=$(sed -n 's/^total_frames: Some(\([0-9]*\)).*/\1/p' "$tmp/ours.err")
frames=$(sed -n 's/^decoded frames: \([0-9]*\)/\1/p' "$tmp/ours.err")

ff_bytes=$(wc -c < "$tmp/ffm.pcm")
ours_bytes=$(wc -c < "$tmp/ours.pcm")
printf 'VBRI 音频帧=%s  总样点=%s  交付帧=%s\n' "$k" "$total" "$frames"
printf 'ffmpeg %s 字节 / 本库 %s 字节\n' "$ff_bytes" "$ours_bytes"

fail=0
[ "$total" = "$((k * 1152))" ] || { echo "总样点不等于 $((k * 1152))"; fail=1; }
[ "$frames" = "$((k * 1152))" ] || { echo "交付帧不等于 $((k * 1152))（索引帧没跳过）"; fail=1; }
[ "$ff_bytes" = "$ours_bytes" ] || { echo "与 ffmpeg 样点数不一致"; fail=1; }

python3 - "$tmp/ffm.pcm" "$tmp/ours.pcm" <<'PY' || fail=1
import struct, sys
a = open(sys.argv[1], "rb").read()
b = open(sys.argv[2], "rb").read()
n = min(len(a), len(b)) // 4
worst = 0.0
for i in range(n):
    x = struct.unpack_from("<f", a, i * 4)[0]
    y = struct.unpack_from("<f", b, i * 4)[0]
    worst = max(worst, abs(x - y))
print(f"最大样本差 {worst:.3e}")
sys.exit(0 if worst < 1e-5 else 1)
PY

if [ "$fail" -ne 0 ]; then
    echo "结果：VBRI 口径不一致（C-46）"
    exit 1
fi
echo "结果：帧数与样点数均与 ffmpeg 一致（C-46）"
