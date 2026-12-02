#!/usr/bin/env python3
"""Renders the Skie logo with the standard library only (no Pillow, no numpy).

Usage: gen_icon.py <out.png> <size>      writes a PNG
       gen_icon.py --ico <out.ico>       writes a multi-size .ico (PNG-compressed entries)
       gen_icon.py --all                 rewrites skie-1024.png, skie-512.png, skie.ico, skie.svg

The mark: an isometric container cube (what Skie manages) with a small sparkle above it (the
"sky" in Skie), on a violet gradient that matches the app's accent colour. `skie.svg` is the same
geometry as editable vector art; keep the two in step.

Rendering is a small scanline rasteriser: every shape is a convex polygon, each pixel row is
sampled 4 times vertically and covered exactly horizontally, which is plenty for icon work and
fast enough to render 1024px in a few seconds.
"""

import math
import os
import struct
import sys
import zlib

SS = 4  # vertical sub-samples per pixel row

# ---- artwork, in a 0..1 unit square ---------------------------------------------------------
CORNER = 0.225  # radius of the rounded-square background
BG_TOP_LEFT = (0x8B, 0x6C, 0xFF)
BG_BOTTOM_RIGHT = (0x3A, 0x22, 0xB4)

CUBE_CENTER = (0.5, 0.55)
CUBE_RADIUS = 0.30
SEAM = 0.022  # faces are pulled toward their centre so thin seams show between them
FACE_TOP = (255, 255, 255)
FACE_LEFT = (0xDF, 0xD6, 0xFF)
FACE_RIGHT = (0xAE, 0x9B, 0xFF)

SPARKLE_CENTER = (0.755, 0.215)
SPARKLE_LONG = 0.075
SPARKLE_THIN = 0.018


def rounded_square(n_arc=48):
    """The background as a convex polygon."""
    r = CORNER
    pts = []
    for cx, cy, start in ((1 - r, r, -90), (1 - r, 1 - r, 0), (r, 1 - r, 90), (r, r, 180)):
        for i in range(n_arc + 1):
            a = math.radians(start + 90 * i / n_arc)
            pts.append((cx + r * math.cos(a), cy + r * math.sin(a)))
    return pts


def cube_faces():
    """Three rhombi (top, left, right) of an isometric cube, each nudged toward its centroid."""
    cx, cy = CUBE_CENTER
    r = CUBE_RADIUS
    dx = r * math.cos(math.radians(30))
    top = (cx, cy - r)
    ur, ul = (cx + dx, cy - r / 2), (cx - dx, cy - r / 2)
    lr, ll = (cx + dx, cy + r / 2), (cx - dx, cy + r / 2)
    bottom, mid = (cx, cy + r), (cx, cy)
    faces = [
        ([top, ur, mid, ul], FACE_TOP),
        ([ul, mid, bottom, ll], FACE_LEFT),
        ([mid, ur, lr, bottom], FACE_RIGHT),
    ]
    out = []
    for pts, colour in faces:
        gx = sum(p[0] for p in pts) / len(pts)
        gy = sum(p[1] for p in pts) / len(pts)
        shrunk = [(gx + (x - gx) * (1 - SEAM / r), gy + (y - gy) * (1 - SEAM / r)) for x, y in pts]
        out.append((shrunk, colour))
    return out


def sparkle():
    """A four-point star as two crossing thin rhombi."""
    cx, cy = SPARKLE_CENTER
    a, b = SPARKLE_LONG, SPARKLE_THIN
    return [
        [(cx, cy - a), (cx + b, cy), (cx, cy + a), (cx - b, cy)],
        [(cx - a, cy), (cx, cy - b), (cx + a, cy), (cx, cy + b)],
    ]


# ---- rasteriser -----------------------------------------------------------------------------
def span(poly, y):
    """x-interval of a convex polygon at height y, or None."""
    xs = []
    n = len(poly)
    for i in range(n):
        x0, y0 = poly[i]
        x1, y1 = poly[(i + 1) % n]
        if (y0 <= y < y1) or (y1 <= y < y0):
            xs.append(x0 + (y - y0) * (x1 - x0) / (y1 - y0))
    if len(xs) < 2:
        return None
    return min(xs), max(xs)


def coverage_row(poly, py, width):
    """Fractional coverage (0..1) of each pixel in row `py` by `poly` (pixel coordinates)."""
    cov = [0.0] * width
    touched = False
    for s in range(SS):
        sp = span(poly, py + (s + 0.5) / SS)
        if sp is None:
            continue
        touched = True
        lo, hi = max(sp[0], 0.0), min(sp[1], float(width))
        if hi <= lo:
            continue
        i0, i1 = int(lo), int(hi)
        w = 1.0 / SS
        if i0 == i1:
            cov[min(i0, width - 1)] += (hi - lo) * w
        else:
            cov[i0] += (i0 + 1 - lo) * w
            for x in range(i0 + 1, i1):
                cov[x] += w
            if i1 < width:
                cov[i1] += (hi - i1) * w
    return cov if touched else None


