#!/usr/bin/env python3
"""把单 chunk 的 M4A 重排成多 chunk / 多 stsc 段（09 C-50 第 5 项 seek 覆盖用）。

只改 `moov/trak/mdia/minf/stbl` 里的 `stsc` 与 `stco`，其余字节原样搬运；
样本数据本就连续存放，所以 chunk 偏移 = mdat 数据起点 + 前面各 chunk 样本字节和。

用法：rechunk.py <in.m4a> <out.m4a> <每 chunk 样本数, 用逗号分隔>
例：  rechunk.py b.m4a d.m4a 30,30,28
"""
import struct
import sys


def read_boxes(buf, start, end):
    out = []
    at = start
    while at + 8 <= end:
        size, typ = struct.unpack(">I4s", buf[at:at + 8])
        if size < 8 or at + size > end:
            raise SystemExit(f"盒结构非法：{typ!r}@{at} size={size}")
        out.append((at, size, typ))
        at += size
    return out


def find(buf, path):
    start, end = 0, len(buf)
    for want in path:
        hit = None
        for at, size, typ in read_boxes(buf, start, end):
            if typ == want:
                hit = (at, size)
                break
        if hit is None:
            raise SystemExit(f"找不到 {want!r}")
        start, end = hit[0] + 8, hit[0] + hit[1]
    return start, end


def be32(v):
    return struct.pack(">I", v)


def main():
    src, dst, spec = sys.argv[1], sys.argv[2], sys.argv[3]
    per = [int(x) for x in spec.split(",")]
    buf = open(src, "rb").read()

    # 样本大小表：stsz
    s, e = find(buf, [b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsz"])
    if buf[s + 4:s + 8] != b"\0\0\0\0":
        raise SystemExit("stsz 版本非 0，不处理")
    fixed = struct.unpack(">I", buf[s + 4:s + 8])[0]
    count = struct.unpack(">I", buf[s + 8:s + 12])[0]
    sizes = [fixed] * count if fixed else [
        struct.unpack(">I", buf[s + 12 + 4 * i:s + 16 + 4 * i])[0] for i in range(count)
    ]
    if sum(per) != count:
        raise SystemExit(f"每 chunk 样本数合计 {sum(per)} != 样本数 {count}")

    # mdat 数据起点
    first = None
    for at, size, typ in read_boxes(buf, 0, len(buf)):
        if typ == b"mdat":
            first = at + 8
            break
    if first is None:
        raise SystemExit("找不到 mdat")

    offsets = []
    at = first
    idx = 0
    for n in per:
        offsets.append(at)
        at += sum(sizes[idx:idx + n])
        idx += n

    if len(per) > 1 and any(n != per[0] for n in per):
        stsc = be32(0) + be32(len(per))
        for i, n in enumerate(per):
            stsc += be32(i + 1) + be32(n) + be32(1)
    else:
        stsc = be32(0) + be32(1) + be32(1) + be32(per[0]) + be32(1)
    stco = be32(0) + be32(len(offsets)) + b"".join(be32(o) for o in offsets)

    containers = {b"moov", b"trak", b"mdia", b"minf", b"stbl", b"edts", b"dinf"}
    stbl_path = (b"moov", b"trak", b"mdia", b"minf", b"stbl")
    replace = {stbl_path + (b"stsc",): stsc, stbl_path + (b"stco",): stco}

    def rebuild(at, size, typ, path):
        body = buf[at + 8:at + size]
        if path in replace:
            body = replace[path]
        elif typ in containers:
            inner = bytearray()
            for cat, csize, ctyp in read_boxes(buf, at + 8, at + size):
                inner += rebuild(cat, csize, ctyp, path + (ctyp,))
            body = bytes(inner)
        return be32(len(body) + 8) + typ + body

    out = bytearray()
    for at, size, typ in read_boxes(buf, 0, len(buf)):
        out += rebuild(at, size, typ, (typ,))
    open(dst, "wb").write(bytes(out))


if __name__ == "__main__":
    main()
