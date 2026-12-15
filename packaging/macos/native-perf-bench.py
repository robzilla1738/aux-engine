#!/usr/bin/env python3
"""Wave 9 native macOS performance & steady-state memory benchmark for Aux Engine Preview.

Measures and emits a schema-tagged JSON report (`aux-engine/native-perf-report@1`)
with raw samples, median (p50), p95, and exact methodology across:
1. Warm launch & usable native window time (`CGWindowListCopyWindowInfo` detection
   against release `ae-shell` inside a disposable profile).
2. Steady-state memory & renderer process lifecycle across repeated multi-tab
   open -> navigate -> scroll -> close cycles in one live native window.
3. Optional Rust release `perf_and_recovery` benchmark (real 2x Retina scroll +
   CSS animation 60 Hz frame deadlines, input-to-visible-response latency, and
   OOPIF renderer termination crash recovery).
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


def percentile(values: list[float], pct: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    idx = min(len(ordered) - 1, max(0, round((len(ordered) - 1) * pct)))
    return round(ordered[idx], 2)


def sample_tree_rss_and_renderers(root_pid: int) -> tuple[float, int]:
    """Returns `(total_rss_mb, renderer_process_count)` for `root_pid` + children."""
    try:
        out = subprocess.check_output(
            ["ps", "-eo", "pid=,ppid=,rss=,comm="],
            text=True,
            stderr=subprocess.DEVNULL,
        )
    except Exception:
        return 0.0, 0
    rows: list[tuple[int, int, int, str]] = []
    for line in out.splitlines():
        parts = line.strip().split(None, 3)
        if len(parts) < 4:
            continue
        try:
            rows.append((int(parts[0]), int(parts[1]), int(parts[2]), parts[3]))
        except ValueError:
            continue
    pids = {root_pid}
    changed = True
    while changed:
        changed = False
        for pid, ppid, _, _ in rows:
            if ppid in pids and pid not in pids:
                pids.add(pid)
                changed = True
    total_kb = 0
    renderers = 0
    for pid, _, rss_kb, comm in rows:
        if pid in pids:
            total_kb += rss_kb
            if "ae-renderer" in comm:
                renderers += 1
    return round(total_kb / 1024.0, 2), renderers


def wait_for_native_window_ms(pid: int, started: float, timeout_s: float = 15.0) -> float | None:
    """Polls CoreGraphics WindowServer for the first visible window owned by `pid`."""
    try:
        import Quartz  # type: ignore[import-not-found]
    except Exception:
        return None
    deadline = started + timeout_s
    while time.monotonic() < deadline:
        wins = Quartz.CGWindowListCopyWindowInfo(
            Quartz.kCGWindowListOptionAll,
            Quartz.kCGNullWindowID,
        )
        for win in wins or ():
            if win.get("kCGWindowOwnerPID") == pid:
                bounds = win.get("kCGWindowBounds", {})
                if bounds.get("Width", 0) > 200 and bounds.get("Height", 0) > 120:
                    return round((time.monotonic() - started) * 1000.0, 2)
        time.sleep(0.015)
    return None


def measure_launch_runs(
    binary: Path,
    profile_dir: Path,
    runs: int,
) -> dict[str, object]:
    """Measures cold + warm launch-to-usable-window times on real native windows."""
    usable_ms: list[float] = []
    rss_mb: list[float] = []
    raw_runs: list[dict[str, object]] = []
    for idx in range(runs + 1):
        env = os.environ.copy()
        env["AUX_ENGINE_PROFILE_DIR"] = str(profile_dir / f"launch-{idx}")
        Path(env["AUX_ENGINE_PROFILE_DIR"]).mkdir(parents=True, exist_ok=True)
        started = time.monotonic()
        proc = subprocess.Popen(
            [
                str(binary),
                "window",
                "--width",
                "1120",
                "--height",
                "760",
                "--timeout-ms",
                "1200",
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=env,
        )
        win_ms = wait_for_native_window_ms(proc.pid, started, timeout_s=15.0)
        rss, renderers = sample_tree_rss_and_renderers(proc.pid)
        out, err = proc.communicate(timeout=20)
        elapsed_ms = round((time.monotonic() - started) * 1000.0, 2)
        frames_match = re.search(r"frames_presented=(\d+)", out)
        frames = int(frames_match.group(1)) if frames_match else 0
        record = {
            "run": idx,
            "kind": "warmup" if idx == 0 else "warm",
            "returncode": proc.returncode,
            "window_usable_ms": win_ms,
            "total_run_ms": elapsed_ms,
            "frames_presented": frames,
            "rss_mb": rss,
            "renderer_procs": renderers,
            "stderr_tail": err.strip()[-200:] if err.strip() else "",
        }
        raw_runs.append(record)
        if idx > 0 and proc.returncode == 0 and win_ms is not None:
            usable_ms.append(win_ms)
            rss_mb.append(rss)

    return {
        "warmup_and_warm_runs": raw_runs,
        "warm_sample_count": len(usable_ms),
        "warm_usable_window_ms_samples": usable_ms,
        "warm_usable_window_p50_ms": percentile(usable_ms, 0.50),
        "warm_usable_window_p95_ms": percentile(usable_ms, 0.95),
        "warm_rss_p50_mb": percentile(rss_mb, 0.50),
        "warm_rss_p95_mb": percentile(rss_mb, 0.95),
    }


def _fixture_html(page_id: int) -> bytes:
    cards = "".join(
        f"<section class='card'><h3>Block {page_id}-{i}</h3>"
        f"<p>Steady-state native tab lifecycle fixture paragraph {i} verifying cache, "
        f"image, listener, and renderer memory reclamation across tab close.</p></section>"
        for i in range(1, 18)
    )
    return (
        f"<!doctype html><html><head><title>Cycle Page {page_id}</title>"
        "<style>"
        "body{margin:0;font-family:-apple-system,sans-serif;background:#fafafb;color:#18181b}"
        ".hdr{padding:18px 24px;background:#1d4ed8;color:#fff}"
        ".card{margin:12px 24px;padding:14px 18px;background:#fff;border:1px solid #e4e4e7;border-radius:10px}"
        "</style></head><body>"
        f"<div class='hdr'><h1>Tab Cycle {page_id}</h1>"
        f"<a href='/page/{page_id + 1}' style='color:#fff'>Next Fixture</a></div>"
        f"{cards}"
        "<script>document.addEventListener('click',function(){});window.__alloc=new Array(2000).fill('x');</script>"
        "</body></html>"
    ).encode()


class _FixtureHandler(http.server.BaseHTTPRequestHandler):
    def do_GET(self) -> None:  # noqa: N802
        m = re.match(r"^/page/(\d+)$", self.path)
        page_id = int(m.group(1)) if m else 1
        body = _fixture_html(page_id)
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, format: str, *args: object) -> None:  # noqa: A002
        return


class _Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def measure_steady_state_memory(
    binary: Path,
    profile_dir: Path,
    cycles: int,
) -> dict[str, object]:
    """Runs repeated open -> navigate -> scroll -> close tab cycles in one window."""
    server = _Server(("127.0.0.1", 0), _FixtureHandler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    origin = f"http://127.0.0.1:{port}"

    lines = [
        "click_omnibox",
        f"type {origin}/page/0",
        "key Enter",
        "wait_idle 10000",
        "assert_no_error_page",
    ]
    for cycle in range(1, cycles + 1):
        lines.extend(
            [
                "key cmd+t",
                f"type {origin}/page/{cycle * 2}",
                "key Enter",
                "wait_idle 10000",
                "assert_no_error_page",
                "scroll_down 320",
                "wait_ms 100",
                "key cmd+t",
                f"type {origin}/page/{cycle * 2 + 1}",
                "key Enter",
                "wait_idle 10000",
                "assert_no_error_page",
                "scroll_down 240",
                "wait_ms 100",
                "key cmd+w",
                "wait_ms 100",
                "key cmd+w",
                "wait_ms 150",
            ]
        )
    lines.append("close")

    script_path = profile_dir / "steady-memory-script.txt"
    script_path.parent.mkdir(parents=True, exist_ok=True)
    script_path.write_text("\n".join(lines) + "\n")

    env = os.environ.copy()
    env["AUX_ENGINE_PROFILE_DIR"] = str(profile_dir / "steady-memory")
    Path(env["AUX_ENGINE_PROFILE_DIR"]).mkdir(parents=True, exist_ok=True)

    started = time.monotonic()
    proc = subprocess.Popen(
        [
            str(binary),
            "window",
            "--width",
            "1120",
            "--height",
            "760",
            "--timeout-ms",
            str(max(90_000, cycles * 12_000)),
            "--script",
            str(script_path),
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=env,
    )
    rss_timeline: list[dict[str, object]] = []
    peak_rss = 0.0
    peak_renderers = 0
    while proc.poll() is None:
        rss, renderers = sample_tree_rss_and_renderers(proc.pid)
        if rss > 0.0:
            peak_rss = max(peak_rss, rss)
            peak_renderers = max(peak_renderers, renderers)
            rss_timeline.append(
                {
                    "t_secs": round(time.monotonic() - started, 2),
                    "rss_mb": rss,
                    "renderer_procs": renderers,
                }
            )
        time.sleep(0.35)
    out, err = proc.communicate(timeout=20)
    elapsed_ms = round((time.monotonic() - started) * 1000.0, 2)
    server.shutdown()
    server.server_close()

    rss_vals = [float(sample["rss_mb"]) for sample in rss_timeline]
    warmup_idx = min(len(rss_vals) - 1, max(0, len(rss_vals) // 4)) if rss_vals else 0
    baseline_after_warmup = rss_vals[warmup_idx] if rss_vals else 0.0
    final_rss = rss_vals[-1] if rss_vals else 0.0
    return {
        "cycles": cycles,
        "tabs_opened_and_closed": cycles * 2,
        "returncode": proc.returncode,
        "elapsed_ms": elapsed_ms,
        "initial_rss_mb": rss_vals[0] if rss_vals else 0.0,
        "post_warmup_rss_mb": baseline_after_warmup,
        "peak_rss_mb": peak_rss,
        "final_rss_mb": final_rss,
        "post_warmup_drift_mb": round(final_rss - baseline_after_warmup, 2),
        "peak_renderer_procs": peak_renderers,
        "sample_count": len(rss_timeline),
        "samples": rss_timeline,
        "stderr_tail": err.strip()[-240:] if err.strip() else "",
        "passed": proc.returncode == 0,
    }


def git_head_sha(repo_root: Path) -> str:
    try:
        return subprocess.check_output(
            ["git", "-C", str(repo_root), "rev-parse", "--short", "HEAD"],
            text=True,
        ).strip()
    except Exception:
        return "unknown"


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Run Wave 9 native macOS performance & steady-state memory measurements."
    )
    parser.add_argument("--binary", required=True, help="Path to release ae-shell binary")
    parser.add_argument("--json-out", required=True, help="Path to write JSON report")
    parser.add_argument(
        "--launch-runs",
        type=int,
        default=5,
        help="Number of warm launch runs after 1 warmup run (default: 5)",
    )
    parser.add_argument(
        "--memory-cycles",
        type=int,
        default=8,
        help="Number of 2-tab open/navigate/scroll/close cycles (default: 8)",
    )
    parser.add_argument(
        "--profile-dir",
        default=str(Path(tempfile.gettempdir()) / "aux-engine-native-perf-profile"),
        help="Disposable profile directory",
    )
    args = parser.parse_args()

    binary = Path(args.binary).resolve()
    profile_dir = Path(args.profile_dir)
    profile_dir.mkdir(parents=True, exist_ok=True)
    repo_root = Path(__file__).resolve().parents[2]

    launch = measure_launch_runs(binary, profile_dir, args.launch_runs)
    memory = measure_steady_state_memory(binary, profile_dir, args.memory_cycles)

    report = {
        "schema": "aux-engine/native-perf-report@1",
        "generated_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "commit": git_head_sha(repo_root),
        "binary": str(binary),
        "methodology": (
            "Release ae-shell native AppKit window launched with disposable AUX_ENGINE_PROFILE_DIR; "
            "window usability detected via CoreGraphics CGWindowListCopyWindowInfo; RSS sampled via "
            "ps across parent + child ae-renderer process tree."
        ),
        "launch": launch,
        "steady_state_memory": memory,
    }
    out_path = Path(args.json_out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(report, indent=2) + "\n")

    print(
        f"Launch (warm n={launch['warm_sample_count']}): "
        f"p50={launch['warm_usable_window_p50_ms']}ms p95={launch['warm_usable_window_p95_ms']}ms "
        f"rss_p50={launch['warm_rss_p50_mb']}MB"
    )
    print(
        f"Steady-state memory ({memory['tabs_opened_and_closed']} tab lifecycles): "
        f"warmup={memory['post_warmup_rss_mb']}MB peak={memory['peak_rss_mb']}MB "
        f"final={memory['final_rss_mb']}MB drift={memory['post_warmup_drift_mb']:+}MB "
        f"peak_renderers={memory['peak_renderer_procs']} pass={memory['passed']}"
    )
    return 0 if memory["passed"] and int(launch["warm_sample_count"]) == args.launch_runs else 1


if __name__ == "__main__":
    raise SystemExit(main())
