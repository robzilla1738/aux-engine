#!/usr/bin/env python3
"""Deterministic local HTTP fixture server for Moonshot 02 Node Q timings and 12-tab soak.

Records monotonic server-side arrival and handling timestamps per request so the
qualification runner cleanly separates DNS, local server handling, and engine render time.
"""

from __future__ import annotations

import dataclasses
import http.server
import socketserver
import threading
import time
import urllib.parse
from typing import Any

# Tiny valid 1x1 PNG bytes for deterministic local image subresources.
PNG_1X1 = (
    b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01"
    b"\x08\x02\x00\x00\x00\x90wS\xde\x00\x00\x00\x0cIDATx\x9cc\xf8\xcf\xc0"
    b"\x00\x00\x03\x01\x01\x00\x18\xdd\x8d\xb0\x00\x00\x00\x00IEND\xaeB`\x82"
)

STYLE_CSS = """
:root { color-scheme: light; font-family: -apple-system, BlinkMacSystemFont, sans-serif; }
body { margin: 0; padding: 24px 32px; background: #f8fafc; color: #0f172a; line-height: 1.55; }
header { display: flex; gap: 16px; align-items: center; padding-bottom: 16px; border-bottom: 1px solid #cbd5e1; }
nav a { color: #1d4ed8; text-decoration: none; font-weight: 600; margin-right: 12px; }
main { max-width: 820px; margin-top: 20px; }
.card { background: #ffffff; border: 1px solid #e2e8f0; border-radius: 8px; padding: 16px; margin-bottom: 16px; }
input[type="text"], textarea { padding: 8px 10px; border: 1px solid #94a3b8; border-radius: 6px; width: 320px; }
"""

APP_JS = """
document.addEventListener("DOMContentLoaded", () => {
  const el = document.getElementById("js-status");
  if (el) el.textContent = "hydrated-ok";
});
"""


@dataclasses.dataclass(frozen=True)
class ServerRequestRecord:
    path: str
    started_mono_s: float
    server_ms: float
    status: int


def _render_home_html() -> str:
    paragraphs = "".join(
        f"<section class='card'><h2>Section {i}</h2>"
        f"<p>Deterministic Moonshot 02 qualification fixture paragraph {i} with local "
        f"stylesheet, script, and image resources for repeatable cold and warm timing.</p></section>"
        for i in range(1, 9)
    )
    return (
        "<!doctype html><html lang='en'><head><meta charset='utf-8'>"
        "<title>Aux Moonshot 02 Local Fixture</title>"
        "<link rel='stylesheet' href='/style.css'>"
        "<script src='/app.js' defer></script>"
        "</head><body>"
        "<header><h1>Moonshot 02 Local Fixture</h1>"
        "<nav><a href='/page-2'>Page Two</a><a href='/page-3'>Page Three</a>"
        "<a href='/forms'>Forms</a><a href='/progressive'>Progressive</a></nav></header>"
        "<main><p id='js-status'>pending</p><img src='/pixel.png' width='24' height='24' alt='badge'>"
        f"{paragraphs}</main></body></html>"
    )


def _render_subpage_html(title: str, next_href: str, next_label: str) -> str:
    cards = "".join(
        f"<div class='card'><h3>{title} Item {i}</h3>"
        f"<p>Structured local document content block {i} verifying scrolling, layout, "
        f"history navigation, and steady memory footprint over long sessions.</p></div>"
        for i in range(1, 10)
    )
    return (
        f"<!doctype html><html lang='en'><head><meta charset='utf-8'><title>{title}</title>"
        "<link rel='stylesheet' href='/style.css'></head><body>"
        f"<header><h1>{title}</h1><nav><a href='/'>Home</a>"
        f"<a href='{next_href}'>{next_label}</a><a href='/forms'>Forms</a></nav></header>"
        f"<main>{cards}</main></body></html>"
    )


def _render_forms_html() -> str:
    return (
        "<!doctype html><html lang='en'><head><meta charset='utf-8'>"
        "<title>Moonshot 02 Forms</title><link rel='stylesheet' href='/style.css'></head><body>"
        "<header><h1>Interactive Forms Fixture</h1>"
        "<nav><a href='/'>Home</a><a href='/page-2'>Page Two</a></nav></header>"
        "<main><form class='card'><label for='q'>Search Query</label><br>"
        "<input id='q' name='q' type='text' placeholder='Type synthetic text'>"
        "<p>Controlled synthetic input page for soak typing and focus stability verification.</p>"
        "</form></main></body></html>"
    )


def _render_progressive_html() -> str:
    return (
        "<!doctype html><html lang='en'><head><meta charset='utf-8'>"
        "<title>Moonshot 02 Progressive</title><link rel='stylesheet' href='/style.css'></head><body>"
        "<header><h1>Progressive Load Fixture</h1><nav><a href='/'>Home</a></nav></header>"
        "<main class='card'><p>Critical HTML and stylesheet content available immediately before "
        "delayed image resources complete.</p>"
        "<img src='/slow-img.png?delay_ms=250' width='48' height='48' alt='delayed'></main></body></html>"
    )


