#!/usr/bin/env python3
"""Regenerate crates/lcmd-app/resources/lcmd.ico from the application SVG.

Needs rsvg-convert (librsvg). The icon holds PNG images at the usual Windows
sizes. Run from the repository root:

    python3 packaging/windows/make-icon.py
"""
import struct
import subprocess
import sys
from pathlib import Path

SIZES = [16, 24, 32, 48, 64, 128, 256]
SVG = Path("data/icons/hicolor/scalable/apps/io.github.mrgryzon.lcmd.svg")
OUT = Path("crates/lcmd-app/resources/lcmd.ico")


def main() -> int:
    images = []
    for size in SIZES:
        png = subprocess.run(
            ["rsvg-convert", "-w", str(size), "-h", str(size), str(SVG)],
            check=True,
            capture_output=True,
        ).stdout
        images.append((size, png))
    header = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    entries = b""
    for size, png in images:
        dim = 0 if size >= 256 else size
        entries += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(png), offset)
        offset += len(png)
    OUT.write_bytes(header + entries + b"".join(png for _, png in images))
    print(f"wrote {OUT} ({offset} bytes)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
