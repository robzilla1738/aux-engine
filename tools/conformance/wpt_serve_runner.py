#!/usr/bin/env python3
"""Managed WPT `wptserve` session (HTTP, HTTPS, HTTP/2, and test CA).

Starts real `wptserve` servers bound strictly to `127.0.0.1` on ephemeral ports
using WPT's own `tools/serve/serve.py` and `tools/certs/{cacert,web-platform.test}.pem`,
with zero `/etc/hosts` changes and clean teardown on exit.
"""

from __future__ import annotations

import json
import os
import signal
import socket
import ssl
import subprocess
import sys
import threading
from pathlib import Path
from typing import Any
from urllib.request import Request, urlopen

SERVER_BOOTSTRAP = r"""
import contextlib, json, logging, multiprocessing, os, signal, socket, sys, time, uuid

corpus_root = sys.argv[1]
ports = json.loads(sys.argv[2])
tools_dir = os.path.join(corpus_root, "tools")
sys.path.insert(0, tools_dir)
import localpaths  # noqa: F401
from serve import serve
from wptserve import stash

certs_dir = os.path.join(tools_dir, "certs")
ca_cert = os.path.join(certs_dir, "cacert.pem")
host_cert = os.path.join(certs_dir, "web-platform.test.pem")
host_key = os.path.join(certs_dir, "web-platform.test.key")

logger = logging.getLogger("aux-wptserve")
logger.setLevel(logging.WARNING)
handler = logging.StreamHandler(sys.stderr)
logger.addHandler(handler)

override = {
    "browser_host": "web-platform.test",
    "alternate_hosts": {"alt": "not-web-platform.test"},
    "doc_root": corpus_root,
    "ports": {
        "http": [ports["http"], ports["http_alt"]],
        "http-local": [None],
        "http-public": [None],
        "https": [ports["https"], ports["https_alt"]],
        "https-local": [None],
        "https-public": [None],
        "h2": [ports["h2"]],
        "ws": [ports["ws"]],
        "wss": [ports["wss"]],
        "webtransport-h3": [None],
        "websocket-h3": [None],
        "dns": [None],
    },
    "check_subdomains": False,
    "bind_address": True,
    "logging": {
        "level": "warning",
        "suppress_handler_traceback": False,
    },
    "ssl": {
        "type": "pregenerated",
        "encrypt_after_connect": False,
        "pregenerated": {
            "host_key_path": host_key,
            "host_cert_path": host_cert,
            "ca_cert_path": ca_cert,
        },
    },
}

stop = False

def _handle_stop(_signum, _frame):
    global stop
    stop = True

signal.signal(signal.SIGTERM, _handle_stop)
signal.signal(signal.SIGINT, _handle_stop)

def _wait_ports(port_list, timeout_s=10.0):
    deadline = time.monotonic() + timeout_s
    for p in port_list:
        while True:
            try:
                with socket.create_connection(("127.0.0.1", p), timeout=0.25):
                    break
            except OSError:
                if time.monotonic() >= deadline:
                    raise TimeoutError(f"wptserve port {p} did not open within {timeout_s}s")
                time.sleep(0.05)

cfg = serve.ConfigBuilder(logger)
cfg.update(override)
cfg.inject_script = None
mp_context = multiprocessing.get_context("spawn")
with cfg as c:
    routes = serve.get_route_builder(logger, c.aliases, c).get_routes()
    with stash.StashServer(("127.0.0.1", 0), authkey=str(uuid.uuid4()), mp_context=mp_context):
        servers = serve.start_servers(
            logger,
            "127.0.0.1",
            c.ports,
            c.paths,
            routes,
            True,
            c,
            mp_context,
            None,
            h2=True,
            dns=False,
            webtransport_h3=False,
            websocket_h3=False,
        )
        try:
            _wait_ports([ports["http"], ports["http_alt"], ports["https"], ports["https_alt"], ports["h2"]])
            print("__AUX_WPTSERVE_READY__ " + json.dumps({
                "ready": True,
                "http_port": ports["http"],
                "http_alt_port": ports["http_alt"],
                "https_port": ports["https"],
                "https_alt_port": ports["https_alt"],
                "h2_port": ports["h2"],
                "ws_port": ports["ws"],
                "wss_port": ports["wss"],
                "ca_cert": ca_cert,
            }), flush=True)
            while not stop:
                line = sys.stdin.readline()
                if not line:
                    break
        finally:
            for srv in serve.iter_servers(servers):
                with contextlib.suppress(Exception):
                    srv.request_shutdown()
            for srv in serve.iter_servers(servers):
                with contextlib.suppress(Exception):
                    srv.wait(timeout=2)
                if srv.is_alive():
                    with contextlib.suppress(Exception):
                        srv.proc.terminate()
"""


