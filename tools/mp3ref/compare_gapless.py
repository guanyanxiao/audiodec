#!/usr/bin/env python3
"""C-41 双口径逐位比对：ours vs minimp3 裸循环 / 高层。

用法：compare_gapless.py <ours.f32> <raw.f32> <ex.f32> <spf> <delay> <padding> <channels>
  · 高层口径：ours 必须与 mp3dec_load 输出逐字节相同（验证索引帧 skip + delay/padding 补偿）
  · 裸口径  ：ours 必须等于裸输出从 (spf + delay) 个样点起的同长子段（验证索引帧不产出音频）
退出码 0 通过，1 不一致。
"""
import sys


def main() -> int:
    ours_p, raw_p, ex_p = sys.argv[1], sys.argv[2], sys.argv[3]
    spf, delay, _padding, ch = (int(x) for x in sys.argv[4:8])
    ours = open(ours_p, "rb").read()
    raw = open(raw_p, "rb").read()
    ex = open(ex_p, "rb").read()

    bad = []
    if ours != ex:
        bad.append(f"高层口径不一致（ours {len(ours)} B / ex {len(ex)} B）")
    start = (spf + delay) * ch * 4
    if raw[start:start + len(ours)] != ours:
        bad.append(f"裸口径不一致（起点 {start} B，长 {len(ours)} B）")

    if bad:
        for b in bad:
            print(f"FAIL {b}")
        return 1
    print(f"ok   {len(ours) // (ch * 4)} 帧（裸口径起点 {start} B，高层逐字节相同）")
    return 0


if __name__ == "__main__":
    sys.exit(main())
