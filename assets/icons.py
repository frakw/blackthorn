#!/usr/bin/env python3
"""Draws the icons a phone's home screen wants from the logo's shapes
(assets/logo.svg), with nothing but the standard library:

    python3 assets/icons.py

writes assets/icon-192.png, assets/icon-512.png and
assets/apple-touch-icon.png (180). The logo sits in the middle 62% of a
square in the page's background colour, so a launcher that cuts its icons
round (a "maskable" icon keeps what matters within the middle 80%) loses
none of it.
"""
import os, struct, zlib

BG = (0xF6, 0xF6, 0xF3)
BRANCH = (0x11, 0x11, 0x11)
BERRY = (0x4A, 0x26, 0x72)
# The logo, in its own 32x32 box.
POLYGONS = [
    [(3.1, 26.5), (5.5, 28.9), (21.7, 12.7), (28.8, 3.2), (19.3, 10.3)],
    [(13.4, 21), (16.4, 18), (23.4, 21.4)],
    [(5, 24.6), (7.4, 22.2), (1.6, 17.2)],
]
CIRCLE = (10.6, 12.4, 6.0)
SHARE = 0.62  # of the square the logo's box takes
SUB = 4       # samples a side in each pixel


def inside(poly, x, y):
    hit = False
    j = len(poly) - 1
    for i in range(len(poly)):
        (xi, yi), (xj, yj) = poly[i], poly[j]
        if (yi > y) != (yj > y) and x < (xj - xi) * (y - yi) / (yj - yi) + xi:
            hit = not hit
        j = i
    return hit


def colour(x, y):
    """The colour at a point of the logo's box (the berry lies on top)."""
    cx, cy, r = CIRCLE
    if (x - cx) ** 2 + (y - cy) ** 2 <= r * r:
        return BERRY
    if 0 <= x <= 32 and 0 <= y <= 32 and any(inside(p, x, y) for p in POLYGONS):
        return BRANCH
    return BG


def png(size):
    scale = 32 / (size * SHARE)
    off = (size - size * SHARE) / 2
    rows = []
    for py in range(size):
        row = bytearray([0])
        for px in range(size):
            r = g = b = 0
            for sy in range(SUB):
                for sx in range(SUB):
                    c = colour(
                        (px + (sx + 0.5) / SUB - off) * scale,
                        (py + (sy + 0.5) / SUB - off) * scale,
                    )
                    r += c[0]; g += c[1]; b += c[2]
            n = SUB * SUB
            row += bytes(((r + n // 2) // n, (g + n // 2) // n, (b + n // 2) // n))
        rows.append(bytes(row))

    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(b"".join(rows), 9))
        + chunk(b"IEND", b"")
    )


if __name__ == "__main__":
    here = os.path.dirname(os.path.abspath(__file__))
    for name, size in [("icon-192.png", 192), ("icon-512.png", 512), ("apple-touch-icon.png", 180)]:
        with open(os.path.join(here, name), "wb") as f:
            f.write(png(size))
        print(name, size)
