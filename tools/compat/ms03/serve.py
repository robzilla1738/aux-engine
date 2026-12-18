#!/usr/bin/env python3
"""Deterministic local HTTP fixture server for Moonshot 03 qualification (node Q).

Serves a small, fixed route table so latency and lifecycle measurements never
depend on the network. Every response is byte-stable, every route is
content-length delimited (no chunked transfer races), and the server records
request arrival / flush timestamps so a harness can separate origin time from
engine time.

Usage:
    python3 serve.py --port 0 --print-port
    python3 serve.py --port 8731 --block-seconds 3   # slow stylesheet route

Routes:
    /            redirect-free control page (static)
    /alt         second distinct document (same origin)
    /tall        tall scrolling document
    /form        text input that echoes typed value
    /spin        page whose script never returns (after first paint)
    /spin-late   700 ms delay, then a blocking script
    /slow.css    stylesheet delayed by --block-seconds
    /slow.js     module delayed by --block-seconds
    /frames      content that mutates 30 times over ~1 s (motion fixture)
    /quiet       static page with no timers (idle fixture)
"""

from __future__ import annotations

import argparse
import json
import threading
import time
from dataclasses import dataclass, field
from http import server as http_server
from pathlib import Path
from typing import Any

CONTENT_TYPE = "text/html; charset=utf-8"

BASE_STYLE = (
    "body{font:16px -apple-system,system-ui,sans-serif;margin:0;padding:24px;"
    "color:#101418;background:#ffffff}"
    "h1{font-size:26px;margin:0 0 12px}"
    ".box{width:320px;height:180px;background:#2a6df4;color:#fff;"
    "display:grid;place-items:center;border-radius:10px}"
    "section{height:420px;border-bottom:2px solid #d7dde5;padding:12px}"
    "section:nth-child(odd){background:#eef4ff}"
    "input{font-size:20px;padding:8px;width:420px}"
    "#echo{margin-top:14px;font-size:18px}"
    "#tick{font-size:44px;font-weight:700}"
)


def page(title: str, body: str, script: str = "") -> bytes:
    head = (
        "<!doctype html><html><head><meta charset=\"utf-8\">"
        f"<title>{title}</title><style>{BASE_STYLE}</style></head><body>{body}"
    )
    tail = f"<script>{script}</script></body></html>" if script else "</body></html>"
    return (head + tail).encode()


CONTROL = page(
    "ms03 control",
    '<h1 id="h">ms03 control</h1><div class="box" id="box">CONTROL</div>'
    "<p>Static control document. No timers, no animation.</p>",
)

ALT = page(
    "ms03 alt",
    '<h1 id="h">ms03 alt</h1><div class="box" id="box" style="background:#c2410c">ALT</div>'
    "<p>Second distinct document on the same origin.</p>",
)

TALL = page(
    "ms03 tall",
    "".join(f'<section id="s{i}">SECTION {i}</section>' for i in range(1, 13)),
)

FORM = page(
    "ms03 form",
    '<h1 id="h">ms03 form</h1><input id="f" type="text" placeholder="type here">'
    '<p id="echo">echo:</p>',
    "const f=document.getElementById('f');"
    "f.addEventListener('input',()=>{document.getElementById('echo').textContent='echo:'+f.value;});",
)

SPIN = page(
    "ms03 spin",
    '<h1 id="h">ms03 spin</h1><div class="box" id="box">SPIN</div><p id="after">not reached</p>',
    "while (true) { Math.sqrt(1234567); }",
)

SPIN_LATE = page(
    "ms03 spin-late",
    '<h1 id="h">ms03 spin-late</h1><div class="box" id="box">SPIN-LATE</div>',
    "setTimeout(() => { while (true) { Math.sqrt(99); } }, 700);",
)

BUSY_MS = 2000

BUSY = page(
    "ms03 busy",
    '<h1 id="h">ms03 busy</h1><div class="box" id="box">BUSY</div><p>blocks 2 s after paint</p>',
    "setTimeout(() => { const end = performance.now() + 2000; "
    "while (performance.now() < end) { Math.sqrt(7); } }, 400);",
)

FRAMES = page(
    "ms03 frames",
    '<h1 id="h">ms03 frames</h1><div id="tick">0</div><p>mutates over ~1s</p>',
    "let n=0;const t=document.getElementById('tick');"
    "const id=setInterval(()=>{n++;t.textContent=String(n);"
    "t.style.color=(n%2)?'#2a6df4':'#c2410c';if(n>=30)clearInterval(id);},33);",
)

