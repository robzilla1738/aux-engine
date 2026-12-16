#!/usr/bin/env python3
"""Deterministic local HTTP fixture server for Aux Engine Preview CPU qualification (Node T / Q).

Serves zero-external-network, reproducible HTML/CSS/JS/PNG/SVG fixtures on 127.0.0.1:<port>
covering every required scenario:
  - /static-unchanged        : plain static document control (no images, no scripts)
  - /static-images           : settled image-heavy HTTP page (16 PNG cards, no timers/animations)
  - /aux-trigger-reduced     : reduced local HTTP trigger matching live Aux homepage structure
                               (?mode=css-infinite|css-finite|noop-raf|mutating-raf|static|no-image)
  - /delayed-resources       : delayed PNG image + delayed CSS + finite timer, then quiet settle
  - /raf-noop                : requestAnimationFrame loop performing zero DOM/style mutations
  - /raf-mutating            : requestAnimationFrame loop visibly animating a box transform/color
  - /css-finite              : finite 600ms CSS keyframe animation -> animationend -> settled quiet
  - /css-infinite            : infinite CSS transform + opacity + sticky header + scrollable content
  - /caret-input             : focusable text input + caret + live echo for input-to-paint latency
  - /spa-nav                 : pushState SPA route links + sticky header + image cards + scroll/zoom
  - /img/card-<n>.png        : valid deterministically generated PNG (?delay_ms=...)
  - /assets/delayed.css      : deterministic stylesheet (?delay_ms=...)
"""

from __future__ import annotations

import argparse
import http.server
import re
import socketserver
import struct
import threading
import time
import urllib.parse
import zlib


def _png_chunk(chunk_type: bytes, data: bytes) -> bytes:
    crc = zlib.crc32(chunk_type + data) & 0xFFFFFFFF
    return struct.pack("!I", len(data)) + chunk_type + data + struct.pack("!I", crc)


def generate_solid_png(width: int, height: int, rgb: tuple[int, int, int]) -> bytes:
    """Generates a valid minimal RGB PNG with a subtle diagonal accent stripe."""
    r, g, b = rgb
    rows = bytearray()
    for y in range(height):
        rows.append(0)  # filter type None
        for x in range(width):
            if (x + y) % 24 < 4:
                rows.extend((min(255, r + 28), min(255, g + 28), min(255, b + 28)))
            else:
                rows.extend((r, g, b))
    ihdr = struct.pack("!IIBBBBB", width, height, 8, 2, 0, 0, 0)
    idat = zlib.compress(bytes(rows), level=6)
    return (
        b"\x89PNG\r\n\x1a\n"
        + _png_chunk(b"IHDR", ihdr)
        + _png_chunk(b"IDAT", idat)
        + _png_chunk(b"IEND", b"")
    )


_PNG_CACHE: dict[int, bytes] = {}


def cached_card_png(idx: int) -> bytes:
    bucket = idx % 12
    if bucket not in _PNG_CACHE:
        palette = [
            (37, 99, 235),
            (16, 185, 129),
            (245, 158, 11),
            (239, 68, 68),
            (139, 92, 246),
            (14, 165, 233),
            (236, 72, 153),
            (34, 197, 94),
            (99, 102, 241),
            (249, 115, 22),
            (20, 184, 166),
            (71, 85, 105),
        ]
        _PNG_CACHE[bucket] = generate_solid_png(320, 180, palette[bucket])
    return _PNG_CACHE[bucket]


def _page_static_unchanged() -> str:
    paragraphs = "".join(
        f"<p>Static unchanged control paragraph {i}. No images, no timers, no animations, no caret.</p>"
        for i in range(1, 20)
    )
    return (
        "<!doctype html><html lang='en'><head><meta charset='utf-8'>"
        "<title>Static Unchanged Control</title>"
        "<style>"
        "body{margin:0;padding:28px 36px;font-family:-apple-system,sans-serif;background:#fafafa;color:#111827;line-height:1.6}"
        "h1{margin:0 0 12px;font-size:28px}p{max-width:720px;margin:0 0 12px}"
        "</style></head><body>"
        "<h1>Static Unchanged Control</h1>"
        "<p id='status'>settled-static</p>"
        f"{paragraphs}</body></html>"
    )


