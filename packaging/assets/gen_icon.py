#!/usr/bin/env python3
"""Generates the placeholder Skie icon with the standard library only (no Pillow).

Usage: gen_icon.py <out.png> <size>      writes a PNG
       gen_icon.py --ico <out.ico>       writes a multi-size .ico (PNG-compressed entries)

Design: a rounded square with a vertical indigo gradient and a white "S"-like ribbon built from
two half-rings. Replace with real artwork before a public release; keep file names stable.
"""
import math
import struct
import sys
import zlib


def render(size: int) -> bytes:
    """Returns raw RGBA rows (filtered with filter type 0)."""
    ss = 3  # supersampling per axis
    r_corner = size * 0.22
    rows = bytearray()
    cx = size / 2
    ring_r = size * 0.19
    ring_w = size * 0.075
    top_c = (cx, size * 0.375)
    bot_c = (cx, size * 0.625)

    def coverage(x: float, y: float):
        # rounded-square mask
        dx = max(abs(x - cx) - (cx - r_corner), 0)
        dy = max(abs(y - cx) - (cx - r_corner), 0)
        if math.hypot(dx, dy) > r_corner:
            return None
        glyph = False
        for c, upper in ((top_c, True), (bot_c, False)):
            d = math.hypot(x - c[0], y - c[1])
            if abs(d - ring_r) <= ring_w / 2:
                # top ring keeps its left+top+bottom-right gap: open on the lower right;
                # bottom ring open on the upper left -> forms an "S"
                if upper and not (x > c[0] and y > c[1]):
                    glyph = True
                if not upper and not (x < c[0] and y < c[1]):
                    glyph = True
        return glyph

    for py in range(size):
        rows.append(0)
        t = py / max(size - 1, 1)
        bg = (
            int(99 + (59 - 99) * t),
            int(102 + (60 - 102) * t),
            int(241 + (180 - 241) * t),
        )
        for px in range(size):
            acc = [0, 0, 0, 0]
            n = 0
            for sy in range(ss):
                for sx in range(ss):
                    n += 1
                    res = coverage(px + (sx + 0.5) / ss, py + (sy + 0.5) / ss)
                    if res is None:
                        continue
                    col = (255, 255, 255) if res else bg
                    acc[0] += col[0]
                    acc[1] += col[1]
                    acc[2] += col[2]
                    acc[3] += 255
            a = acc[3] // n
            if acc[3]:
                rows += bytes((acc[0] * 255 // acc[3], acc[1] * 255 // acc[3], acc[2] * 255 // acc[3], a))
            else:
                rows += b"\x00\x00\x00\x00"
    return bytes(rows)


def png(size: int) -> bytes:
    def chunk(kind: bytes, data: bytes) -> bytes:
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(render(size), 9))
        + chunk(b"IEND", b"")
    )


def ico(sizes=(16, 32, 48, 64, 128, 256)) -> bytes:
    images = [png(s) for s in sizes]
    header = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    entries = b""
    for s, data in zip(sizes, images):
        entries += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    return header + entries + b"".join(images)


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--ico":
        open(sys.argv[2], "wb").write(ico())
    elif len(sys.argv) == 3:
        open(sys.argv[1], "wb").write(png(int(sys.argv[2])))
    else:
        sys.exit(__doc__)
