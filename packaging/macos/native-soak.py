#!/usr/bin/env python3
"""Qualifying continuous native macOS browsing soak driver for Aux Engine Preview.

Drives real `ae-shell window --script` cycles inside disposable profiles,
mixing local multi-route fixtures (redirects, fragments, forms, tall scrolling,
target="_blank", slow/Stop cancellation, 502 error + retry) with safe public
live sites across navigation, scrolling, multi-tab lifecycle, resize, Find,
zoom, Back/Forward, and renderer process checks.

Defaults to a 2-hour (7200s) soak with >= 500 user-visible actions; supports
shorter `--duration-secs` / `--min-actions` for fast verification smokes.
"""

from __future__ import annotations

import argparse
import datetime
import http.server
import json
import os
import re
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

SAFE_LIVE_SITES = [
    ("example-com", "https://example.com", "Example Domain"),
    ("hacker-news", "https://news.ycombinator.com", "Hacker News"),
    ("withaux-com", "https://withaux.com", "Aux"),
    ("mdn-html", "https://developer.mozilla.org/en-US/docs/Web/HTML", "HTML"),
    ("github-rust", "https://github.com/rust-lang/rust", "rust"),
]

HTML_ARTICLE = b"""<!doctype html>
<html><head><title>Soak Fixture Article</title></head>
<body style="font-family: -apple-system, sans-serif; padding: 24px;">
  <h1>Soak Fixture Article</h1>
  <p>Continuous native soak verification token alpha beta gamma alpha.</p>
  <form><input id="q" type="text" placeholder="Search" style="width:240px;height:30px"></form>
  <p><a href="#section-two">Jump to Section Two</a></p>
  <p><a href="/page2">Next Fixture Page</a></p>
  <p><a href="/blank" target="_blank">Open Blank Tab</a></p>
  <div style="height: 1100px">Scrollable content spacer</div>
  <h2 id="section-two">Section Two Target</h2>
  <p style="height: 600px">Trailing section content alpha.</p>
</body></html>"""

HTML_PAGE2 = b"""<!doctype html>
<html><head><title>Soak Page Two</title></head>
<body style="font-family: -apple-system, sans-serif; padding: 24px;">
  <h1>Soak Page Two</h1>
  <p>Second page reached cleanly during soak run.</p>
  <p><a href="/article">Return to Article</a></p>
</body></html>"""

HTML_BLANK = b"""<!doctype html>
<html><head><title>Soak Blank Tab</title></head>
<body style="font-family: -apple-system, sans-serif; padding: 24px;">
  <h1>Target Blank Tab</h1>
  <p>Opened cleanly in a new tab.</p>
</body></html>"""


class _SoakHandler(http.server.BaseHTTPRequestHandler):
    flaky_counter = 0

    def do_GET(self) -> None:  # noqa: N802
        if self.path == "/redir":
            self.send_response(302)
            self.send_header("Location", "/article")
            self.end_headers()
            return
        if self.path == "/slow":
            time.sleep(2.5)
            body = HTML_PAGE2
        elif self.path == "/flaky":
            type(self).flaky_counter += 1
            if type(self).flaky_counter % 2 == 1:
                body = b"Temporary upstream failure"
                self.send_response(502)
                self.send_header("Content-Type", "text/plain")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            body = HTML_PAGE2
        elif self.path == "/page2":
            body = HTML_PAGE2
        elif self.path == "/blank":
            body = HTML_BLANK
        else:
            body = HTML_ARTICLE
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, format: str, *args: object) -> None:  # noqa: A002
        pass


class _ThreadingServer(socketserver.ThreadingMixIn, socketserver.TCPServer):
    daemon_threads = True