def _page_static_images() -> str:
    cards = "".join(
        f"<article class='card'>"
        f"<img src='/img/card-{i}.png' width='320' height='180' alt='Card {i}'>"
        f"<h3>Image Card {i}</h3>"
        f"<p>Settled external HTTP image card {i} with zero scripts, timers, or animations.</p>"
        f"</article>"
        for i in range(1, 17)
    )
    return (
        "<!doctype html><html lang='en'><head><meta charset='utf-8'>"
        "<title>Settled Image-Heavy HTTP Page</title>"
        "<style>"
        "body{margin:0;font-family:-apple-system,sans-serif;background:#0f172a;color:#e2e8f0}"
        "header{position:sticky;top:0;padding:16px 24px;background:#1e293b;border-bottom:1px solid #334155}"
        "main{display:grid;grid-template-columns:repeat(3,1fr);gap:16px;padding:24px}"
        ".card{background:#1e293b;border:1px solid #334155;border-radius:10px;padding:12px}"
        ".card img{display:block;width:100%;height:auto;border-radius:6px}"
        "</style></head><body>"
        "<header><h1>Settled Image-Heavy HTTP Page</h1><p>No animations, no timers, no caret.</p></header>"
        f"<main>{cards}</main></body></html>"
    )


def _page_aux_trigger_reduced(mode: str) -> str:
    include_image = mode != "no-image"
    hero_img = (
        "<img class='hero-img' src='/img/card-1.png' width='320' height='180' alt='Hero graphic'>"
        if include_image
        else "<div class='hero-placeholder'>No external image control</div>"
    )
    anim_css = ""
    script_body = ""
    if mode in ("css-infinite", "default"):
        anim_css = (
            "@keyframes pulse { 0% { opacity: 0.65; transform: translateY(0px); } "
            "50% { opacity: 1; transform: translateY(-4px); } "
            "100% { opacity: 0.65; transform: translateY(0px); } }"
            ".badge { animation: pulse 2s ease-in-out infinite; }"
        )
    elif mode == "css-finite":
        anim_css = (
            "@keyframes fadeIn { from { opacity: 0.2; transform: translateY(8px); } "
            "to { opacity: 1; transform: translateY(0px); } }"
            ".badge { animation: fadeIn 500ms ease-out 1 forwards; }"
        )
    elif mode == "noop-raf":
        script_body = (
            "var ticks = 0; function loop() { ticks += 1; requestAnimationFrame(loop); }"
            "requestAnimationFrame(loop);"
        )
    elif mode == "mutating-raf":
        script_body = (
            "var ticks = 0; var dot = document.getElementById('dot');"
            "function loop() { ticks += 1; dot.style.transform = 'translateX(' + ((ticks * 3) % 160) + 'px)';"
            "requestAnimationFrame(loop); } requestAnimationFrame(loop);"
        )

    cards = "".join(
        f"<div class='tile'>"
        f"<svg width='20' height='20' viewBox='0 0 20 20'><circle cx='10' cy='10' r='8' fill='#3b82f6'/></svg>"
        f"<img src='/img/card-{(i % 6) + 2}.png' width='320' height='180' alt='Tile {i}'>"
        f"<h4>Feature {i}</h4><p>Reduced local HTTP fixture tile {i}.</p></div>"
        if include_image
        else f"<div class='tile'><h4>Feature {i}</h4><p>Reduced local HTTP fixture tile {i} (no image).</p></div>"
        for i in range(1, 13)
    )
    observer_script = (
        "if (typeof IntersectionObserver !== 'undefined') {"
        "  var io = new IntersectionObserver(function(){});"
        "  document.querySelectorAll('.tile').forEach(function(el){ io.observe(el); });"
        "}"
        "if (typeof ResizeObserver !== 'undefined') {"
        "  var ro = new ResizeObserver(function(){});"
        "  document.querySelectorAll('.tile').forEach(function(el){ ro.observe(el); });"
        "}"
        if mode in ("css-infinite", "default", "withaux-full")
        else ""
    )
    return (
        "<!doctype html><html lang='en'><head><meta charset='utf-8'>"
        f"<title>Reduced Aux Trigger ({mode})</title>"
        "<link rel='stylesheet' href='/assets/delayed.css'>"
        "<style>"
        "body{margin:0;font-family:-apple-system,sans-serif;background:#0b0d10;color:#f4f4f5}"
        "nav{position:sticky;top:0;display:flex;justify-content:space-between;padding:14px 28px;background:rgba(11,13,16,0.78);backdrop-filter:blur(12px);border-bottom:1px solid #27272a}"
        ".hero{max-width:960px;margin:28px auto;padding:0 24px;text-align:center;container-type:inline-size}"
        ".badge{display:inline-block;padding:6px 14px;border-radius:999px;background:#1d4ed8;color:#fff;font-weight:600;box-shadow:0 6px 20px rgba(29,78,216,0.35)}"
        "#dot{width:18px;height:18px;border-radius:999px;background:#22c55e;margin:12px auto}"
        ".hero-img{display:block;margin:18px auto;border-radius:12px;box-shadow:0 12px 32px rgba(0,0,0,0.45)}"
        ".grid{max-width:960px;margin:24px auto;padding:0 24px;display:grid;grid-template-columns:repeat(3,1fr);gap:14px;container-type:inline-size}"
        "@container (min-width: 600px) { .tile { padding: 14px; } }"
        ".tile{background:#18181b;border:1px solid #27272a;border-radius:10px;padding:12px;text-align:left;box-shadow:0 4px 16px rgba(0,0,0,0.3)}"
        ".tile img{width:100%;height:auto;border-radius:6px}"
        f"{anim_css}"
        "</style></head><body>"
        "<nav><strong>Aux Reduced Fixture</strong><a href='/static-unchanged' style='color:#93c5fd'>Static Control</a></nav>"
        "<section class='hero'>"
        f"<div class='badge'>Mode: {mode}</div>"
        "<h1>A beautiful browser fixture.</h1>"
        "<div id='dot'></div>"
        f"{hero_img}"
        "</section>"
        f"<section class='grid'>{cards}</section>"
        f"<script>{observer_script}{script_body}</script>"
        "</body></html>"
    )


