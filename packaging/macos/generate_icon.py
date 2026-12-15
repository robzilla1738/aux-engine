#!/usr/bin/env python3
"""Generate an original, calm macOS squircle icon (.png + .icns) for Aux Engine Preview."""

import argparse
import os
import shutil
import subprocess
import tempfile

import Quartz


def add_squircle_path(ctx, x: float, y: float, size: float, radius: float) -> None:
    """Append a smooth continuous rounded-rectangle (macOS icon tile) path."""
    path = Quartz.CGPathCreateWithRoundedRect(
        Quartz.CGRectMake(x, y, size, size), radius, radius, None
    )
    Quartz.CGContextAddPath(ctx, path)


def draw_icon(out_png: str, size: int = 1024) -> None:
    cs = Quartz.CGColorSpaceCreateDeviceRGB()
    ctx = Quartz.CGBitmapContextCreate(
        None,
        size,
        size,
        8,
        size * 4,
        cs,
        Quartz.kCGImageAlphaPremultipliedLast,
    )
    if ctx is None:
        raise RuntimeError("failed to create CGContext")

    Quartz.CGContextClearRect(ctx, Quartz.CGRectMake(0, 0, size, size))

    # Standard Apple macOS 1024px icon canvas inset (~100px margin, 824x824 tile, ~185px corner radius).
    scale = size / 1024.0
    pad = 100.0 * scale
    tile = 824.0 * scale
    corner = 185.0 * scale

    # Subtle ambient drop shadow under the tile.
    Quartz.CGContextSaveGState(ctx)
    shadow_color = Quartz.CGColorCreate(cs, (0.0, 0.0, 0.0, 0.28))
    Quartz.CGContextSetShadowWithColor(
        ctx, Quartz.CGSizeMake(0.0, -14.0 * scale), 28.0 * scale, shadow_color
    )
    add_squircle_path(ctx, pad, pad, tile, corner)
    Quartz.CGContextSetRGBFillColor(ctx, 0.09, 0.105, 0.14, 1.0)
    Quartz.CGContextFillPath(ctx)
    Quartz.CGContextRestoreGState(ctx)

    # Clip to tile and paint a restrained graphite-slate gradient.
    Quartz.CGContextSaveGState(ctx)
    add_squircle_path(ctx, pad, pad, tile, corner)
    Quartz.CGContextClip(ctx)

    bg_grad = Quartz.CGGradientCreateWithColors(
        cs,
        [
            Quartz.CGColorCreate(cs, (0.085, 0.098, 0.132, 1.0)),
            Quartz.CGColorCreate(cs, (0.145, 0.165, 0.220, 1.0)),
        ],
        [0.0, 1.0],
    )
    Quartz.CGContextDrawLinearGradient(
        ctx,
        bg_grad,
        Quartz.CGPointMake(size * 0.5, pad),
        Quartz.CGPointMake(size * 0.5, pad + tile),
        0,
    )

    # Soft cobalt radial glow behind the monogram, subtle rather than neon.
    glow = Quartz.CGGradientCreateWithColors(
        cs,
        [
            Quartz.CGColorCreate(cs, (0.23, 0.51, 0.96, 0.24)),
            Quartz.CGColorCreate(cs, (0.23, 0.51, 0.96, 0.0)),
        ],
        [0.0, 1.0],
    )
    Quartz.CGContextDrawRadialGradient(
        ctx,
        glow,
        Quartz.CGPointMake(size * 0.5, size * 0.56),
        0.0,
        Quartz.CGPointMake(size * 0.5, size * 0.56),
        400.0 * scale,
        0,
    )

    # Precision inset hairline frame inside the tile.
    add_squircle_path(
        ctx,
        pad + 2.0 * scale,
        pad + 2.0 * scale,
        tile - 4.0 * scale,
        corner - 2.0 * scale,
    )
    Quartz.CGContextSetLineWidth(ctx, 3.0 * scale)
    Quartz.CGContextSetRGBStrokeColor(ctx, 1.0, 1.0, 1.0, 0.12)
    Quartz.CGContextStrokePath(ctx)

    # Original Aux Engine geometric "A" prism mark (CoreGraphics coordinates: origin bottom-left).
    Quartz.CGContextSaveGState(ctx)
    mark_shadow = Quartz.CGColorCreate(cs, (0.0, 0.0, 0.0, 0.30))
    Quartz.CGContextSetShadowWithColor(
        ctx, Quartz.CGSizeMake(0.0, -8.0 * scale), 18.0 * scale, mark_shadow
    )

    # Outer crisp alabaster A-chevron strokes with rounded joins.
    a_path = Quartz.CGPathCreateMutable()
    Quartz.CGPathMoveToPoint(a_path, None, 312.0 * scale, 276.0 * scale)
    Quartz.CGPathAddLineToPoint(a_path, None, 512.0 * scale, 756.0 * scale)
    Quartz.CGPathAddLineToPoint(a_path, None, 712.0 * scale, 276.0 * scale)
    Quartz.CGContextAddPath(ctx, a_path)
    Quartz.CGContextSetLineCap(ctx, Quartz.kCGLineCapRound)
    Quartz.CGContextSetLineJoin(ctx, Quartz.kCGLineJoinRound)
    Quartz.CGContextSetLineWidth(ctx, 84.0 * scale)
    Quartz.CGContextSetRGBStrokeColor(ctx, 0.96, 0.97, 0.99, 1.0)
    Quartz.CGContextStrokePath(ctx)
    Quartz.CGContextRestoreGState(ctx)

    # Precision cobalt crossbar wedge ("engine bridge") tucked cleanly inside the A-frame.
    bar_w = 224.0 * scale
    bar_h = 64.0 * scale
    bar_x = (size - bar_w) * 0.5
    bar_y = 392.0 * scale
    bar_path = Quartz.CGPathCreateWithRoundedRect(
        Quartz.CGRectMake(bar_x, bar_y, bar_w, bar_h), 32.0 * scale, 32.0 * scale, None
    )
    Quartz.CGContextSaveGState(ctx)
    Quartz.CGContextAddPath(ctx, bar_path)
    Quartz.CGContextClip(ctx)
    bar_grad = Quartz.CGGradientCreateWithColors(
        cs,
        [
            Quartz.CGColorCreate(cs, (0.20, 0.45, 0.95, 1.0)),
            Quartz.CGColorCreate(cs, (0.37, 0.64, 0.99, 1.0)),
        ],
        [0.0, 1.0],
    )
    Quartz.CGContextDrawLinearGradient(
        ctx,
        bar_grad,
        Quartz.CGPointMake(bar_x, bar_y),
        Quartz.CGPointMake(bar_x + bar_w, bar_y + bar_h),
        0,
    )
    Quartz.CGContextRestoreGState(ctx)

    Quartz.CGContextRestoreGState(ctx)

    img = Quartz.CGBitmapContextCreateImage(ctx)
    url = Quartz.CFURLCreateFromFileSystemRepresentation(
        None, os.fsencode(out_png), len(os.fsencode(out_png)), False
    )
    dest = Quartz.CGImageDestinationCreateWithURL(url, "public.png", 1, None)
    if dest is None:
        raise RuntimeError(f"failed to create image destination for {out_png}")
    Quartz.CGImageDestinationAddImage(dest, img, None)
    if not Quartz.CGImageDestinationFinalize(dest):
        raise RuntimeError(f"failed to write {out_png}")