class WptServeError(Exception):
    """Failure starting, probing, or configuring `wptserve`."""


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _find_wpt_python(corpus_root: Path) -> Path:
    candidates = [
        corpus_root.parent / "tools" / "wpt-venv" / "bin" / "python",
        Path(sys.executable),
    ]
    for candidate in candidates:
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate
    raise WptServeError("no executable Python found for wptserve")


def url_for_item(
    item_url: str,
    *,
    is_https: bool,
    is_h2: bool,
    http_port: int,
    https_port: int,
    h2_port: int,
) -> str:
    """Map a manifest URL path (e.g. `/cookies/a.https.html`) to a live `wptserve` URL."""
    path = item_url if item_url.startswith("/") else f"/{item_url}"
    if is_h2:
        return f"https://web-platform.test:{h2_port}{path}"
    if is_https:
        return f"https://web-platform.test:{https_port}{path}"
    return f"http://web-platform.test:{http_port}{path}"


def _probe_http(port: int) -> dict[str, Any]:
    req = Request(
        f"http://127.0.0.1:{port}/common/blank.html",
        headers={"Host": f"web-platform.test:{port}"},
    )
    with urlopen(req, timeout=5) as resp:
        body = resp.read()
        return {"ok": resp.status == 200, "status": int(resp.status), "bytes": len(body)}


def _probe_https(port: int, ca_cert: Path, *, alpn: list[str] | None = None) -> dict[str, Any]:
    ctx = ssl.create_default_context(cafile=str(ca_cert))
    # Python 3.13+ enables VERIFY_X509_STRICT, which rejects WPT's bundled
    # `tools/certs/cacert.pem` because its Basic Constraints extension is not
    # marked critical. Keep full CA signature and hostname verification enabled.
    verify_strict = getattr(ssl, "VERIFY_X509_STRICT", 0)
    if verify_strict:
        ctx.verify_flags &= ~verify_strict
    if alpn:
        ctx.set_alpn_protocols(alpn)
    with socket.create_connection(("127.0.0.1", port), timeout=5) as raw:
        with ctx.wrap_socket(raw, server_hostname="web-platform.test") as tls:
            negotiated = tls.selected_alpn_protocol()
            if alpn == ["h2"]:
                return {"ok": negotiated == "h2", "alpn": negotiated}
            tls.sendall(
                f"GET /common/blank.html HTTP/1.1\r\nHost: web-platform.test:{port}\r\nConnection: close\r\n\r\n".encode("ascii")
            )
            data = tls.recv(4096)
            first_line = data.split(b"\r\n", 1)[0].decode("ascii", errors="replace")
            return {"ok": " 200 " in first_line, "status_line": first_line, "alpn": negotiated}