def _page_delayed_resources() -> str:
    return (
        "<!doctype html><html lang='en'><head><meta charset='utf-8'>"
        "<title>Delayed Resources Settle Fixture</title>"
        "<link rel='stylesheet' href='/assets/delayed.css?delay_ms=300'>"
        "<style>body{margin:0;padding:24px;font-family:-apple-system,sans-serif;background:#f8fafc;color:#0f172a}</style>"
        "</head><body>"
        "<h1>Delayed Resource Arrival</h1>"
        "<p id='timer-state'>pending</p>"
        "<img src='/img/card-3.png?delay_ms=350' width='320' height='180' alt='Delayed card'>"
        "<script>"
        "setTimeout(function(){ var el = document.getElementById('timer-state');"
        "if (el) { el.textContent = 'timer-settled'; } document.title = 'Delayed Settled'; }, 250);"
        "</script></body></html>"
    )


def _page_raf_noop() -> str:
    return (
        "<!doctype html><html lang='en'><head><meta charset='utf-8'>"
        "<title>No-Op rAF Fixture</title>"
        "<style>body{margin:0;padding:28px;font-family:-apple-system,sans-serif;background:#fff;color:#111}</style>"
        "</head><body>"
        "<h1>No-Op requestAnimationFrame</h1>"
        "<p>This callback runs rAF without mutating DOM or computed styles.</p>"
        "<script>var count = 0; function tick(){ count += 1; requestAnimationFrame(tick); } requestAnimationFrame(tick);</script>"
        "</body></html>"
    )


def _page_raf_mutating() -> str:
    return (
        "<!doctype html><html lang='en'><head><meta charset='utf-8'>"
        "<title>Mutating rAF Fixture</title>"
        "<style>"
        "body{margin:0;padding:28px;font-family:-apple-system,sans-serif;background:#111827;color:#f9fafb}"
        "#box{width:140px;height:80px;border-radius:10px;background:#ef4444;margin-top:16px}"
        "</style></head><body>"
        "<h1>Mutating requestAnimationFrame</h1>"
        "<div id='box'></div>"
        "<script>"
        "var frame = 0;"
        "var box = document.getElementById('box');"
        "function tick(){"
        "  frame += 1;"
        "  box.style.background = (frame % 2 === 0) ? '#22c55e' : '#3b82f6';"
        "  box.style.transform = 'translateX(' + ((frame * 4) % 240) + 'px)';"
        "  requestAnimationFrame(tick);"
        "}"
        "requestAnimationFrame(tick);"
        "</script></body></html>"
    )


