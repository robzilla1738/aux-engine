#!/usr/bin/env python3
"""First Five Native Journeys + resilience smoke harness for Aux Engine Preview.

Drives the real native macOS `ae-shell` window using genuine `RichEvent` input
(`--script`), captures real WindowServer 2x Retina screenshots via
`screencapture -l <NSWindow.windowNumber>`, verifies observable DOM/URL/scroll/
Find/error state, and emits a structured JSON report.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import http.server
import json
import os
import platform
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from typing import Any


class ResilienceHandler(http.server.BaseHTTPRequestHandler):
    """Deterministic local server for Stop/cancel, failed subresource, and HTTP error checks."""

    def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
        return

    def do_GET(self) -> None:  # noqa: N802
        if self.path == "/start":
            body = (
                "<!doctype html><html><head><title>Resilience Start</title></head>"
                "<body style='margin:24px;font-family:-apple-system,sans-serif'>"
                "<h1>Resilience Start Page</h1>"
                "<img src='/missing.png' alt='Missing resource' width='40' height='40'>"
                "<p><a href='/slow'>Open Slow Page</a></p>"
                "<p><a href='/broken'>Open Broken Page</a></p>"
                "<div style='height:1100px'></div>"
                "<h2>Findable Lower Section</h2>"
                "</body></html>"
            ).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        elif self.path == "/slow":
            # Hold response open long enough for real Stop button cancellation.
            time.sleep(10.0)
            try:
                body = b"<!doctype html><html><body>Slow finished</body></html>"
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
            except OSError:
                pass
        elif self.path == "/broken":
            body = b"Bad Gateway"
            self.send_response(502)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        else:
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()


def start_resilience_server() -> tuple[http.server.ThreadingHTTPServer, int]:
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), ResilienceHandler)
    server.daemon_threads = True
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, port


def parse_receipt(stdout: str) -> dict[str, str]:
    receipt: dict[str, str] = {}
    for line in stdout.splitlines():
        if "=" in line:
            key, val = line.split("=", 1)
            receipt[key.strip()] = val.strip()
    return receipt


def build_journeys(shot_dir: Path, resilience_port: int) -> list[dict[str, Any]]:
    return [
        {
            "id": "withaux-com",
            "url": "https://withaux.com",
            "priority": True,
            "name": "withaux.com flagship journey",
            "timeout_ms": 120_000,
            "screenshots": [
                str(shot_dir / "journey-withaux-home.png"),
                str(shot_dir / "journey-withaux-features.png"),
            ],
            "script": "\n".join(
                [
                    "click_omnibox",
                    "type https://withaux.com",
                    "key Enter",
                    "wait_idle 45000",
                    "assert_no_error_page",
                    "assert_url withaux.com",
                    "assert_text A beautiful browser",
                    "assert_text Download for Mac",
                    f"screenshot {shot_dir / 'journey-withaux-home.png'}",
                    "scroll_down 480",
                    "wait_ms 300",
                    "assert_scroll_gt 100",
                    "assert_text Claude Code",
                    "scroll_up 480",
                    "wait_ms 300",
                    "click_link Features",
                    "wait_idle 35000",
                    "assert_no_error_page",
                    "assert_url withaux.com/features",
                    "assert_text Features",
                    f"screenshot {shot_dir / 'journey-withaux-features.png'}",
                    "click_back",
                    "wait_ms 300",
                    "assert_no_error_page",
                    "assert_url withaux.com",
                    "assert_text A beautiful browser",
                    "close",
                ]
            ),
        },
        {
            "id": "wikipedia",
            "url": "https://en.wikipedia.org/wiki/Main_Page",
            "priority": True,
            "name": "Wikipedia article link & scroll restoration",
            "timeout_ms": 75_000,
            "screenshots": [
                str(shot_dir / "journey-wikipedia-main.png"),
                str(shot_dir / "journey-wikipedia-linked.png"),
            ],
            "script": "\n".join(
                [
                    "click_omnibox",
                    "type https://en.wikipedia.org/wiki/Main_Page",
                    "key Enter",
                    "wait_idle 30000",
                    "assert_no_error_page",
                    "assert_url en.wikipedia.org/wiki/Main_Page",
                    "assert_text Wikipedia",
                    "scroll_down 320",
                    "wait_ms 300",
                    "assert_scroll_gt 100",
                    "save_scroll",
                    f"screenshot {shot_dir / 'journey-wikipedia-main.png'}",
                    "click_link Teahouse",
                    "wait_idle 30000",
                    "assert_no_error_page",
                    "assert_url en.wikipedia.org/wiki/Wikipedia:Teahouse",
                    f"screenshot {shot_dir / 'journey-wikipedia-linked.png'}",
                    "click_back",
                    "wait_ms 300",
                    "assert_no_error_page",
                    "assert_url en.wikipedia.org/wiki/Main_Page",
                    "assert_scroll_restored 40",
                    "close",
                ]
            ),
        },
        {
            "id": "hacker-news",
            "url": "https://news.ycombinator.com",
            "priority": True,
            "name": "Hacker News public comments thread & return",
            "timeout_ms": 60_000,
            "screenshots": [
                str(shot_dir / "journey-hn-listing.png"),
                str(shot_dir / "journey-hn-comments.png"),
            ],
            "script": "\n".join(
                [
                    "click_omnibox",
                    "type https://news.ycombinator.com",
                    "key Enter",
                    "wait_idle 25000",
                    "assert_no_error_page",
                    "assert_url news.ycombinator.com",
                    "assert_text Hacker News",
                    f"screenshot {shot_dir / 'journey-hn-listing.png'}",
                    "click_link item?id=",
                    "wait_idle 25000",
                    "assert_no_error_page",
                    "assert_url item?id=",
                    f"screenshot {shot_dir / 'journey-hn-comments.png'}",
                    "click_back",
                    "wait_ms 300",
                    "assert_no_error_page",
                    "assert_url news.ycombinator.com",
                    "assert_text Hacker News",
                    "close",
                ]
            ),
        },
        {
            "id": "github-rust",
            "url": "https://github.com/rust-lang/rust",
            "priority": True,
            "name": "GitHub rust-lang/rust directory navigation & return",
            "timeout_ms": 75_000,
            "screenshots": [
                str(shot_dir / "journey-github-repo.png"),
                str(shot_dir / "journey-github-dir.png"),
            ],
            "script": "\n".join(
                [
                    "click_omnibox",
                    "type https://github.com/rust-lang/rust",
                    "key Enter",
                    "wait_idle 30000",
                    "assert_no_error_page",
                    "assert_url github.com/rust-lang/rust",
                    "assert_text Empowering everyone",
                    f"screenshot {shot_dir / 'journey-github-repo.png'}",
                    "click_link compiler",
                    "wait_idle 30000",
                    "assert_no_error_page",
                    "assert_url github.com/rust-lang/rust/tree/",
                    "assert_text rust",
                    f"screenshot {shot_dir / 'journey-github-dir.png'}",
                    "click_back",
                    "wait_ms 300",
                    "assert_no_error_page",
                    "assert_url github.com/rust-lang/rust",
                    "assert_text Empowering everyone",
                    "close",
                ]
            ),
        },
        {
            "id": "mdn",
            "url": "https://developer.mozilla.org/en-US/docs/Web/HTML",
            "priority": True,
            "name": "MDN documentation link & browser Find",
            "timeout_ms": 75_000,
            "screenshots": [
                str(shot_dir / "journey-mdn-find.png"),
            ],
            "script": "\n".join(
                [
                    "click_omnibox",
                    "type https://developer.mozilla.org/en-US/docs/Web/HTML",
                    "key Enter",
                    "wait_idle 30000",
                    "assert_no_error_page",
                    "assert_url developer.mozilla.org/en-US/docs/Web/HTML",
                    "assert_text HTML",
                    "click_link Use data attributes",
                    "wait_idle 30000",
                    "assert_no_error_page",
                    "assert_url Use_data_attributes",
                    "assert_text data-",
                    "key Cmd+F",
                    "type attribute",
                    "key Enter",
                    "wait_ms 300",
                    "assert_no_error_page",
                    "assert_find_matches_gt 0",
                    f"screenshot {shot_dir / 'journey-mdn-find.png'}",
                    "close",
                ]
            ),
        },
        {
            "id": "resilience-stop-error-back",
            "url": f"http://127.0.0.1:{resilience_port}/start",
            "priority": False,
            "name": "Stuck-loading Stop, failed resource error page, and back navigation",
            "timeout_ms": 30_000,
            "screenshots": [
                str(shot_dir / "journey-resilience-error.png"),
            ],
            "script": "\n".join(
                [
                    "click_omnibox",
                    f"type http://127.0.0.1:{resilience_port}/start",
                    "key Enter",
                    "wait_idle 10000",
                    "assert_url /start",
                    "assert_text Resilience Start Page",
                    "click_link Open Slow Page",
                    "wait_loading 3000",
                    "wait_ms 250",
                    "click_reload_or_stop",
                    "assert_stopped",
                    "assert_url /start",
                    "click_link Open Broken Page",
                    "wait_idle 10000",
                    "assert_error_page",
                    f"screenshot {shot_dir / 'journey-resilience-error.png'}",
                    "click_back",
                    "wait_ms 300",
                    "assert_no_error_page",
                    "assert_url /start",
                    "assert_text Resilience Start Page",
                    "key Cmd+F",
                    "type Findable",
                    "key Enter",
                    "wait_ms 250",
                    "assert_no_error_page",
                    "assert_find_matches_gt 0",
                    "assert_scroll_gt 200",
                    "close",
                ]
            ),
        },
    ]


def detect_engine_sha() -> str:
    try:
        out = subprocess.check_output(
            ["git", "rev-parse", "HEAD"],
            cwd=Path(__file__).resolve().parent,
            text=True,
            stderr=subprocess.DEVNULL,
        ).strip()
        if out:
            return out
    except (OSError, subprocess.CalledProcessError):
        pass
    return "unknown"


def parse_int(receipt: dict[str, str], key: str, default: int = 0) -> int:
    try:
        return int(receipt.get(key, str(default)))
    except ValueError:
        return default


def parse_float(receipt: dict[str, str], key: str, default: float = 1.0) -> float:
    try:
        return float(receipt.get(key, str(default)))
    except ValueError:
        return default


def run_journey(
    binary: Path,
    journey: dict[str, Any],
    work_dir: Path,
    width: int,
    height: int,
    theme: str,
) -> dict[str, Any]:
    script_path = work_dir / f"{journey['id']}.journey"
    script_path.write_text(journey["script"] + "\n", encoding="utf-8")
    env = os.environ.copy()
    env["TMPDIR"] = str(work_dir)
    cmd = [
        str(binary),
        "window",
        "--width",
        str(width),
        "--height",
        str(height),
        "--theme",
        theme,
        "--timeout-ms",
        str(journey["timeout_ms"]),
        "--script",
        str(script_path),
    ]
    started = time.monotonic()
    timed_out = False
    try:
        proc = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            env=env,
            timeout=(journey["timeout_ms"] / 1000.0) + 30.0,
        )
        stdout = proc.stdout
        stderr = proc.stderr.strip()
        rc = proc.returncode
    except subprocess.TimeoutExpired as exc:
        timed_out = True
        stdout = exc.stdout.decode("utf-8", "replace") if isinstance(exc.stdout, bytes) else (exc.stdout or "")
        stderr = "journey runner timed out"
        rc = 124
    elapsed_ms = int((time.monotonic() - started) * 1000)
    receipt = parse_receipt(stdout)
    screenshots = [
        {"path": p, "exists": os.path.isfile(p), "bytes": os.path.getsize(p) if os.path.isfile(p) else 0}
        for p in journey["screenshots"]
    ]
    shots_ok = all(s["exists"] and s["bytes"] > 1000 for s in screenshots)
    passed = rc == 0 and not timed_out and shots_ok
    crashed = receipt.get("crashed", "false") == "true" or (rc < 0)
    error_page = receipt.get("error_page", "false") == "true"
    timed_out = timed_out or receipt.get("close_reason") == "timeout" or "timed out" in stderr.lower()
    frames = parse_int(receipt, "frames_presented", 0)
    scripts_executed = parse_int(receipt, "scripts_executed", 0)
    script_errors = parse_int(receipt, "script_errors", 0)
    steps_done = parse_int(receipt, "journey_steps", 0)
    navigations = parse_int(receipt, "navigations", 0)
    render_ok = frames > 0 and not crashed and (passed or not error_page)
    primary_shot = Path(journey["screenshots"][-1]).name if journey["screenshots"] else ""
    detail = (
        f"steps={steps_done}, frames={frames}, dpr={receipt.get('backing_scale', '?')}x"
        if passed
        else (stderr or receipt.get("navigation_failure") or "journey failed")
    )
    return {
        "id": journey["id"],
        "url": journey["url"],
        "priority": bool(journey["priority"]),
        "status": "passed" if passed else "failed",
        "renderOk": render_ok,
        "scriptsExecuted": scripts_executed,
        "scriptErrors": script_errors,
        "navigationOk": passed or navigations > 0,
        "inputOk": passed,
        "crashed": crashed,
        "timedOut": timed_out,
        "elapsedMs": elapsed_ms,
        "screenshotPath": primary_shot,
        "detail": detail,
        "_dpr": parse_float(receipt, "backing_scale", 2.0),
        "_steps": steps_done,
        "_stderr": stderr,
        "_log": receipt.get("journey_log", ""),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="Run Aux Engine Preview First Five Native Journeys")
    parser.add_argument("--binary", required=True, help="Path to ae-shell binary")
    parser.add_argument("--shot-dir", required=True, help="Directory for real native screenshots")
    parser.add_argument("--json-out", help="Optional aux-engine/native-journey-report@1 JSON output path")
    parser.add_argument("--run-label", default="wave6-first-five-native", help="Report runLabel")
    parser.add_argument("--engine-sha", default="", help="Override engineSha in JSON report")
    parser.add_argument("--chrome-version", default="", help="Optional Chrome reference version label")
    parser.add_argument("--only", help="Optional comma-separated journey IDs to run")
    parser.add_argument("--width", type=int, default=1120)
    parser.add_argument("--height", type=int, default=760)
    parser.add_argument("--theme", default="light", choices=["light", "dark"])
    args = parser.parse_args()

    binary = Path(args.binary).resolve()
    if not binary.is_file():
        print(f"missing ae-shell binary: {binary}", file=sys.stderr)
        return 2

    shot_dir = Path(args.shot_dir).resolve()
    shot_dir.mkdir(parents=True, exist_ok=True)
    server, port = start_resilience_server()

    journeys = build_journeys(shot_dir, port)
    if args.only:
        wanted = {item.strip() for item in args.only.split(",") if item.strip()}
        journeys = [j for j in journeys if j["id"] in wanted]

    results = []
    observed_dpr = 2.0
    with tempfile.TemporaryDirectory(prefix="aux-native-journeys-") as tmp:
        work_dir = Path(tmp)
        for journey in journeys:
            res = run_journey(binary, journey, work_dir, args.width, args.height, args.theme)
            observed_dpr = res["_dpr"]
            results.append(res)
            status = "PASS" if res["status"] == "passed" else "FAIL"
            print(f"[{status}] {res['id']} ({res['elapsedMs']}ms, steps={res['_steps']}, scale={res['_dpr']:g}x)")
            if res["status"] != "passed":
                print(f"  stderr: {res['_stderr']}")
                if res["_log"]:
                    print(f"  log: {res['_log']}")

    server.shutdown()
    passed_count = sum(1 for r in results if r["status"] == "passed")
    public_entries = [
        {k: v for k, v in r.items() if not k.startswith("_")}
        for r in results
    ]
    report = {
        "schema": "aux-engine/native-journey-report@1",
        "runLabel": args.run_label,
        "generatedAt": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "engineSha": args.engine_sha or detect_engine_sha(),
        "shellTarget": f"{platform.system().lower()}-{platform.machine().lower()}-native",
        "chromeVersion": args.chrome_version,
        "viewport": {"width": args.width, "height": args.height, "dpr": observed_dpr},
        "journeys": public_entries,
    }
    if args.json_out:
        out_path = Path(args.json_out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"Summary: {passed_count}/{len(results)} native journeys passed.")
    return 0 if passed_count == len(results) else 1


if __name__ == "__main__":
    raise SystemExit(main())
