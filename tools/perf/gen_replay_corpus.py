#!/usr/bin/env python3
"""Deterministically generates the 300-page recorded replay corpus.

The output is a text file of recorded network responses (path, status,
content-type, base64 body). Replay never touches the live network: the local
server and engines consume these exact bytes.

Usage: gen_replay_corpus.py [output.tsv]
"""

from __future__ import annotations

import base64
import struct
import sys
import zlib
from pathlib import Path

PAGE_COUNT = 300


def png_rgb(width: int, height: int, rgb: bytes) -> bytes:
    raw = bytearray()
    for y in range(height):
        raw.append(0)
        for x in range(width):
            if (x // 6 + y // 6) % 2 == 0:
                raw.extend(rgb)
            else:
                raw.extend(b"\xff\xff\xff")
    def chunk(kind: bytes, data: bytes) -> bytes:
        return (
            struct.pack(">I", len(data))
            + kind
            + data
            + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
        )
    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + chunk(b"IEND", b"")
    )


def css_variant(index: int) -> str:
    hues = ["#102a43", "#1b4d3e", "#4a1d6a", "#7a2e0e", "#1f3a5f"]
    accent = ["#2f80ed", "#27ae60", "#9b51e0", "#f2994a", "#00bcd4"][index]
    return (
        "html,body{margin:0;padding:0;background:#ffffff;color:#111111;"
        "font-family:Arial,Helvetica,sans-serif;line-height:1.4}\n"
        f"header{{background:{hues[index]};color:#ffffff;padding:16px}}\n"
        "h1{font-size:30px;margin:0 0 8px 0}\n"
        f"main{{max-width:960px;margin:0 auto;padding:16px}}\n"
        f"article{{border-left:6px solid {accent};padding:8px 16px;margin:12px 0}}\n"
        f"#status{{color:{accent};font-weight:bold}}\n"
        "ul{display:flex;flex-wrap:wrap;gap:8px;list-style:none;padding:0}\n"
        "li{background:#f4f6f8;border:1px solid #d0d7de;padding:6px 10px;"
        "border-radius:4px}\n"
        "img{display:block;margin:8px 0;width:48px;height:24px}\n"
    )


def js_variant(index: int) -> str:
    return (
        "(function(){"
        f"var seed={index + 1};var total=0;"
        "for(var i=0;i<64;i++){total=(total+i*seed)%100000;}"
        "var status=document.getElementById('status');"
        "if(status){status.textContent='ready '+total;}"
        "var list=document.getElementById('items');"
        "if(list){for(var j=0;j<6;j++){var li=document.createElement('li');"
        "li.textContent='item '+(j+1)+' of '+seed;list.appendChild(li);}}"
        "document.documentElement.setAttribute('data-js',String(seed));"
        "})();"
    )


def page_html(index: int, css_variant_index: int, js_variant_index: int) -> str:
    item_count = 8 + (index % 7) * 2
    items = "".join(
        f"<li>row {index:03d}-{item:02d} sample content</li>" for item in range(item_count)
    )
    words = " ".join(
        f"word{index}_{step}" for step in range(10 + index % 9)
    )
    return (
        "<!doctype html><html><head>"
        f"<title>Replay page {index:03d}</title>"
        "<meta charset=utf-8>"
        f"<link rel=stylesheet href=\"/assets/site-{css_variant_index}.css\">"
        "</head><body>"
        f"<header><h1>Replay page {index:03d}</h1>"
        f"<p>{words}</p></header>"
        "<main><article>"
        f"<p>Deterministic replay corpus document number {index}.</p>"
        f"<p id=status>loading</p>"
        f"<ul id=items>{items}</ul>"
        "<img src=\"/assets/logo.png\" width=48 height=24 alt=\"logo\">"
        "</article></main>"
        f"<script src=\"/assets/app-{js_variant_index}.js\"></script>"
        f"<script>var inlineSeed={index};"
        "document.body.setAttribute('data-inline', String(inlineSeed % 17));</script>"
        "</body></html>"
    )


def main() -> int:
    out = (
        Path(sys.argv[1])
        if len(sys.argv) > 1
        else Path(__file__).resolve().parent / "replay-corpus" / "300-pages.tsv"
    )
    out.parent.mkdir(parents=True, exist_ok=True)
    responses: list[tuple[str, int, str, bytes]] = []
    pages: list[str] = []
    for index in range(PAGE_COUNT):
        path = f"/p/{index:03d}.html"
        pages.append(path)
        responses.append(
            (
                path,
                200,
                "text/html",
                page_html(index, index % 5, index % 3).encode("utf-8"),
            )
        )
    for index in range(5):
        responses.append(
            (f"/assets/site-{index}.css", 200, "text/css", css_variant(index).encode("utf-8"))
        )
    for index in range(3):
        responses.append(
            (f"/assets/app-{index}.js", 200, "text/javascript", js_variant(index).encode("utf-8"))
        )
    responses.append(
        ("/assets/logo.png", 200, "image/png", png_rgb(48, 24, b"\x2f\x80\xed"))
    )

    lines = ["aux-engine-replay-corpus/1\n"]
    for path in pages:
        lines.append(f"PAGE {path}\n")
    for path, status, content_type, body in responses:
        encoded = base64.b64encode(body).decode("ascii")
        lines.append(f"RESPONSE {path} {status} {content_type} {encoded}\n")
    out.write_text("".join(lines), encoding="utf-8")
    print(f"wrote {out} ({len(pages)} pages, {len(responses)} recorded responses)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