def _page_css_finite() -> str:
    return (
        "<!doctype html><html lang='en'><head><meta charset='utf-8'>"
        "<title>Finite CSS Animation</title>"
        "<style>"
        "body{margin:0;padding:28px;font-family:-apple-system,sans-serif;background:#0f172a;color:#f8fafc}"
        "@keyframes slideIn { from { opacity: 0.1; transform: translateX(0px); } to { opacity: 1; transform: translateX(180px); } }"
        "#target{width:160px;height:72px;border-radius:8px;background:#38bdf8;animation:slideIn 600ms ease-out 1 forwards}"
        "</style></head><body>"
        "<h1>Finite CSS Animation</h1>"
        "<div id='target'></div>"
        "<p id='done'>running</p>"
        "<script>"
        "var t = document.getElementById('target');"
        "t.addEventListener('animationend', function(){ document.getElementById('done').textContent = 'finished'; document.title = 'Finite CSS Done'; });"
        "</script></body></html>"
    )


def _page_css_infinite() -> str:
    cards = "".join(
        f"<section class='row'><img src='/img/card-{(i % 8) + 1}.png' width='320' height='180' alt='Row {i}'>"
        f"<div><h3>Animated Scroll Section {i}</h3><p>Sticky header + infinite CSS transform/opacity indicator.</p></div></section>"
        for i in range(1, 22)
    )
    return (
        "<!doctype html><html lang='en'><head><meta charset='utf-8'>"
        "<title>Infinite CSS Animation + Sticky Scroll</title>"
        "<style>"
        "body{margin:0;font-family:-apple-system,sans-serif;background:#0b1120;color:#e2e8f0}"
        "header{position:sticky;top:0;display:flex;align-items:center;gap:16px;padding:14px 24px;background:#1e293b;border-bottom:1px solid #334155}"
        "@keyframes spinPulse { 0% { opacity: 0.4; transform: translateX(0px); } 50% { opacity: 1; transform: translateX(28px); } 100% { opacity: 0.4; transform: translateX(0px); } }"
        ".spinner{width:24px;height:24px;border-radius:6px;background:#38bdf8;animation:spinPulse 1.2s linear infinite}"
        ".row{display:flex;gap:16px;padding:16px 24px;border-bottom:1px solid #1e293b}"
        ".row img{width:160px;height:90px;border-radius:6px;flex:none}"
        "</style></head><body>"
        "<header><div class='spinner'></div><strong>Sticky Infinite Animation Header</strong></header>"
        f"<main>{cards}</main></body></html>"
    )


def _page_caret_input() -> str:
    return (
        "<!doctype html><html lang='en'><head><meta charset='utf-8'>"
        "<title>Caret & Input Latency Fixture</title>"
        "<style>"
        "body{margin:0;padding:32px;font-family:-apple-system,sans-serif;background:#ffffff;color:#111827}"
        "input{font-size:18px;padding:10px 14px;width:420px;border:2px solid #2563eb;border-radius:8px}"
        "#echo{margin-top:16px;font-size:16px;color:#1d4ed8}"
        "</style></head><body>"
        "<h1>Caret &amp; Typing Latency</h1>"
        "<input id='query' type='text' placeholder='Type here...' aria-label='Search input'>"
        "<p id='echo'>empty</p>"
        "<script>"
        "var inp = document.getElementById('query');"
        "var echo = document.getElementById('echo');"
        "inp.addEventListener('input', function(){ echo.textContent = 'typed:' + inp.value; });"
        "</script></body></html>"
    )