def build_icns(master_png: str, out_icns: str) -> None:
    os.makedirs(os.path.dirname(os.path.abspath(out_icns)), exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="aux-iconset-") as tmp:
        iconset = os.path.join(tmp, "AuxEnginePreview.iconset")
        os.makedirs(iconset, exist_ok=True)
        specs = [
            (16, "icon_16x16.png"),
            (32, "icon_16x16@2x.png"),
            (32, "icon_32x32.png"),
            (64, "icon_32x32@2x.png"),
            (128, "icon_128x128.png"),
            (256, "icon_128x128@2x.png"),
            (256, "icon_256x256.png"),
            (512, "icon_256x256@2x.png"),
            (512, "icon_512x512.png"),
            (1024, "icon_512x512@2x.png"),
        ]
        for px, filename in specs:
            dst = os.path.join(iconset, filename)
            if px == 1024:
                shutil.copy2(master_png, dst)
            else:
                subprocess.run(
                    ["sips", "-z", str(px), str(px), master_png, "--out", dst],
                    check=True,
                    stdout=subprocess.DEVNULL,
                )
        subprocess.run(
            ["iconutil", "-c", "icns", iconset, "-o", out_icns],
            check=True,
        )


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out-png", required=True, help="Output 1024x1024 master PNG")
    parser.add_argument("--out-icns", required=True, help="Output .icns bundle icon")
    args = parser.parse_args()
    os.makedirs(os.path.dirname(os.path.abspath(args.out_png)), exist_ok=True)
    draw_icon(args.out_png, 1024)
    build_icns(args.out_png, args.out_icns)


if __name__ == "__main__":
    main()
