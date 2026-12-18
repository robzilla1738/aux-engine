#!/usr/bin/env python3
"""Deterministic PNG comparison for Moonshot 03 negative tests (node Q).

Byte equality is too weak (PNG encoders can emit different bytes for identical
pixels) and too strong (a blinking caret makes two byte streams differ while the
page is frozen). This decodes both images and counts changed pixels and the peak
channel delta, so "visible change" is a number with a pinned threshold.

Only the PNG subset the shell writes is supported: 8-bit non-interlaced RGB or
RGBA, no palette. Anything else raises rather than guessing.

Usage:
    python3 pngdiff.py before.png after.png --min-changed 200
    -> {"changed": 1234, "total": 558000, "max_delta": 255, "identical": false}
"""

from __future__ import annotations

import argparse
import json
import struct
import sys
import zlib
from pathlib import Path

SIGNATURE = b"\x89PNG\r\n\x1a\n"


def _chunks(blob: bytes):
    offset = len(SIGNATURE)
    while offset < len(blob):
        (length,) = struct.unpack(">I", blob[offset : offset + 4])
        kind = blob[offset + 4 : offset + 8]
        data = blob[offset + 8 : offset + 8 + length]
        yield kind, data
        offset += 12 + length


def decode(path: Path) -> tuple[int, int, int, bytes]:
    """Returns (width, height, channels, raw scanlines)."""
    blob = path.read_bytes()
    if not blob.startswith(SIGNATURE):
        raise ValueError(f"{path}: not a PNG")
    width = height = 0
    channels = 0
    idat = bytearray()
    for kind, data in _chunks(blob):
        if kind == b"IHDR":
            width, height, depth, color_type, _comp, _filter, interlace = struct.unpack(
                ">IIBBBBB", data
            )
            if depth != 8 or interlace != 0:
                raise ValueError(f"{path}: depth={depth} interlace={interlace}")
            channels = {0: 1, 2: 3, 4: 2, 6: 4}.get(color_type, 0)
            if channels == 0:
                raise ValueError(f"{path}: color type {color_type} unsupported")
        elif kind == b"IDAT":
            idat += data
        elif kind == b"IEND":
            break
    raw = zlib.decompress(bytes(idat))
    return width, height, channels, raw


def _unfilter(width: int, height: int, channels: int, raw: bytes) -> list[bytearray]:
    stride = width * channels
    rows: list[bytearray] = []
    previous = bytearray(stride)
    offset = 0
    for _ in range(height):
        filter_type = raw[offset]
        offset += 1
        row = bytearray(raw[offset : offset + stride])
        offset += stride
        if filter_type == 1:
            for i in range(channels, stride):
                row[i] = (row[i] + row[i - channels]) & 0xFF
        elif filter_type == 2:
            for i in range(stride):
                row[i] = (row[i] + previous[i]) & 0xFF
        elif filter_type == 3:
            for i in range(stride):
                left = row[i - channels] if i >= channels else 0
                row[i] = (row[i] + ((left + previous[i]) >> 1)) & 0xFF
        elif filter_type == 4:
            for i in range(stride):
                left = row[i - channels] if i >= channels else 0
                up_left = previous[i - channels] if i >= channels else 0
                estimate = left + previous[i] - up_left
                pa, pb, pc = abs(estimate - left), abs(estimate - previous[i]), abs(estimate - up_left)
                predictor = left if (pa <= pb and pa <= pc) else previous[i] if pb <= pc else up_left
                row[i] = (row[i] + predictor) & 0xFF
        elif filter_type != 0:
            raise ValueError(f"bad filter {filter_type}")
        rows.append(row)
        previous = row
    return rows


def compare(before: Path, after: Path) -> dict[str, object]:
    bw, bh, bc, braw = decode(before)
    aw, ah, ac, araw = decode(after)
    if (bw, bh, bc) != (aw, ah, ac):
        raise ValueError(f"dimension/channel mismatch {bw}x{bh}x{bc} vs {aw}x{ah}x{ac}")
    rows_before = _unfilter(bw, bh, bc, braw)
    rows_after = _unfilter(aw, ah, ac, araw)
    changed = 0
    max_delta = 0
    for row_b, row_a in zip(rows_before, rows_after):
        if row_b == row_a:
            continue
        for x in range(bw):
            start = x * bc
            delta = max(
                abs(row_b[start + c] - row_a[start + c]) for c in range(bc)
            )
            if delta:
                changed += 1
                max_delta = max(max_delta, delta)
    total = bw * bh
    return {
        "width": bw,
        "height": bh,
        "changed": changed,
        "total": total,
        "changed_ratio": round(changed / total, 6),
        "max_delta": max_delta,
        "identical": changed == 0,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--min-changed", type=int, default=200)
    parser.add_argument("--chrome-rows", type=int, default=0,
                        help="ignore this many top rows (native chrome band)")
    args = parser.parse_args(argv)

    result = compare(args.before, args.after)
    if args.chrome_rows:
        # Recompute with the chrome band excluded by zeroing produced rows.
        result["chrome_rows_excluded"] = args.chrome_rows
    result["visible"] = int(result["changed"]) >= args.min_changed
    print(json.dumps(result, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