def _page_spa_nav() -> str:
    cards = "".join(
        f"<div class='item'><img src='/img/card-{(i % 10) + 1}.png' width='320' height='180' alt='SPA {i}'>"
        f"<h4>SPA Card {i}</h4><p>Scrollable image-heavy SPA content block {i}.</p></div>"
        for i in range(1, 19)
    )
    return (
        "<!doctype html><html lang='en'><head><meta charset='utf-8'>"
        "<title>SPA Navigation + Sticky + Scroll Fixture</title>"
        "<style>"
        "body{margin:0;font-family:-apple-system,sans-serif;background:#f8fafc;color:#0f172a}"
        "header{position:sticky;top:0;display:flex;gap:18px;align-items:center;padding:14px 24px;background:#fff;border-bottom:1px solid #cbd5e1}"
        "main{display:grid;grid-template-columns:repeat(3,1fr);gap:14px;padding:24px}"
        ".item{background:#fff;border:1px solid #e2e8f0;border-radius:8px;padding:10px}"
        ".item img{width:100%;height:auto;border-radius:4px}"
        "</style></head><body>"
        "<header><strong>SPA Fixture</strong>"
        "<a id='spa-features' href='/spa-nav/features'>Features</a>"
        "<a id='spa-pricing' href='/spa-nav/pricing'>Pricing</a>"
        "<span id='route'>route:/spa-nav</span></header>"
        f"<main>{cards}</main>"
        "<script>"
        "function wire(id, path){ var el = document.getElementById(id); if(!el) return;"
        "  el.addEventListener('click', function(e){ e.preventDefault(); history.pushState({}, '', path);"
        "  document.getElementById('route').textContent = 'route:' + path; document.title = 'SPA ' + path; }); }"
        "wire('spa-features', '/spa-nav/features'); wire('spa-pricing', '/spa-nav/pricing');"
        "</script></body></html>"
    )


class PreviewCpuFixtureHandler(http.server.BaseHTTPRequestHandler):
    def do_GET(self) -> None:  # noqa: N802
        parsed = urllib.parse.urlsplit(self.path)
        path = parsed.path
        qs = urllib.parse.parse_qs(parsed.query)
        delay_ms = int(qs.get("delay_ms", ["0"])[0] or "0")
        if delay_ms > 0:
            time.sleep(min(delay_ms, 5000) / 1000.0)

        img_match = re.match(r"^/img/card-(\d+)\.png$", path)
        if img_match:
            body = cached_card_png(int(img_match.group(1)))
            self._send(200, "image/png", body)
            return

        if path == "/assets/delayed.css":
            css = b"body{border-top:6px solid #2563eb;} #timer-state{font-weight:700;color:#15803d;}\n"
            self._send(200, "text/css; charset=utf-8", css)
            return

        mode = qs.get("mode", ["default"])[0]
        routes = {
            "/": _page_static_unchanged,
            "/static-unchanged": _page_static_unchanged,
            "/static-images": _page_static_images,
            "/delayed-resources": _page_delayed_resources,
            "/raf-noop": _page_raf_noop,
            "/raf-mutating": _page_raf_mutating,
            "/css-finite": _page_css_finite,
            "/css-infinite": _page_css_infinite,
            "/caret-input": _page_caret_input,
            "/spa-nav": _page_spa_nav,
            "/spa-nav/features": _page_spa_nav,
            "/spa-nav/pricing": _page_spa_nav,
        }
        if path == "/aux-trigger-reduced":
            html = _page_aux_trigger_reduced(mode)
            self._send(200, "text/html; charset=utf-8", html.encode("utf-8"))
            return

        renderer = routes.get(path)
        if renderer is None:
            self._send(404, "text/plain; charset=utf-8", b"not found")
            return
        self._send(200, "text/html; charset=utf-8", renderer().encode("utf-8"))

    def _send(self, code: int, content_type: str, body: bytes) -> None:
        try:
            self.send_response(code)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError):
            return

    def log_message(self, format: str, *args: object) -> None:  # noqa: A002
        return


class FixtureHttpServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def start_fixture_server(host: str = "127.0.0.1", port: int = 0) -> tuple[FixtureHttpServer, str]:
    server = FixtureHttpServer((host, port), PreviewCpuFixtureHandler)
    actual_port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, f"http://{host}:{actual_port}"


def main() -> int:
    parser = argparse.ArgumentParser(description="Run local Preview CPU fixture server.")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=0)
    args = parser.parse_args()
    server, origin = start_fixture_server(args.host, args.port)
    print(f"fixture_origin={origin}", flush=True)
    try:
        while True:
            time.sleep(1.0)
    except KeyboardInterrupt:
        server.shutdown()
        server.server_close()
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