class WptServeSession:
    """Context-managed live `wptserve` instance serving HTTP, HTTPS, and HTTP/2."""

    def __init__(self, corpus_root: Path, *, python_bin: Path | None = None) -> None:
        self.corpus_root = corpus_root.resolve()
        self.python_bin = python_bin or _find_wpt_python(self.corpus_root)
        self.proc: subprocess.Popen[str] | None = None
        self._drain_threads: list[threading.Thread] = []
        self.http_port = 0
        self.http_alt_port = 0
        self.https_port = 0
        self.https_alt_port = 0
        self.h2_port = 0
        self.ws_port = 0
        self.wss_port = 0
        self.ca_cert = self.corpus_root / "tools" / "certs" / "cacert.pem"

    def __enter__(self) -> WptServeSession:
        self.start()
        return self

    def __exit__(self, _exc_type: Any, _exc: Any, _tb: Any) -> None:
        self.stop()

    def start(self) -> dict[str, Any]:
        certs_dir = self.corpus_root / "tools" / "certs"
        for name in ("cacert.pem", "web-platform.test.pem", "web-platform.test.key"):
            if not (certs_dir / name).is_file():
                raise WptServeError(f"missing WPT cert file: {certs_dir / name}")
        ports = {
            "http": _free_port(),
            "http_alt": _free_port(),
            "https": _free_port(),
            "https_alt": _free_port(),
            "h2": _free_port(),
            "ws": _free_port(),
            "wss": _free_port(),
        }
        kwargs: dict[str, Any] = {
            "stdin": subprocess.PIPE,
            "stdout": subprocess.PIPE,
            "stderr": subprocess.PIPE,
            "text": True,
        }
        if os.name == "posix":
            kwargs["start_new_session"] = True
        self.proc = subprocess.Popen(
            [str(self.python_bin), "-B", "-c", SERVER_BOOTSTRAP, str(self.corpus_root), json.dumps(ports)],
            **kwargs,
        )
        assert self.proc.stdout is not None
        marker = "__AUX_WPTSERVE_READY__ "
        ready_line = ""
        for line in self.proc.stdout:
            if line.startswith(marker):
                ready_line = line[len(marker):].strip()
                break
        if not ready_line:
            stderr = self.proc.stderr.read() if self.proc.stderr is not None else ""
            self.stop()
            raise WptServeError(f"wptserve failed to start: {stderr.strip()[-1000:]}")
        try:
            info = json.loads(ready_line)
        except json.JSONDecodeError as err:
            self.stop()
            raise WptServeError(f"wptserve emitted invalid startup line: {ready_line[:200]}") from err
        self.http_port = int(info["http_port"])
        self.http_alt_port = int(info["http_alt_port"])
        self.https_port = int(info["https_port"])
        self.https_alt_port = int(info["https_alt_port"])
        self.h2_port = int(info["h2_port"])
        self.ws_port = int(info["ws_port"])
        self.wss_port = int(info["wss_port"])
        self.ca_cert = Path(str(info["ca_cert"]))
        for pipe in (self.proc.stdout, self.proc.stderr):
            if pipe is not None:
                thread = threading.Thread(
                    target=lambda stream=pipe: [None for _ in stream],
                    daemon=True,
                )
                thread.start()
                self._drain_threads.append(thread)
        return info

    def probe(self) -> dict[str, Any]:
        http = _probe_http(self.http_port)
        https = _probe_https(self.https_port, self.ca_cert)
        h2 = _probe_https(self.h2_port, self.ca_cert, alpn=["h2"])
        return {
            "available": bool(http["ok"] and https["ok"] and h2["ok"]),
            "http": http,
            "https": https,
            "h2": h2,
            "http_port": self.http_port,
            "https_port": self.https_port,
            "h2_port": self.h2_port,
            "ca_cert": str(self.ca_cert),
        }

    def runner_args(self) -> list[str]:
        return [
            "--wptserve-http-port",
            str(self.http_port),
            "--wptserve-http-alt-port",
            str(self.http_alt_port),
            "--wptserve-https-port",
            str(self.https_port),
            "--wptserve-https-alt-port",
            str(self.https_alt_port),
            "--wptserve-h2-port",
            str(self.h2_port),
            "--wptserve-ca",
            str(self.ca_cert),
        ]

    def stop(self) -> None:
        proc = self.proc
        self.proc = None
        self._drain_threads.clear()
        if proc is None:
            return
        for stream in (proc.stdin, proc.stdout, proc.stderr):
            if stream is not None:
                try:
                    stream.close()
                except OSError:
                    pass
        if proc.poll() is None:
            if os.name == "posix":
                try:
                    os.killpg(proc.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
            else:
                proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                if os.name == "posix":
                    try:
                        os.killpg(proc.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                else:
                    proc.kill()
                proc.wait(timeout=5)