def _sample_process_metrics(pid: int) -> dict[str, object]:
    """Samples RSS (MB), CPU %, child renderer count, and open FD count."""
    rss_mb = 0.0
    cpu_pct = 0.0
    renderer_count = 0
    fd_count = 0
    try:
        out = subprocess.check_output(
            ["ps", "-o", "pid=,ppid=,rss=,%cpu=,comm=", "-ax"],
            text=True,
            timeout=5,
        )
        for line in out.splitlines():
            parts = line.split(None, 4)
            if len(parts) < 5:
                continue
            p_pid, p_ppid, p_rss, p_cpu, p_comm = parts
            pid_i = int(p_pid)
            ppid_i = int(p_ppid)
            if pid_i == pid or ppid_i == pid:
                rss_mb += int(p_rss) / 1024.0
                cpu_pct += float(p_cpu)
                if "ae-renderer" in p_comm:
                    renderer_count += 1
    except Exception:
        pass
    try:
        lsof_out = subprocess.check_output(
            ["lsof", "-p", str(pid)],
            text=True,
            stderr=subprocess.DEVNULL,
            timeout=5,
        )
        fd_count = max(0, len(lsof_out.splitlines()) - 1)
    except Exception:
        pass
    return {
        "rssMb": round(rss_mb, 2),
        "cpuPct": round(cpu_pct, 2),
        "rendererProcesses": renderer_count,
        "openFds": fd_count,
    }


def _parse_receipt(stdout: str) -> dict[str, str]:
    receipt: dict[str, str] = {}
    for line in stdout.splitlines():
        if "=" in line:
            k, v = line.split("=", 1)
            receipt[k.strip()] = v.strip()
    return receipt