LOADING = ((
    "<!doctype html><html><head><meta charset=\"utf-8\"><title>ms03 loading</title>"
    "<link rel=stylesheet href=/slow.css></head><body><h1 id=\"h\">ms03 loading</h1>"
    "<div class=\"box\" id=\"box\">LOADING</div><p>stylesheets and a module are still arriving</p>"
    "<script type=module src=/slow.js></script></body></html>"
).encode())

QUIET = page(
    "ms03 quiet",
    '<h1 id="h">ms03 quiet</h1><div class="box" id="box">QUIET</div>'
    "<p>Static idle document. No timers.</p>",
)


@dataclass
class Recorder:
    """Arrival and flush timestamps per request, for origin/engine separation."""

    records: list[dict[str, Any]] = field(default_factory=list)
    lock: threading.Lock = field(default_factory=threading.Lock)

    def record(self, path: str, arrived: float, flushed: float) -> None:
        with self.lock:
            self.records.append(
                {"path": path, "t_arrive_s": arrived, "t_flush_s": flushed,
                 "server_ms": round((flushed - arrived) * 1000.0, 3)}
            )

    def snapshot(self) -> list[dict[str, Any]]:
        with self.lock:
            return list(self.records)


class Handler(http_server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    recorder: Recorder
    block_seconds: float

    def log_message(self, *_args: object) -> None:  # noqa: D102 - silence stdlib logging
        pass

    def handle_error(self, *_args: object) -> None:
        """The engine drops keep-alive sockets at teardown; that is not a failure."""
        pass

    def _send(self, body: bytes, ctype: str = CONTENT_TYPE, status: int = 200) -> None:
        arrived = time.monotonic()
        if self.path.startswith("/slow.") and self.block_seconds > 0:
            time.sleep(self.block_seconds)
        self.send_response(status)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)
        self.wfile.flush()
        self.recorder.record(self.path, arrived, time.monotonic())

    def do_GET(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler contract
        path = self.path.split("?", 1)[0]
        if path in ("/", "/index.html"):
            return self._send(CONTROL)
        if path == "/alt":
            return self._send(ALT)
        if path == "/tall":
            return self._send(TALL)
        if path == "/form":
            return self._send(FORM)
        if path == "/spin":
            return self._send(SPIN)
        if path == "/spin-late":
            return self._send(SPIN_LATE)
        if path == "/busy":
            return self._send(BUSY)
        if path == "/frames":
            return self._send(FRAMES)
        if path == "/quiet":
            return self._send(QUIET)
        if path == "/loading":
            return self._send(LOADING)
        if path == "/slow.css":
            return self._send(b"body{padding:26px}", "text/css; charset=utf-8")
        if path == "/slow.js":
            return self._send(b"window.__slow=1;", "text/javascript; charset=utf-8")
        if path == "/healthz":
            return self._send(b'{"ok":true}', "application/json")
        if path == "/records":
            return self._send(json.dumps(self.recorder.snapshot()).encode(), "application/json")
        return self._send(b"not found", "text/plain; charset=utf-8", 404)


class FixtureServer:
    """Context manager owning one ephemeral-port fixture server."""

    def __init__(self, block_seconds: float = 0.0) -> None:
        self.recorder = Recorder()
        handler = type(
            "BoundHandler",
            (Handler,),
            {"recorder": self.recorder, "block_seconds": block_seconds},
        )
        self._httpd = http_server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
        self._httpd.daemon_threads = True
        self._thread = threading.Thread(target=self._httpd.serve_forever, daemon=True)
        self.port = self._httpd.server_address[1]

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def __enter__(self) -> FixtureServer:
        self._thread.start()
        return self

    def __exit__(self, *_exc: object) -> None:
        self._httpd.shutdown()
        self._httpd.server_close()
        self._thread.join(timeout=5)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=0)
    parser.add_argument("--block-seconds", type=float, default=0.0)
    parser.add_argument("--print-port", action="store_true")
    parser.add_argument("--records", type=Path, default=None)
    args = parser.parse_args()

    recorder = Recorder()
    handler = type(
        "BoundHandler", (Handler,), {"recorder": recorder, "block_seconds": args.block_seconds}
    )
    httpd = http_server.ThreadingHTTPServer(("127.0.0.1", args.port), handler)
    httpd.daemon_threads = True
    if args.print_port:
        print(httpd.server_address[1], flush=True)
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        if args.records is not None:
            args.records.write_text(json.dumps(recorder.snapshot(), indent=2), encoding="utf-8")
        httpd.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
