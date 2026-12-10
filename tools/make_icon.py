#!/usr/bin/env python3
"""Draws the Whisk app icon and writes crates/whisk/res/whisk.ico and whisk-paused.ico.

Standard library only. Run from the repo root: python3 tools/make_icon.py
The .ico files are committed; build.rs embeds them, so a build never needs Python.

Design: a rounded square with an indigo-to-cyan diagonal gradient. On it, in
white, the Whisk layout itself: a column of list rows on the left (the top row,
the selection, fully white) and one large preview pane on the right.
The paused variant uses the same shapes on a slate-grey gradient.

Small sizes (16-40 px) are 32-bit DIB entries, which every icon consumer
reads; 48 px and up are PNG entries to keep the exe small.
"""
import os
import struct
import zlib

SIZES = [16, 20, 24, 32, 40, 48, 64, 256]
PNG_FROM = 48
SS = 4  # supersamples per axis

ACTIVE = ((0x63, 0x5B, 0xFF), (0x1F, 0xC8, 0xE8))
PAUSED = ((0x5E, 0x63, 0x70), (0x9A, 0xA0, 0xAC))


def rrect_inside(x, y, x0, y0, x1, y1, r):
    """Whether (x, y) is inside the rounded rectangle."""
    if x < x0 or x > x1 or y < y0 or y > y1:
        return False
    cx = min(max(x, x0 + r), x1 - r)
    cy = min(max(y, y0 + r), y1 - r)
    return (x - cx) ** 2 + (y - cy) ** 2 <= r * r


def shapes(size):
    """Glyph shapes in unit coordinates as (x0, y0, x1, y1, radius, alpha)."""
    small = size <= 24
    bar_h = 0.13 if small else 0.10
    rows = [0.30, 0.50, 0.70]
    out = []
    for i, cy in enumerate(rows):
        a = 1.0 if i == 0 else 0.55
        out.append((0.17, cy - bar_h / 2, 0.40, cy + bar_h / 2, bar_h / 2, a))
    out.append((0.47, 0.22, 0.84, 0.78, 0.08 if not small else 0.06, 1.0))
    return out


def render(size, palette):
    """Returns RGBA rows (top-down) as a list of bytearrays."""
    (r0, g0, b0), (r1, g1, b1) = palette
    inset = 0.0 if size <= 20 else 0.03
    radius = 0.24
    glyph = shapes(size)
    rows = []
    n = SS * SS
    for py in range(size):
        row = bytearray()
        for px in range(size):
            bg = 0
            fg = 0.0
            for sy in range(SS):
                y = (py + (sy + 0.5) / SS) / size
                for sx in range(SS):
                    x = (px + (sx + 0.5) / SS) / size
                    if not rrect_inside(x, y, inset, inset, 1 - inset, 1 - inset, radius - inset):
                        continue
                    bg += 1
                    for (x0, y0, x1, y1, r, a) in glyph:
                        if rrect_inside(x, y, x0, y0, x1, y1, r):
                            fg += a
                            break
            if bg == 0:
                row += b"\0\0\0\0"
                continue
            t = ((px + 0.5) / size + (py + 0.5) / size) / 2
            base = (r0 + (r1 - r0) * t, g0 + (g1 - g0) * t, b0 + (b1 - b0) * t)
            k = fg / bg  # white share of the covered part
            rgb = [round(c * (1 - k) + 255 * k) for c in base]
            row += bytes(rgb) + bytes([round(255 * bg / n)])
        rows.append(row)
    return rows


def png(size, rows):
    raw = b"".join(b"\0" + bytes(r) for r in rows)

    def chunk(tag, data):
        c = struct.pack(">I", len(data)) + tag + data
        return c + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")


def dib(size, rows):
    header = struct.pack("<IiiHHIIiiII", 40, size, size * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    xor = bytearray()
    for r in reversed(rows):  # bottom-up
        for i in range(0, len(r), 4):
            red, green, blue, alpha = r[i : i + 4]
            xor += bytes([blue, green, red, alpha])
    mask_stride = ((size + 31) // 32) * 4
    return header + bytes(xor) + bytes(mask_stride * size)


def ico(palette):
    images = []
    for s in SIZES:
        rows = render(s, palette)
        images.append((s, png(s, rows) if s >= PNG_FROM else dib(s, rows)))
    out = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    for s, data in images:
        d = 0 if s >= 256 else s
        out += struct.pack("<BBBBHHII", d, d, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    return out + b"".join(d for _, d in images)


def main():
    root = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "crates", "whisk", "res")
    os.makedirs(root, exist_ok=True)
    for name, pal in (("whisk.ico", ACTIVE), ("whisk-paused.ico", PAUSED)):
        data = ico(pal)
        with open(os.path.join(root, name), "wb") as f:
            f.write(data)
        print(f"{name}: {len(data)} bytes, sizes {SIZES}")
    if os.environ.get("WHISK_ICON_PREVIEW"):
        # 256 px PNG copies for eyeballing the design.
        for name, pal in (("preview.png", ACTIVE), ("preview-paused.png", PAUSED)):
            with open(os.path.join(os.environ["WHISK_ICON_PREVIEW"], name), "wb") as f:
                f.write(png(256, render(256, pal)))


if __name__ == "__main__":
    main()