def _render_warm_trial_html(trial: int, total: int) -> str:
    next_href = f"/warm?trial={trial + 1}" if trial + 1 < total else "/warm-end"
    next_label = f"WarmNext{trial + 1}" if trial + 1 < total else "WarmDone"
    return (
        f"<!doctype html><html lang='en'><head><meta charset='utf-8'>"
        f"<title>Warm Trial {trial}</title><link rel='stylesheet' href='/style.css'></head><body>"
        f"<header><h1>Warm Trial {trial} of {total}</h1>"
        f"<nav><a href='{next_href}'>{next_label}</a></nav></header>"
        f"<main class='card'><p>Controlled warm navigation trial {trial} validating cached "
        f"stylesheet reuse and fast same-origin navigation latency.</p></main></body></html>"
    )


def _render_warm_end_html() -> str:
    return (
        "<!doctype html><html lang='en'><head><meta charset='utf-8'>"
        "<title>Warm Complete</title><link rel='stylesheet' href='/style.css'></head><body>"
        "<main class='card'><h1>Warm Trials Complete</h1>"
        "<p>All controlled warm navigation trials completed cleanly.</p></main></body></html>"
    )


class ThreadedFixtureServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, addr: tuple[str, int]) -> None:
        self._lock = threading.Lock()
        self._records: list[ServerRequestRecord] = []
        super().__init__(addr, FixtureRequestHandler)

    def record_request(self, rec: ServerRequestRecord) -> None:
        with self._lock:
            self._records.append(rec)

    def get_records_since(self, since_mono_s: float) -> list[ServerRequestRecord]:
        with self._lock:
            return [r for r in self._records if r.started_mono_s >= since_mono_s]

    def reset_records(self) -> None:
        with self._lock:
            self._records.clear()


class FixtureRequestHandler(http.server.BaseHTTPRequestHandler):
    server: ThreadedFixtureServer  # type: ignore[assignment]

    def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
        return

    def _send(self, status: int, content_type: str, body: bytes, started: float) -> None:
        elapsed_ms = (time.monotonic() - started) * 1000.0
        self.server.record_request(
            ServerRequestRecord(
                path=self.path,
                started_mono_s=started,
                server_ms=round(elapsed_ms, 3),
                status=status,
            )
        )
        try:
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "public, max-age=300")
            self.send_header("X-Server-Time-Ms", f"{elapsed_ms:.3f}")
            self.end_headers()
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_GET(self) -> None:  # noqa: N802
        started = time.monotonic()
        parsed = urllib.parse.urlsplit(self.path)
        query = urllib.parse.parse_qs(parsed.query)
        route = parsed.path

        if route == "/":
            self._send(200, "text/html; charset=utf-8", _render_home_html().encode(), started)
        elif route == "/page-2":
            html = _render_subpage_html("Page Two", "/page-3", "Page Three")
            self._send(200, "text/html; charset=utf-8", html.encode(), started)
        elif route == "/page-3":
            html = _render_subpage_html("Page Three", "/", "Home")
            self._send(200, "text/html; charset=utf-8", html.encode(), started)
        elif route == "/forms":
            self._send(200, "text/html; charset=utf-8", _render_forms_html().encode(), started)
        elif route == "/progressive":
            self._send(200, "text/html; charset=utf-8", _render_progressive_html().encode(), started)
        elif route == "/warm":
            trial = int(query.get("trial", ["0"])[0])
            total = int(query.get("total", ["30"])[0])
            html = _render_warm_trial_html(trial, total)
            self._send(200, "text/html; charset=utf-8", html.encode(), started)
        elif route == "/warm-end":
            self._send(200, "text/html; charset=utf-8", _render_warm_end_html().encode(), started)
        elif route == "/style.css":
            self._send(200, "text/css; charset=utf-8", STYLE_CSS.encode(), started)
        elif route == "/app.js":
            self._send(200, "application/javascript; charset=utf-8", APP_JS.encode(), started)
        elif route == "/pixel.png":
            self._send(200, "image/png", PNG_1X1, started)
        elif route == "/slow-img.png":
            delay_ms = min(2000, max(0, int(query.get("delay_ms", ["250"])[0])))
            if delay_ms > 0:
                time.sleep(delay_ms / 1000.0)
            self._send(200, "image/png", PNG_1X1, started)
        else:
            self._send(404, "text/plain; charset=utf-8", b"not found", started)


class LocalFixtureContext:
    def __init__(self) -> None:
        self.server = ThreadedFixtureServer(("127.0.0.1", 0))
        self.port = int(self.server.server_address[1])
        self.base_url = f"http://127.0.0.1:{self.port}"
        self._thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    def __enter__(self) -> LocalFixtureContext:
        self._thread.start()
        return self

    def __exit__(self, *_exc: object) -> None:
        self.server.shutdown()
        self.server.server_close()
        self._thread.join(timeout=5.0)
