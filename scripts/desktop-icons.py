#!/usr/bin/env python3
"""Draw the desktop app's icons — a dark rounded square with a light caret — into
desktop/src-tauri/icons/, including the .icns (macOS) and .ico (Windows) the bundlers need.

No image library is involved: each size is rasterised here and written as a PNG, and the two
containers are assembled by hand (an .iconset piped through macOS's `iconutil`, and an ICO whose
entries are PNGs). Reproducible: same drawing, same bytes.

    python3 scripts/desktop-icons.py
"""
import os
import shutil
import struct
import subprocess
import sys
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "..", "desktop", "src-tauri", "icons")

INK = (32, 32, 36, 255)
PAPER = (240, 240, 235, 255)
CLEAR = (0, 0, 0, 0)


def pixel(x, y, size):
    """A rounded square, the shape macOS draws icons in, with a caret (▸) at its centre."""
    margin = size * 0.08
    if not (margin <= x < size - margin and margin <= y < size - margin):
        return CLEAR
    # rounded corners: the distance to the inner rectangle gives each corner its arc
    radius = size * 0.22
    near_x = min(max(x, margin + radius), size - margin - radius)
    near_y = min(max(y, margin + radius), size - margin - radius)
    if (x - near_x) ** 2 + (y - near_y) ** 2 > radius * radius:
        return CLEAR
    cx, cy = size / 2, size / 2
    half_h = size * 0.19
    if cy - half_h <= y < cy + half_h:
        t = (y - (cy - half_h)) / (2 * half_h)  # 0 at the top of the caret, 1 at the bottom
        # a right-pointing triangle: as wide as its vertical distance from the middle allows
        left = cx - size * 0.12
        width = (1 - abs(t - 0.5) * 2) * size * 0.28
        if left <= x < left + width:
            return PAPER
    return INK


def png(size):
    rows = []
    for y in range(size):
        row = b"\x00"
        for x in range(size):
            row += bytes(pixel(x, y, size))
        rows.append(row)
    raw = b"".join(rows)

    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")


def write(path, data):
    with open(path, "wb") as f:
        f.write(data)
    print(f"  {path} ({len(data)} bytes)")


def icns():
    """PNG entries in an `icns` container; iconutil (macOS) does the packing when it is there."""
    if shutil.which("iconutil") and sys.platform == "darwin":
        iconset = os.path.join(OUT, "icon.iconset")
        shutil.rmtree(iconset, ignore_errors=True)
        os.makedirs(iconset)
        for base in (16, 32, 128, 256, 512):
            write(os.path.join(iconset, f"icon_{base}x{base}.png"), png(base))
            write(os.path.join(iconset, f"icon_{base}x{base}@2x.png"), png(base * 2))
        subprocess.run(["iconutil", "-c", "icns", iconset, "-o", os.path.join(OUT, "icon.icns")], check=True)
        shutil.rmtree(iconset)
        print(f"  {OUT}/icon.icns")
        return
    # elsewhere: an icns is a header plus typed PNG chunks, which is all macOS reads of it
    chunks = []
    for kind, size in [(b"icp4", 16), (b"icp5", 32), (b"icp6", 64), (b"ic07", 128), (b"ic08", 256), (b"ic09", 512)]:
        data = png(size)
        chunks.append(kind + struct.pack(">I", len(data) + 8) + data)
    body = b"".join(chunks)
    write(os.path.join(OUT, "icon.icns"), b"icns" + struct.pack(">I", len(body) + 8) + body)


def ico():
    sizes = [16, 32, 48, 256]
    images = [png(s) for s in sizes]
    header = struct.pack("<HHH", 0, 1, len(images))
    entries = b""
    offset = 6 + 16 * len(images)
    for size, data in zip(sizes, images):
        w = 0 if size >= 256 else size
        entries += struct.pack("<BBBBHHII", w, w, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    write(os.path.join(OUT, "icon.ico"), header + entries + b"".join(images))


def main():
    os.makedirs(OUT, exist_ok=True)
    print("icons:")
    write(os.path.join(OUT, "icon.png"), png(512))
    for name, size in [("32x32.png", 32), ("128x128.png", 128), ("128x128@2x.png", 256)]:
        write(os.path.join(OUT, name), png(size))
    icns()
    ico()


if __name__ == "__main__":
    main()
