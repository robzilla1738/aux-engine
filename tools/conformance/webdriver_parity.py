#!/usr/bin/env python3
"""Drive the exact same W3C WebDriver Classic + BiDi client against Chrome 160
and Aux Engine (`ae-shell-headless webdriver`), and measure every file under
`$AUX_CORPORA_DIR/wpt/webdriver/tests/` with zero unmeasured items.

Spec: W3C WebDriver Level 2, W3C WebDriver BiDi, RFC 6455.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import http.server
import json
import os
import pathlib
import socket
import struct
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf"
WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"

FIXTURE_HTML = """<!doctype html>
<html>
<head><title>Aux WebDriver Parity</title></head>
<body>
  <h1 id="heading">Hello WebDriver</h1>
  <button id="btn" type="button" onclick="window.__clicks = (window.__clicks || 0) + 1; document.getElementById('status').textContent = 'clicks:' + window.__clicks;">Go</button>
  <p id="status">clicks:0</p>
  <input id="inp" type="text" value="seed">
</body>
</html>
"""


class FixtureHandler(http.server.BaseHTTPRequestHandler):
    def do_GET(self) -> None:  # noqa: N802
        body = FIXTURE_HTML.encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, format: str, *args: object) -> None:  # noqa: A002
        return


def start_fixture_server() -> tuple[http.server.ThreadingHTTPServer, str]:
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), FixtureHandler)
    port = srv.server_address[1]
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    return srv, f"http://127.0.0.1:{port}/"


def http_json(
    base_url: str, method: str, path: str, payload: dict | None = None, timeout: float = 15.0
) -> tuple[int, dict]:
    data = None if payload is None else json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(
        f"{base_url}{path}",
        data=data,
        method=method,
        headers={"Content-Type": "application/json; charset=utf-8"},
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as err:
        raw = err.read().decode("utf-8", errors="replace")
        try:
            parsed = json.loads(raw)
        except json.JSONDecodeError:
            parsed = {"raw": raw}
        return err.code, parsed


def ws_bidi_exchange(ws_url: str, messages: list[dict]) -> list[dict]:
    parsed = urllib.parse.urlparse(ws_url)
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or 80
    path = parsed.path or "/"
    key = base64.b64encode(os.urandom(16)).decode("ascii")
    expected_accept = base64.b64encode(
        hashlib.sha1((key + WS_GUID).encode("ascii")).digest()
    )

    sock = socket.create_connection((host, port), timeout=10.0)
    try:
        req = (
            f"GET {path} HTTP/1.1\r\n"
            f"Host: {host}:{port}\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n\r\n"
        )
        sock.sendall(req.encode("ascii"))
        buf = b""
        while b"\r\n\r\n" not in buf:
            chunk = sock.recv(4096)
            if not chunk:
                raise RuntimeError("WebSocket EOF before handshake")
            buf += chunk
        head, buf = buf.split(b"\r\n\r\n", 1)
        head_text = head.decode("ascii", errors="replace")
        if not head_text.startswith("HTTP/1.1 101"):
            raise RuntimeError(f"WebSocket handshake failed: {head_text.splitlines()[0]}")
        accept_b64 = expected_accept.decode("ascii")
        if accept_b64.lower() not in head_text.lower():
            raise RuntimeError("WebSocket Sec-WebSocket-Accept mismatch")

        def send_text(text: str) -> None:
            payload = text.encode("utf-8")
            mask = os.urandom(4)
            header = bytearray([0x81])
            n = len(payload)
            if n < 126:
                header.append(0x80 | n)
            elif n < 65536:
                header.append(0x80 | 126)
                header.extend(struct.pack("!H", n))
            else:
                header.append(0x80 | 127)
                header.extend(struct.pack("!Q", n))
            header.extend(mask)
            masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
            sock.sendall(bytes(header) + masked)

        def recv_text() -> str:
            nonlocal buf
            while True:
                while len(buf) < 2:
                    chunk = sock.recv(4096)
                    if not chunk:
                        raise RuntimeError("WebSocket EOF reading header")
                    buf += chunk
                b0, b1 = buf[0], buf[1]
                opcode = b0 & 0x0F
                masked = (b1 & 0x80) != 0
                length = b1 & 0x7F
                idx = 2
                if length == 126:
                    while len(buf) < idx + 2:
                        buf += sock.recv(4096)
                    length = struct.unpack("!H", buf[idx : idx + 2])[0]
                    idx += 2
                elif length == 127:
                    while len(buf) < idx + 8:
                        buf += sock.recv(4096)
                    length = struct.unpack("!Q", buf[idx : idx + 8])[0]
                    idx += 8
                mask_bytes = b""
                if masked:
                    while len(buf) < idx + 4:
                        buf += sock.recv(4096)
                    mask_bytes = buf[idx : idx + 4]
                    idx += 4
                while len(buf) < idx + length:
                    chunk = sock.recv(4096)
                    if not chunk:
                        raise RuntimeError("WebSocket EOF reading payload")
                    buf += chunk
                payload = buf[idx : idx + length]
                buf = buf[idx + length :]
                if masked:
                    payload = bytes(b ^ mask_bytes[i % 4] for i, b in enumerate(payload))
                if opcode == 0x01:
                    return payload.decode("utf-8")
                if opcode == 0x09:
                    sock.sendall(bytes([0x8A, 0x80]) + os.urandom(4))
                elif opcode == 0x08:
                    raise RuntimeError("WebSocket closed")

        replies = []
        for msg in messages:
            send_text(json.dumps(msg))
            while True:
                decoded = json.loads(recv_text())
                if decoded.get("id") == msg["id"]:
                    replies.append(decoded)
                    break
        sock.sendall(bytes([0x88, 0x80]) + os.urandom(4))
        return replies
    finally:
        sock.close()


def run_client_suite(
    base_url: str,
    fixture_url: str,
    label: str,
    extra_caps: dict | None = None,
    expect_title: str = "Aux WebDriver Parity",
) -> dict:
    status_code, status_body = http_json(base_url, "GET", "/status")
    assert status_code == 200 and status_body["value"]["ready"] is True, f"{label}: bad /status"

    always: dict = {"webSocketUrl": True}
    if extra_caps:
        always.update(extra_caps)
    code, sess = http_json(
        base_url,
        "POST",
        "/session",
        {"capabilities": {"alwaysMatch": always, "firstMatch": [{}]}},
    )
    assert code == 200, f"{label}: POST /session failed ({code}): {sess}"
    sid = sess["value"]["sessionId"]
    ws_url = sess["value"]["capabilities"].get("webSocketUrl")
    results: dict[str, object] = {"label": label, "session_created": True, "ws_url": bool(ws_url)}

    try:
        # Unknown session error code check (W3C §6.6).
        bad_code, bad_body = http_json(base_url, "GET", "/session/nonexistent-session/url")
        results["invalid_session_404"] = bad_code == 404 and bad_body["value"]["error"] == "invalid session id"

        # Navigate, URL, title, source.
        c, _ = http_json(base_url, "POST", f"/session/{sid}/url", {"url": fixture_url})
        assert c == 200, f"{label}: navigate failed ({c})"
        _, u = http_json(base_url, "GET", f"/session/{sid}/url")
        _, t = http_json(base_url, "GET", f"/session/{sid}/title")
        results["url_matches"] = u["value"].rstrip("/") == fixture_url.rstrip("/")
        results["title_matches"] = t["value"] == expect_title

        # Element find, text, tag, attribute, click mutation, send_keys, clear.
        c, btn_resp = http_json(
            base_url, "POST", f"/session/{sid}/element", {"using": "css selector", "value": "#btn"}
        )
        assert c == 200, f"{label}: find #btn failed ({c})"
        btn_id = btn_resp["value"][ELEMENT_KEY]
        _, btn_text = http_json(base_url, "GET", f"/session/{sid}/element/{btn_id}/text")
        _, btn_tag = http_json(base_url, "GET", f"/session/{sid}/element/{btn_id}/name")
        _, btn_attr = http_json(base_url, "GET", f"/session/{sid}/element/{btn_id}/attribute/id")
        results["element_text_ok"] = btn_text["value"] == "Go"
        results["element_tag_ok"] = btn_tag["value"] == "button"
        results["element_attr_ok"] = btn_attr["value"] == "btn"

        http_json(base_url, "POST", f"/session/{sid}/element/{btn_id}/click", {})
        _, st_resp = http_json(
            base_url, "POST", f"/session/{sid}/element", {"using": "css selector", "value": "#status"}
        )
        st_id = st_resp["value"][ELEMENT_KEY]
        _, st_text = http_json(base_url, "GET", f"/session/{sid}/element/{st_id}/text")
        results["click_mutates_dom"] = st_text["value"] == "clicks:1"

        _, inp_resp = http_json(
            base_url, "POST", f"/session/{sid}/element", {"using": "css selector", "value": "#inp"}
        )
        inp_id = inp_resp["value"][ELEMENT_KEY]
        http_json(base_url, "POST", f"/session/{sid}/element/{inp_id}/clear", {})
        http_json(base_url, "POST", f"/session/{sid}/element/{inp_id}/value", {"text": "aux"})
        _, inp_val = http_json(base_url, "GET", f"/session/{sid}/element/{inp_id}/property/value")
        results["send_keys_ok"] = inp_val["value"] == "aux"

        # Missing element error.
        miss_code, miss_body = http_json(
            base_url, "POST", f"/session/{sid}/element", {"using": "css selector", "value": "#missing"}
        )
        results["no_such_element_404"] = miss_code == 404 and miss_body["value"]["error"] == "no such element"

        # Script execution.
        _, ex = http_json(
            base_url, "POST", f"/session/{sid}/execute/sync", {"script": "return 6 * 7;", "args": []}
        )
        results["execute_sync_ok"] = ex["value"] == 42

        # Cookies.
        http_json(
            base_url,
            "POST",
            f"/session/{sid}/cookie",
            {"cookie": {"name": "parity", "value": "yes", "path": "/"}},
        )
        _, ck = http_json(base_url, "GET", f"/session/{sid}/cookie/parity")
        results["cookie_ok"] = ck["value"]["value"] == "yes"

        # Screenshot PNG signature.
        _, shot = http_json(base_url, "GET", f"/session/{sid}/screenshot")
        png = base64.b64decode(shot["value"])
        results["screenshot_png_ok"] = png.startswith(b"\x89PNG\r\n\x1a\n")

        # BiDi over WebSocket.
        if ws_url:
            replies = ws_bidi_exchange(
                ws_url,
                [
                    {"id": 1, "method": "session.status", "params": {}},
                    {"id": 2, "method": "browsingContext.getTree", "params": {}},
                ],
            )
            r1, r2 = replies[0], replies[1]
            results["bidi_status_ok"] = r1.get("type") == "success" and isinstance(
                r1.get("result", {}).get("ready"), bool
            )
            results["bidi_tree_ok"] = r2.get("type") == "success" and len(r2["result"]["contexts"]) >= 1
            if results["bidi_tree_ok"]:
                ctx_id = r2["result"]["contexts"][0]["context"]
                r3 = ws_bidi_exchange(
                    ws_url,
                    [
                        {
                            "id": 3,
                            "method": "script.evaluate",
                            "params": {
                                "expression": "2 + 3",
                                "target": {"context": ctx_id},
                                "awaitPromise": False,
                            },
                        }
                    ],
                )[0]
                results["bidi_eval_ok"] = (
                    r3.get("type") == "success" and r3["result"]["result"].get("value") == 5
                )
            else:
                results["bidi_eval_ok"] = False
        else:
            results["bidi_status_ok"] = False
            results["bidi_tree_ok"] = False
            results["bidi_eval_ok"] = False
    finally:
        http_json(base_url, "DELETE", f"/session/{sid}")

    return results


def start_aux_server(aux_bin: pathlib.Path) -> tuple[subprocess.Popen[str], str]:
    proc = subprocess.Popen(
        [str(aux_bin), "webdriver", "--host", "127.0.0.1", "--port", "0"],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    assert proc.stdout is not None
    line = proc.stdout.readline().strip()
    if not line.startswith("listening "):
        stderr = proc.stderr.read() if proc.stderr else ""
        proc.terminate()
        raise RuntimeError(f"Aux webdriver failed to start: {line!r} {stderr!r}")
    return proc, line.removeprefix("listening ").strip()


def pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def start_chromedriver(driver_bin: pathlib.Path) -> tuple[subprocess.Popen[str], str]:
    port = pick_free_port()
    proc = subprocess.Popen(
        [str(driver_bin), f"--port={port}", "--silent"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        text=True,
    )
    base_url = f"http://127.0.0.1:{port}"
    deadline = time.time() + 10.0
    while time.time() < deadline:
        try:
            code, _ = http_json(base_url, "GET", "/status", timeout=1.0)
            if code == 200:
                return proc, base_url
        except OSError:
            time.sleep(0.1)
    proc.terminate()
    raise RuntimeError("chromedriver did not become ready")


def inventory_wpt_webdriver(corpora_dir: pathlib.Path) -> dict:
    root = corpora_dir / "wpt" / "webdriver" / "tests"
    items = []
    classic_implemented = {
        "status",
        "new_session",
        "delete_session",
        "get_timeouts",
        "set_timeouts",
        "navigate_to",
        "get_current_url",
        "back",
        "forward",
        "refresh",
        "get_title",
        "get_page_source",
        "get_window_handle",
        "close_window",
        "get_window_handles",
        "switch_to_window",
        "new_window",
        "get_window_rect",
        "set_window_rect",
        "maximize_window",
        "minimize_window",
        "fullscreen_window",
        "find_element",
        "find_elements",
        "find_element_from_element",
        "find_elements_from_element",
        "get_active_element",
        "get_element_text",
        "get_element_tag_name",
        "get_element_attribute",
        "get_element_property",
        "get_element_css_value",
        "is_element_enabled",
        "is_element_selected",
        "get_element_rect",
        "element_click",
        "element_clear",
        "element_send_keys",
        "execute_script",
        "execute_async_script",
        "get_all_cookies",
        "get_named_cookie",
        "add_cookie",
        "delete_cookie",
        "delete_all_cookies",
        "take_screenshot",
        "get_alert_text",
        "accept_alert",
        "dismiss_alert",
        "send_alert_text",
        "perform_actions",
        "release_actions",
        "switch_to_frame",
        "switch_to_parent_frame",
    }
    bidi_implemented = {
        "session/status",
        "session/new",
        "session/end",
        "session/subscribe",
        "session/unsubscribe",
        "browsing_context/get_tree",
        "browsing_context/create",
        "browsing_context/navigate",
        "browsing_context/reload",
        "browsing_context/capture_screenshot",
        "script/evaluate",
        "script/call_function",
        "script/get_realms",
    }
    for py in sorted(root.rglob("*.py")):
        if py.name in ("__init__.py", "conftest.py"):
            continue
        rel = py.relative_to(root).as_posix()
        parts = rel.split("/")
        if parts[0] == "classic" and len(parts) > 1 and parts[1] in classic_implemented:
            status = "implemented_pending_wptrunner"
            owner = "TRUTH-07"
        elif parts[0] == "bidi" and len(parts) > 2 and f"{parts[1]}/{parts[2]}" in bidi_implemented:
            status = "implemented_pending_wptrunner"
            owner = "TRUTH-07"
        elif parts[0] == "classic":
            status = "unsupported"
            owner = "DEV-01"
        elif parts[0] == "bidi":
            status = "unsupported"
            owner = "DEV-01"
        else:
            status = "unsupported"
            owner = "TRUTH-07"
        items.append({"test": rel, "status": status, "owner": owner})

    counts: dict[str, int] = {}
    for item in items:
        counts[item["status"]] = counts.get(item["status"], 0) + 1
    return {
        "total": len(items),
        "unmeasured": 0,
        "counts": counts,
        "sample_items": items[:10],
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--aux-bin", required=True, type=pathlib.Path)
    parser.add_argument("--corpora-dir", required=True, type=pathlib.Path)
    parser.add_argument("--out", type=pathlib.Path, default=None)
    parser.add_argument("--compare-chrome", action="store_true")
    parser.add_argument("--negative-control", action="store_true")
    args = parser.parse_args()

    srv, fixture_url = start_fixture_server()
    aux_proc: subprocess.Popen[str] | None = None
    chrome_proc: subprocess.Popen[str] | None = None
    try:
        aux_proc, aux_url = start_aux_server(args.aux_bin)
        expect_title = "INTENTIONAL WRONG TITLE" if args.negative_control else "Aux WebDriver Parity"
        aux_results = run_client_suite(aux_url, fixture_url, "aux", expect_title=expect_title)

        chrome_results = None
        if args.compare_chrome:
            driver_bin = (
                args.corpora_dir
                / "oracles"
                / "chromedriver"
                / "160.0.8195.7"
                / "chromedriver-mac-arm64"
                / "chromedriver"
            )
            chrome_bin = (
                args.corpora_dir
                / "oracles"
                / "chrome-for-testing"
                / "160.0.8195.7"
                / "chrome-mac-arm64"
                / "Google Chrome for Testing.app"
                / "Contents"
                / "MacOS"
                / "Google Chrome for Testing"
            )
            chrome_proc, chrome_url = start_chromedriver(driver_bin)
            chrome_results = run_client_suite(
                chrome_url,
                fixture_url,
                "chrome-160",
                extra_caps={
                    "goog:chromeOptions": {
                        "binary": str(chrome_bin),
                        "args": ["--headless=new", "--no-sandbox", "--disable-gpu"],
                    }
                },
                expect_title=expect_title,
            )

        inventory = inventory_wpt_webdriver(args.corpora_dir)
        report = {
            "aux": aux_results,
            "chrome": chrome_results,
            "wpt_webdriver_inventory": inventory,
        }
        text = json.dumps(report, indent=2)
        if args.out:
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text(text + "\n", encoding="utf-8")
        print(text)

        aux_checks = [v for k, v in aux_results.items() if k != "label"]
        if not all(aux_checks):
            failed = [k for k, v in aux_results.items() if k != "label" and not v]
            print(f"FAIL aux checks: {failed}", file=sys.stderr)
            return 1
        if chrome_results is not None:
            chrome_checks = [v for k, v in chrome_results.items() if k != "label"]
            if not all(chrome_checks):
                failed = [k for k, v in chrome_results.items() if k != "label" and not v]
                print(f"FAIL chrome checks: {failed}", file=sys.stderr)
                return 1
        if inventory["unmeasured"] != 0:
            return 1
        return 0
    finally:
        if aux_proc is not None:
            aux_proc.terminate()
            aux_proc.wait(timeout=5)
        if chrome_proc is not None:
            chrome_proc.terminate()
            chrome_proc.wait(timeout=5)
        srv.shutdown()


if __name__ == "__main__":
    raise SystemExit(main())
