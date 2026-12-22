#!/usr/bin/env python3
"""Draws the guide masks, which `GuideLine` in `ui/overlay.slint` tiles
along a guide and colours with the theme.

Run it from any directory after changing the pattern; it needs Python alone:

    python3 crates/ruler-app/assets/make-guide-masks.py

Each mask is one 12 px period, white where it is drawn and transparent
elsewhere: the dash, 8 px long and 1 px thick, and its edge, 10 px long and
3 px thick, both centred in the period so that tiled together the edge wraps
each dash by 1 px. They are PNGs, not SVGs: a raster keeps its pixel size, so
both layers tile with the same phase at every scale.
"""

import struct
import zlib
from pathlib import Path

PERIOD = 12
DASH = range(2, 10)  # 8 px, centred in the period
EDGE = range(1, 11)  # 10 px, centred in the period


def write_png(path, width, height, drawn):
    """An RGBA PNG, white where `drawn(x, y)`, transparent elsewhere."""
    rows = b"".join(
        b"\x00"
        + b"".join(b"\xff\xff\xff" + (b"\xff" if drawn(x, y) else b"\x00") for x in range(width))
        for y in range(height)
    )

    def chunk(kind, data):
        crc = struct.pack(">I", zlib.crc32(kind + data))
        return struct.pack(">I", len(data)) + kind + data + crc

    header = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    path.write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(rows, 9))
        + chunk(b"IEND", b"")
    )


def main():
    here = Path(__file__).resolve().parent
    masks = [
        ("guide-dash-horizontal.png", PERIOD, 1, lambda x, y: x in DASH),
        ("guide-dash-vertical.png", 1, PERIOD, lambda x, y: y in DASH),
        ("guide-edge-horizontal.png", PERIOD, 3, lambda x, y: x in EDGE),
        ("guide-edge-vertical.png", 3, PERIOD, lambda x, y: y in EDGE),
    ]
    for name, width, height, drawn in masks:
        target = here / name
        write_png(target, width, height, drawn)
        print(f"Wrote {target} ({width} × {height} px)")


if __name__ == "__main__":
    main()