def _percentile(values: list[float], pct: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    idx = min(len(ordered) - 1, max(0, round((len(ordered) - 1) * pct)))
    return round(ordered[idx], 2)


def _local_cycle_script(origin: str) -> tuple[str, list[str]]:
    steps = [
        "wait_ms 150",
        "key cmd+l",
        f"type {origin}/redir",
        "key enter",
        "wait_idle 8000",
        "assert_url /article",
        "assert_no_error_page",
        "focus_text_input",
        "type soak query",
        "assert_focused_value_contains soak query",
        "click_link Jump to Section Two",
        "wait_ms 100",
        "assert_url #section-two",
        "assert_scroll_gt 300",
        "key cmd+[",
        "wait_ms 100",
        "assert_scroll_near 0 30",
        "key cmd+=",
        "wait_ms 60",
        "key cmd+0",
        "wait_ms 60",
        "key cmd+f",
        "type alpha",
        "key enter",
        "assert_find_matches_gt 0",
        "key cmd+g",
        "key escape",
        "key home",
        "wait_ms 80",
        "click_link Open Blank Tab",
        "wait_idle 8000",
        "assert_url /blank",
        "key ctrl+tab",
        "assert_url /article",
        "key cmd+shift+right",
        "key cmd+w",
        "key cmd+shift+t",
        "wait_idle 8000",
        "key cmd+l",
        f"type {origin}/slow",
        "key enter",
        "wait_loading 3000",
        "key cmd+.",
        "assert_stopped",
        "key cmd+l",
        f"type {origin}/flaky",
        "key enter",
        "wait_idle 8000",
        "assert_error_page",
        "click_reload_or_stop",
        "wait_idle 8000",
        "assert_no_error_page",
        "assert_text Second page reached",
        "close",
    ]
    return "local-multi-feature", steps


def _live_cycle_script(name: str, url: str, expected_text: str) -> tuple[str, list[str]]:
    steps = [
        "wait_ms 150",
        "key cmd+l",
        f"type {url}",
        "key enter",
        "wait_idle 25000",
        "assert_no_error_page",
        f"assert_text {expected_text}",
        "scroll_down 380",
        "wait_ms 150",
        "key cmd+f",
        f"type {expected_text.split()[0]}",
        "key enter",
        "wait_ms 100",
        "key escape",
        "scroll_up 380",
        "wait_ms 100",
        "close",
    ]
    return f"live-{name}", steps


def _run_cycle(
    binary: str,
    profile_dir: Path,
    name: str,
    steps: list[str],
    width: int,
    height: int,
    theme: str,
    timeout_s: float,
) -> dict[str, object]:
    with tempfile.NamedTemporaryFile(
        mode="w", suffix=".script", dir=str(profile_dir), delete=False
    ) as handle:
        handle.write("\n".join(steps) + "\n")
        script_path = Path(handle.name)

    env = os.environ.copy()
    env["AUX_ENGINE_PROFILE_DIR"] = str(profile_dir)
    cmd = [
        binary,
        "window",
        "--width",
        str(width),
        "--height",
        str(height),
        "--theme",
        theme,
        "--script",
        str(script_path),
    ]
    started = time.monotonic()
    metrics_samples: list[dict[str, object]] = []
    timed_out = False
    proc = subprocess.Popen(
        cmd,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        while proc.poll() is None:
            if time.monotonic() - started > timeout_s:
                timed_out = True
                proc.terminate()
                break
            metrics_samples.append(_sample_process_metrics(proc.pid))
            time.sleep(0.5)
        stdout, stderr = proc.communicate(timeout=10)
    finally:
        script_path.unlink(missing_ok=True)

    elapsed_ms = round((time.monotonic() - started) * 1000.0, 2)
    receipt = _parse_receipt(stdout)
    executed_steps = int(receipt.get("journey_steps", "0") or "0")
    crashed = receipt.get("crashed", "false").lower() == "true" or (
        proc.returncode < 0
    )
    peak_rss = max((float(s["rssMb"]) for s in metrics_samples), default=0.0)
    peak_cpu = max((float(s["cpuPct"]) for s in metrics_samples), default=0.0)
    peak_fds = max((int(s["openFds"]) for s in metrics_samples), default=0)
    peak_renderers = max(
        (int(s["rendererProcesses"]) for s in metrics_samples), default=0
    )
    return {
        "cycle": name,
        "viewport": f"{width}x{height}",
        "theme": theme,
        "passed": proc.returncode == 0 and not timed_out and not crashed,
        "returncode": proc.returncode,
        "timedOut": timed_out,
        "crashed": crashed,
        "actionsExecuted": executed_steps,
        "elapsedMs": elapsed_ms,
        "peakRssMb": round(peak_rss, 2),
        "peakCpuPct": round(peak_cpu, 2),
        "peakOpenFds": peak_fds,
        "peakRenderers": peak_renderers,
        "finalUrl": receipt.get("final_url", ""),
        "stderr": stderr.strip()[:300],
    }


def _git_sha() -> str:
    try:
        return subprocess.check_output(
            ["git", "rev-parse", "HEAD"], text=True, timeout=5
        ).strip()
    except Exception:
        return "unknown"


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Continuous native macOS soak driver for Aux Engine Preview."
    )
    parser.add_argument("--binary", required=True, help="Path to ae-shell binary")
    parser.add_argument(
        "--duration-secs",
        type=float,
        default=7200.0,
        help="Target soak duration in seconds (default: 7200 = 2 hours)",
    )
    parser.add_argument(
        "--min-actions",
        type=int,
        default=500,
        help="Minimum user-visible native actions to complete (default: 500)",
    )
    parser.add_argument(
        "--profile-dir",
        default=str(Path(tempfile.gettempdir()) / "aux-engine-native-soak-profile"),
        help="Disposable profile directory",
    )
    parser.add_argument(
        "--json-out",
        required=True,
        help="Path to write structured JSON soak report",
    )
    parser.add_argument(
        "--include-live",
        action="store_true",
        help="Mix safe public live websites into soak cycles",
    )
    parser.add_argument(
        "--max-consecutive-failures",
        type=int,
        default=3,
        help="Abort soak early after N consecutive failed cycles (default: 3)",
    )
    args = parser.parse_args()

    profile_dir = Path(args.profile_dir)
    profile_dir.mkdir(parents=True, exist_ok=True)
    server = _ThreadingServer(("127.0.0.1", 0), _SoakHandler)
    port = server.server_address[1]
    origin = f"http://127.0.0.1:{port}"
    server_thread = threading.Thread(target=server.serve_forever, daemon=True)
    server_thread.start()

    viewports = [(1120, 760), (1280, 820), (840, 680)]
    themes = ["light", "dark"]
    cycles: list[dict[str, object]] = []
    started_wall = time.monotonic()
    total_actions = 0
    cycle_idx = 0
    consecutive_failures = 0

    try:
        while True:
            elapsed = time.monotonic() - started_wall
            if elapsed >= args.duration_secs and total_actions >= args.min_actions:
                break
            if consecutive_failures >= args.max_consecutive_failures:
                break
            w, h = viewports[cycle_idx % len(viewports)]
            theme = themes[cycle_idx % len(themes)]
            if args.include_live and cycle_idx % 2 == 1:
                live_name, live_url, expected = SAFE_LIVE_SITES[
                    (cycle_idx // 2) % len(SAFE_LIVE_SITES)
                ]
                name, steps = _live_cycle_script(live_name, live_url, expected)
                timeout_s = 60.0
            else:
                name, steps = _local_cycle_script(origin)
                timeout_s = 45.0

            rec = _run_cycle(
                args.binary, profile_dir, name, steps, w, h, theme, timeout_s
            )
            cycles.append(rec)
            total_actions += int(rec["actionsExecuted"])
            cycle_idx += 1
            if rec["passed"]:
                consecutive_failures = 0
            else:
                consecutive_failures += 1
            status = "PASS" if rec["passed"] else "FAIL"
            extra = f" err={rec['stderr']!r}" if not rec["passed"] and rec["stderr"] else ""
            print(
                f"[{status}] cycle={cycle_idx} ({name}, {w}x{h}, {theme}) "
                f"actions={rec['actionsExecuted']} total_actions={total_actions} "
                f"rss={rec['peakRssMb']}MB fds={rec['peakOpenFds']} "
                f"elapsed={rec['elapsedMs']}ms{extra}",
                flush=True,
            )
    finally:
        server.shutdown()

    total_elapsed = round(time.monotonic() - started_wall, 2)
    cycle_latencies = [float(c["elapsedMs"]) for c in cycles]
    rss_series = [float(c["peakRssMb"]) for c in cycles]
    crashes = sum(1 for c in cycles if c["crashed"])
    failures = sum(1 for c in cycles if not c["passed"])
    report = {
        "schema": "aux-engine/native-soak-report@1",
        "generatedAt": datetime.datetime.now(datetime.timezone.utc).strftime(
            "%Y-%m-%dT%H:%M:%SZ"
        ),
        "engineSha": _git_sha(),
        "durationTargetSecs": args.duration_secs,
        "durationActualSecs": total_elapsed,
        "minActionsTarget": args.min_actions,
        "totalActions": total_actions,
        "cyclesTotal": len(cycles),
        "cyclesPassed": len(cycles) - failures,
        "cyclesFailed": failures,
        "crashes": crashes,
        "cycleLatencyP50Ms": _percentile(cycle_latencies, 0.50),
        "cycleLatencyP95Ms": _percentile(cycle_latencies, 0.95),
        "initialRssMb": rss_series[0] if rss_series else 0.0,
        "finalRssMb": rss_series[-1] if rss_series else 0.0,
        "peakRssMb": max(rss_series, default=0.0),
        "peakOpenFds": max((int(c["peakOpenFds"]) for c in cycles), default=0),
        "cycles": cycles,
    }
    out_path = Path(args.json_out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(
        f"Soak complete: cycles={len(cycles) - failures}/{len(cycles)} "
        f"actions={total_actions} crashes={crashes} "
        f"peak_rss={report['peakRssMb']}MB duration={total_elapsed}s",
        flush=True,
    )
    return 0 if (failures == 0 and crashes == 0 and total_actions >= args.min_actions) else 1


if __name__ == "__main__":
    sys.exit(main())