def render(size):
    """Raw RGBA scanlines (each prefixed with PNG filter type 0)."""
    bg = [(x * size, y * size) for x, y in rounded_square()]
    cube = [([(x * size, y * size) for x, y in pts], colour) for pts, colour in cube_faces()]
    stars = [[(x * size, y * size) for x, y in pts] for pts in sparkle()]
    out = bytearray()
    for py in range(size):
        row = [(0.0, 0.0, 0.0, 0.0)] * size
        # background gradient, shaped by the rounded square
        cov = coverage_row(bg, py, size)
        if cov is not None:
            row = list(row)
            for px in range(size):
                a = cov[px]
                if a <= 0:
                    continue
                t = (0.35 * (px + 0.5) + 0.65 * (py + 0.5)) / size
                t = min(max(t, 0.0), 1.0)
                col = tuple(
                    BG_TOP_LEFT[i] + (BG_BOTTOM_RIGHT[i] - BG_TOP_LEFT[i]) * t for i in range(3)
                )
                row[px] = (col[0], col[1], col[2], a)
        layers = [(poly, colour, 1.0) for poly, colour in cube]
        layers += [(poly, (255, 255, 255), 0.92) for poly in stars]
        for poly, colour, alpha in layers:
            cov = coverage_row(poly, py, size)
            if cov is None:
                continue
            for px in range(size):
                a = cov[px] * alpha
                if a <= 0:
                    continue
                r, g, b, back_a = row[px]
                oa = a + back_a * (1 - a)
                row[px] = (
                    (colour[0] * a + r * back_a * (1 - a)) / oa,
                    (colour[1] * a + g * back_a * (1 - a)) / oa,
                    (colour[2] * a + b * back_a * (1 - a)) / oa,
                    oa,
                )
        out.append(0)
        for r, g, b, a in row:
            out += bytes((round(r), round(g), round(b), round(a * 255)))
    return bytes(out)


def png(size):
    def chunk(kind, data):
        body = kind + data
        crc = zlib.crc32(body) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + body + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(render(size), 9))
        + chunk(b"IEND", b"")
    )


def svg():
    """The same artwork as `skie.svg` (1024 x 1024 user units)."""

    def pts(poly):
        return " ".join(f"{x * 1024:.1f},{y * 1024:.1f}" for x, y in poly)

    def hexc(c):
        return "#{:02X}{:02X}{:02X}".format(*c)

    body = [
        (
            '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1024 1024"'
            ' width="1024" height="1024">'
        ),
        "  <title>Skie</title>",
        '  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1">',
        f'    <stop offset="0" stop-color="{hexc(BG_TOP_LEFT)}"/>',
        f'    <stop offset="1" stop-color="{hexc(BG_BOTTOM_RIGHT)}"/>',
        "  </linearGradient></defs>",
        f'  <rect width="1024" height="1024" rx="{CORNER * 1024:.1f}" fill="url(#bg)"/>',
    ]
    for poly, colour in cube_faces():
        body.append(f'  <polygon points="{pts(poly)}" fill="{hexc(colour)}"/>')
    for poly in sparkle():
        body.append(f'  <polygon points="{pts(poly)}" fill="#FFFFFF" fill-opacity="0.92"/>')
    body.append("</svg>")
    return "\n".join(body) + "\n"


def ico(sizes=(16, 24, 32, 48, 64, 128, 256)):
    images = [png(s) for s in sizes]
    header = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    entries = b""
    for s, data in zip(sizes, images):
        entries += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    return header + entries + b"".join(images)


if __name__ == "__main__":
    here = os.path.dirname(os.path.abspath(__file__))
    if len(sys.argv) == 2 and sys.argv[1] == "--all":
        for size in (1024, 512):
            with open(os.path.join(here, f"skie-{size}.png"), "wb") as f:
                f.write(png(size))
        with open(os.path.join(here, "skie.ico"), "wb") as f:
            f.write(ico())
        with open(os.path.join(here, "skie.svg"), "w", encoding="utf-8", newline="\n") as f:
            f.write(svg())
    elif len(sys.argv) == 3 and sys.argv[1] == "--ico":
        with open(sys.argv[2], "wb") as f:
            f.write(ico())
    elif len(sys.argv) == 3:
        with open(sys.argv[1], "wb") as f:
            f.write(png(int(sys.argv[2])))
    else:
        sys.exit(__doc__)
