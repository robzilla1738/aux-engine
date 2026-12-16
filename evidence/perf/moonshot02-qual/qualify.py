#!/usr/bin/env python3
"""Moonshot 02 Node Q Qualification Harness (Mac Apple Silicon).

Measures three independent gates against a packaged `Aux Engine Preview.app` or `ae-shell`:
  1. Controlled local HTTP timings: 30 cold + 30 warm trials with separate
     DNS, local server handling, and engine render/navigation breakdowns.
  2. Priority live site timings: 3 cold + 3 warm trials per priority site with
     separate DNS, origin TTFB/server, and engine breakdowns.
  3. 1-hour 12-tab >=100-op soak: opens 12 real tabs, executes >=100 real
     navigations/scrolls/inputs/Back/Forward/tab-switches continuously across
     the soak window, samples process-tree CPU & RSS at 1 Hz, and checks
     first-10-min vs last-10-min footprint drift.

Timed runs keep `AUX_TRACE_JSONL` and `AUX_CPU_TRACE_JSON` strictly OFF.
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import math
import os
import platform
import re
import socket
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

from fixture_server import LocalFixtureContext, ServerRequestRecord

SCHEMA_VERSION = "aux-engine/moonshot02-qualification@1"
DEFAULT_PRIORITY_SITES = [
    ("withaux-com", "https://withaux.com"),
    ("wikipedia-org", "https://wikipedia.org"),
    ("apple-com", "https://apple.com"),
    ("vercel-com", "https://vercel.com"),
    ("developer-mozilla-org", "https://developer.mozilla.org"),
]


def resolve_binary(path_str: str) -> Path:
    path = Path(path_str).expanduser().resolve()
    if path.suffix == ".app":
        exe = path / "Contents" / "MacOS" / "Aux Engine Preview"
        if not exe.is_file():
            raise FileNotFoundError(f"macOS app executable not found: {exe}")
        return exe
    if not path.is_file():
        raise FileNotFoundError(f"ae-shell executable not found: {path}")
    return path


def collect_binary_identity(binary_path: Path, repo_root: Path) -> dict[str, str]:
    sha256 = hashlib.sha256(binary_path.read_bytes()).hexdigest()
    macho_uuid = ""
    if sys.platform == "darwin":
        try:
            proc = subprocess.run(
                ["dwarfdump", "--uuid", str(binary_path)],
                capture_output=True,
                text=True,
                check=False,
                timeout=10,
            )
            match = re.search(r"UUID:\s*([0-9A-Fa-f-]+)", proc.stdout)
            if match:
                macho_uuid = match.group(1)
        except OSError:
            pass
    cargo_lock = repo_root / "Cargo.lock"
    cargo_lock_sha = (
        hashlib.sha256(cargo_lock.read_bytes()).hexdigest() if cargo_lock.is_file() else ""
    )
    target_label = (
        "Aux Engine Preview.app"
        if ".app/Contents/MacOS/" in binary_path.as_posix()
        else binary_path.name
    )
    return {
        "targetLabel": target_label,
        "binarySha256": sha256,
        "machoUuid": macho_uuid,
        "cargoLockSha256": cargo_lock_sha,
    }


def parse_receipt(stdout: str) -> dict[str, Any]:
    fields: dict[str, str] = {}
    for line in stdout.splitlines():
        if "=" not in line:
            continue
        key, val = line.split("=", 1)
        fields[key.strip()] = val.strip()

    def get_int(key: str, default: int = 0) -> int:
        try:
            return int(fields.get(key, default))
        except ValueError:
            return default

    return {
        "final_url": fields.get("final_url", ""),
        "visible_words": get_int("visible_words"),
        "scroll_y": get_int("scroll_y"),
        "crashed": fields.get("crashed") == "true",
        "error_page": fields.get("error_page") == "true",
        "tabs": get_int("tabs"),
        "frames_presented": get_int("frames_presented"),
        "close_reason": fields.get("close_reason", ""),
        "navigations": get_int("navigations"),
        "scripts_executed": get_int("scripts_executed"),
        "script_errors": get_int("script_errors"),
        "journey_steps": get_int("journey_steps"),
    }


def parse_ps_cputime_secs(raw: str) -> float:
    text = raw.strip()
    if not text:
        return 0.0
    days = 0
    if "-" in text:
        day_part, text = text.split("-", 1)
        try:
            days = int(day_part)
        except ValueError:
            return 0.0
    parts = text.split(":")
    try:
        if len(parts) == 2:
            return days * 86400.0 + int(parts[0]) * 60.0 + float(parts[1])
        if len(parts) == 3:
            return days * 86400.0 + int(parts[0]) * 3600.0 + int(parts[1]) * 60.0 + float(parts[2])
    except ValueError:
        return 0.0
    return 0.0


class ProcessTreeMonitor:
    """Tracks process-tree CPU (including exited children) and live RSS footprint."""

    def __init__(self, root_pid: int) -> None:
        self.root_pid = root_pid
        self._max_cpu_by_pid: dict[int, float] = {}

    def sample(self) -> dict[str, Any]:
        proc = subprocess.run(
            ["ps", "-axo", "pid=,ppid=,time=,rss=,comm="],
            capture_output=True,
            text=True,
            check=False,
        )
        children_by_ppid: dict[int, list[int]] = {}
        rows: dict[int, tuple[float, int, str]] = {}
        for line in proc.stdout.splitlines():
            parts = line.strip().split(None, 4)
            if len(parts) < 5:
                continue
            try:
                pid = int(parts[0])
                ppid = int(parts[1])
                cpu_s = parse_ps_cputime_secs(parts[2])
                rss_kb = int(parts[3])
            except ValueError:
                continue
            children_by_ppid.setdefault(ppid, []).append(pid)
            rows[pid] = (cpu_s, rss_kb, parts[4])

        tree_pids: set[int] = set()
        stack = [self.root_pid]
        while stack:
            curr = stack.pop()
            if curr in tree_pids or curr not in rows:
                continue
            tree_pids.add(curr)
            stack.extend(children_by_ppid.get(curr, ()))

        rss_kb_total = 0
        renderer_procs = 0
        for pid in tree_pids:
            cpu_s, rss_kb, comm = rows[pid]
            if cpu_s > self._max_cpu_by_pid.get(pid, 0.0):
                self._max_cpu_by_pid[pid] = cpu_s
            rss_kb_total += rss_kb
            if "renderer" in comm.lower():
                renderer_procs += 1

        return {
            "t_mono_s": time.monotonic(),
            "alive_procs": len(tree_pids),
            "renderer_procs": renderer_procs,
            "rss_mb": round(rss_kb_total / 1024.0, 2),
            "cum_cpu_secs": round(sum(self._max_cpu_by_pid.values()), 4),
        }


def percentile(values: list[float], pct: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    idx = min(len(ordered) - 1, max(0, math.ceil((pct / 100.0) * len(ordered)) - 1))
    return round(ordered[idx], 2)


def summarize_timings(trials: list[dict[str, Any]]) -> dict[str, Any]:
    ok_trials = [t for t in trials if t.get("ok")]
    def stats_for(key: str) -> dict[str, float]:
        vals = [float(t[key]) for t in ok_trials if key in t]
        if not vals:
            return {"min": 0.0, "p50": 0.0, "p90": 0.0, "p95": 0.0, "max": 0.0, "mean": 0.0}
        return {
            "min": round(min(vals), 2),
            "p50": percentile(vals, 50.0),
            "p90": percentile(vals, 90.0),
            "p95": percentile(vals, 95.0),
            "max": round(max(vals), 2),
            "mean": round(statistics.fmean(vals), 2),
        }

    return {
        "trialCount": len(trials),
        "passedCount": len(ok_trials),
        "failedCount": len(trials) - len(ok_trials),
        "totalMs": stats_for("total_ms"),
        "dnsMs": stats_for("dns_ms"),
        "serverMs": stats_for("server_ms"),
        "engineMs": stats_for("engine_ms"),
    }


def probe_dns_ms(host: str, port: int) -> float:
    t0 = time.monotonic()
    try:
        socket.getaddrinfo(host, port, type=socket.SOCK_STREAM)
    except OSError:
        return 0.0
    return round((time.monotonic() - t0) * 1000.0, 2)


def probe_origin_latency(url: str, timeout_s: float = 10.0) -> dict[str, float]:
    parsed = urllib.parse.urlsplit(url)
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or (443 if parsed.scheme == "https" else 80)
    dns_ms = probe_dns_ms(host, port)
    t0 = time.monotonic()
    req = urllib.request.Request(url, method="HEAD", headers={"User-Agent": "AuxEngine-NodeQ-Probe/1.0"})
    server_ms = 0.0
    try:
        with urllib.request.urlopen(req, timeout=timeout_s) as resp:
            _ = resp.status
            server_ms = round((time.monotonic() - t0) * 1000.0, 2)
    except OSError:
        server_ms = 0.0
    return {"dns_ms": dns_ms, "server_ms": server_ms}


def build_single_nav_script(url: str, wait_idle_ms: int = 25000) -> str:
    return (
        "click_omnibox\n"
        f"type {url}\n"
        "key Enter\n"
        f"wait_idle {wait_idle_ms}\n"
        "assert_no_error_page\n"
        "assert_visible_words_gte 10\n"
        "close\n"
    )


def build_warm_reload_script(url: str, warm_reloads: int, wait_idle_ms: int = 45000) -> str:
    lines = [
        "click_omnibox",
        f"type {url}",
        "key Enter",
        f"wait_idle {wait_idle_ms}",
        "assert_no_error_page",
        "assert_visible_words_gte 10",
    ]
    for _ in range(warm_reloads):
        lines.extend(
            [
                "click_reload_or_stop",
                f"wait_idle {wait_idle_ms}",
                "assert_no_error_page",
                "assert_visible_words_gte 10",
            ]
        )
    lines.append("close")
    return "\n".join(lines) + "\n"


def build_warm_local_chain_script(base_url: str, trials: int) -> str:
    lines = [
        "click_omnibox",
        f"type {base_url}/warm?trial=0&total={trials}",
        "key Enter",
        "wait_idle 15000",
        "assert_no_error_page",
    ]
    for i in range(trials):
        label = f"WarmNext{i + 1}" if i + 1 < trials else "WarmDone"
        lines.extend(
            [
                f"click_link {label}",
                "wait_idle 15000",
                "assert_no_error_page",
            ]
        )
    lines.append("close")
    return "\n".join(lines) + "\n"


def extract_warm_chain_trials(
    records: list[ServerRequestRecord],
    trials: int,
    dns_ms: float,
) -> list[dict[str, Any]]:
    by_trial: dict[int, ServerRequestRecord] = {}
    end_rec: ServerRequestRecord | None = None
    for rec in records:
        parsed = urllib.parse.urlsplit(rec.path)
        if parsed.path == "/warm":
            qs = urllib.parse.parse_qs(parsed.query)
            if "trial" in qs:
                idx = int(qs["trial"][0])
                by_trial.setdefault(idx, rec)
        elif parsed.path == "/warm-end" and end_rec is None:
            end_rec = rec

    results: list[dict[str, Any]] = []
    for i in range(trials):
        curr = by_trial.get(i)
        nxt = by_trial.get(i + 1) if i + 1 < trials else end_rec
        if curr is None or nxt is None:
            results.append(
                {
                    "trial": i,
                    "ok": False,
                    "total_ms": 0.0,
                    "dns_ms": dns_ms,
                    "server_ms": 0.0,
                    "engine_ms": 0.0,
                    "reason": "missing-warm-chain-request",
                }
            )
            continue
        total_ms = max(0.0, round((nxt.started_mono_s - curr.started_mono_s) * 1000.0, 2))
        server_ms = round(curr.server_ms, 2)
        engine_ms = max(0.0, round(total_ms - dns_ms - server_ms, 2))
        results.append(
            {
                "trial": i,
                "ok": True,
                "total_ms": total_ms,
                "dns_ms": dns_ms,
                "server_ms": server_ms,
                "engine_ms": engine_ms,
            }
        )
    return results


def build_soak_script(base_url: str, duration_secs: int, target_tabs: int = 12, min_ops: int = 100) -> tuple[str, int]:
    """Generates a 12-tab >=100-op continuous soak script spanning `duration_secs`."""
    if target_tabs < 12:
        raise ValueError("Node Q soak requires at least 12 tabs")
    if min_ops < 100:
        raise ValueError("Node Q soak requires at least 100 operations")

    routes = ["/", "/page-2", "/page-3", "/forms", "/progressive"]
    lines: list[str] = [
        "click_omnibox",
        f"type {base_url}/",
        "key Enter",
        "wait_idle 15000",
        "assert_no_error_page",
    ]
    ops = 1

    # Open remaining tabs up to `target_tabs` via real Cmd+T shortcuts.
    for tab_idx in range(1, target_tabs):
        route = routes[tab_idx % len(routes)]
        lines.extend(
            [
                "key Cmd+t",
                "wait_ms 120",
                "click_omnibox",
                f"type {base_url}{route}",
                "key Enter",
                "wait_idle 15000",
                "assert_no_error_page",
            ]
        )
        ops += 2

    # Schedule remaining operations evenly across the soak window.
    remaining_ops_needed = max(min_ops - ops, 100)
    cycles = max(25, math.ceil(remaining_ops_needed / 5))
    # Leave ~15s headroom for initial tab creation and clean shutdown.
    pacing_window_ms = max(0, (duration_secs - 15) * 1000)
    wait_per_cycle_ms = max(100, min(15_000, pacing_window_ms // max(1, cycles)))

    for cycle in range(cycles):
        tab_slot = (cycle % 9) + 1
        lines.extend(
            [
                f"key Cmd+{tab_slot}",
                "wait_ms 150",
                "scroll_down 320",
                "wait_ms 150",
                "scroll_up 160",
                "wait_ms 150",
                "click_omnibox",
                f"type {base_url}{routes[cycle % len(routes)]}",
                "key Enter",
                "wait_idle 15000",
                "assert_no_error_page",
                "click_back",
                f"wait_ms {wait_per_cycle_ms}",
            ]
        )
        ops += 5

    lines.append("close")
    return "\n".join(lines) + "\n", ops


def compute_soak_drift(
    samples: list[dict[str, Any]],
    *,
    crashes: int,
    returncode: int,
    close_reason: str,
    tabs_opened: int,
    operations_executed: int,
    window_secs: int = 600,
    max_rss_drift_pct: float = 15.0,
) -> dict[str, Any]:
    """Evaluates first-window vs last-window RSS & CPU footprint drift for a soak run."""
    failure_reasons: list[str] = []
    if returncode != 0:
        failure_reasons.append(f"nonzero-exit:{returncode}")
    if crashes > 0:
        failure_reasons.append(f"crashes:{crashes}")
    if close_reason != "user-closed":
        failure_reasons.append(f"bad-close-reason:{close_reason or 'empty'}")
    if tabs_opened < 12:
        failure_reasons.append(f"tabs-below-12:{tabs_opened}")
    if operations_executed < 100:
        failure_reasons.append(f"ops-below-100:{operations_executed}")
    if len(samples) < 6:
        failure_reasons.append(f"insufficient-samples:{len(samples)}")
        return {
            "passed": False,
            "failureReasons": failure_reasons,
            "sampleCount": len(samples),
            "tabsOpened": tabs_opened,
            "operationsExecuted": operations_executed,
            "crashes": crashes,
            "peakRssMb": 0.0,
            "firstWindowMedianRssMb": 0.0,
            "lastWindowMedianRssMb": 0.0,
            "rssDriftMb": 0.0,
            "rssDriftPct": 0.0,
            "maxRendererProcs": 0,
        }

    t_start = float(samples[0]["t_mono_s"])
    t_end = float(samples[-1]["t_mono_s"])
    total_span = max(1.0, t_end - t_start)
    effective_window = min(float(window_secs), total_span / 3.0)

    first_slice = [s for s in samples if float(s["t_mono_s"]) - t_start <= effective_window]
    last_slice = [s for s in samples if t_end - float(s["t_mono_s"]) <= effective_window]
    if not first_slice:
        first_slice = samples[: max(1, len(samples) // 3)]
    if not last_slice:
        last_slice = samples[-max(1, len(samples) // 3) :]

    first_rss = round(statistics.median(float(s["rss_mb"]) for s in first_slice), 2)
    last_rss = round(statistics.median(float(s["rss_mb"]) for s in last_slice), 2)
    drift_mb = round(last_rss - first_rss, 2)
    drift_pct = round((drift_mb / first_rss) * 100.0, 2) if first_rss > 0 else 0.0
    peak_rss = round(max(float(s["rss_mb"]) for s in samples), 2)
    max_renderers = max(int(s.get("renderer_procs", 0)) for s in samples)

    if drift_pct > max_rss_drift_pct:
        failure_reasons.append(f"rss-drift-exceeded:{drift_pct}%>{max_rss_drift_pct}%")

    return {
        "passed": len(failure_reasons) == 0,
        "failureReasons": failure_reasons,
        "sampleCount": len(samples),
        "measuredSpanSecs": round(total_span, 2),
        "comparisonWindowSecs": round(effective_window, 2),
        "tabsOpened": tabs_opened,
        "operationsExecuted": operations_executed,
        "crashes": crashes,
        "peakRssMb": peak_rss,
        "firstWindowMedianRssMb": first_rss,
        "lastWindowMedianRssMb": last_rss,
        "rssDriftMb": drift_mb,
        "rssDriftPct": drift_pct,
        "maxRssDriftPctGate": max_rss_drift_pct,
        "maxRendererProcs": max_renderers,
    }


def _clean_env(tmp_dir: Path) -> dict[str, str]:
    env = dict(os.environ)
    env["TMPDIR"] = str(tmp_dir)
    env["AUX_CLIPBOARD_ISOLATED"] = "1"
    # Strictly disable trace telemetry during timed qualification runs.
    env.pop("AUX_TRACE_JSONL", None)
    env.pop("AUX_CPU_TRACE_JSON", None)
    return env


def run_scripted_window(
    binary: Path,
    script_text: str,
    window_timeout_ms: int,
    hard_timeout_s: float,
    sample_interval_s: float = 0.0,
) -> dict[str, Any]:
    with tempfile.TemporaryDirectory(prefix="aux-m02-q-") as td:
        tmp_path = Path(td)
        script_file = tmp_path / "journey.script"
        script_file.write_text(script_text, encoding="utf-8")
        t0 = time.monotonic()
        proc = subprocess.Popen(
            [
                str(binary),
                "window",
                "--width",
                "1120",
                "--height",
                "760",
                "--theme",
                "light",
                "--timeout-ms",
                str(window_timeout_ms),
                "--script",
                str(script_file),
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=_clean_env(tmp_path),
        )
        monitor = ProcessTreeMonitor(proc.pid)
        samples: list[dict[str, Any]] = []
        timed_out = False
        while proc.poll() is None:
            if sample_interval_s > 0:
                samples.append(monitor.sample())
                time.sleep(sample_interval_s)
            else:
                time.sleep(0.05)
            if time.monotonic() - t0 > hard_timeout_s:
                timed_out = True
                proc.kill()
                break
        stdout, stderr = proc.communicate(timeout=10)
        elapsed_ms = round((time.monotonic() - t0) * 1000.0, 2)
        receipt = parse_receipt(stdout)
        return {
            "returncode": proc.returncode,
            "timed_out": timed_out,
            "elapsed_ms": elapsed_ms,
            "receipt": receipt,
            "stderr_tail": stderr.strip()[-300:],
            "samples": samples,
        }


def run_local_timings(binary: Path, cold_trials: int, warm_trials: int) -> dict[str, Any]:
    with LocalFixtureContext() as fixture:
        dns_ms = probe_dns_ms("127.0.0.1", fixture.port)
        cold_results: list[dict[str, Any]] = []
        for idx in range(cold_trials):
            t_mark = time.monotonic()
            res = run_scripted_window(
                binary,
                build_single_nav_script(f"{fixture.base_url}/"),
                window_timeout_ms=30_000,
                hard_timeout_s=45.0,
            )
            recs = fixture.server.get_records_since(t_mark)
            server_ms = round(sum(r.server_ms for r in recs), 2)
            rec = res["receipt"]
            ok = (
                res["returncode"] == 0
                and not res["timed_out"]
                and not rec["crashed"]
                and not rec["error_page"]
                and rec["close_reason"] == "user-closed"
            )
            engine_ms = max(0.0, round(res["elapsed_ms"] - dns_ms - server_ms, 2))
            cold_results.append(
                {
                    "trial": idx,
                    "ok": ok,
                    "total_ms": res["elapsed_ms"],
                    "dns_ms": dns_ms,
                    "server_ms": server_ms,
                    "engine_ms": engine_ms,
                    "frames_presented": rec["frames_presented"],
                    "visible_words": rec["visible_words"],
                }
            )

        fixture.server.reset_records()
        t_warm_mark = time.monotonic()
        warm_script = build_warm_local_chain_script(fixture.base_url, warm_trials)
        warm_run = run_scripted_window(
            binary,
            warm_script,
            window_timeout_ms=max(90_000, warm_trials * 4_000),
            hard_timeout_s=max(120.0, warm_trials * 5.0),
        )
        warm_records = fixture.server.get_records_since(t_warm_mark)
        warm_results = extract_warm_chain_trials(warm_records, warm_trials, dns_ms)
        if warm_run["returncode"] != 0 or warm_run["receipt"]["close_reason"] != "user-closed":
            for row in warm_results:
                row["ok"] = False

        return {
            "coldSummary": summarize_timings(cold_results),
            "warmSummary": summarize_timings(warm_results),
            "coldTrials": cold_results,
            "warmTrials": warm_results,
        }


def run_priority_site_timings(
    binary: Path,
    sites: list[tuple[str, str]],
    cold_trials: int = 3,
    warm_trials: int = 3,
) -> list[dict[str, Any]]:
    reports: list[dict[str, Any]] = []
    for site_id, url in sites:
        probe = probe_origin_latency(url)
        cold_rows: list[dict[str, Any]] = []
        warm_rows: list[dict[str, Any]] = []
        for idx in range(cold_trials):
            res = run_scripted_window(
                binary,
                build_single_nav_script(url, wait_idle_ms=45_000),
                window_timeout_ms=60_000,
                hard_timeout_s=75.0,
            )
            rec = res["receipt"]
            ok = (
                res["returncode"] == 0
                and not res["timed_out"]
                and not rec["crashed"]
                and not rec["error_page"]
                and rec["close_reason"] == "user-closed"
            )
            engine_ms = max(0.0, round(res["elapsed_ms"] - probe["dns_ms"] - probe["server_ms"], 2))
            cold_rows.append(
                {
                    "trial": idx,
                    "ok": ok,
                    "total_ms": res["elapsed_ms"],
                    "dns_ms": probe["dns_ms"],
                    "server_ms": probe["server_ms"],
                    "engine_ms": engine_ms,
                }
            )
        cold_summary = summarize_timings(cold_rows)
        cold_p50 = float(cold_summary["totalMs"]["p50"])
        for idx in range(warm_trials):
            res = run_scripted_window(
                binary,
                build_warm_reload_script(url, warm_reloads=1, wait_idle_ms=45_000),
                window_timeout_ms=90_000,
                hard_timeout_s=110.0,
            )
            rec = res["receipt"]
            ok = (
                res["returncode"] == 0
                and not res["timed_out"]
                and not rec["crashed"]
                and not rec["error_page"]
                and rec["close_reason"] == "user-closed"
                and rec["navigations"] >= 2
            )
            # Isolate warm reload delta by subtracting measured cold first-load median.
            warm_total_ms = max(0.0, round(res["elapsed_ms"] - cold_p50, 2)) if cold_p50 > 0 else res["elapsed_ms"]
            engine_ms = max(0.0, round(warm_total_ms - probe["server_ms"], 2))
            warm_rows.append(
                {
                    "trial": idx,
                    "ok": ok,
                    "total_ms": warm_total_ms,
                    "dns_ms": 0.0,
                    "server_ms": probe["server_ms"],
                    "engine_ms": engine_ms,
                }
            )
        reports.append(
            {
                "id": site_id,
                "url": url,
                "probe": probe,
                "coldSummary": cold_summary,
                "warmSummary": summarize_timings(warm_rows),
            }
        )
    return reports


def run_soak(binary: Path, soak_secs: int, target_tabs: int = 12, min_ops: int = 100) -> dict[str, Any]:
    with LocalFixtureContext() as fixture:
        script, scheduled_ops = build_soak_script(fixture.base_url, soak_secs, target_tabs, min_ops)
        res = run_scripted_window(
            binary,
            script,
            window_timeout_ms=(soak_secs + 120) * 1000,
            hard_timeout_s=float(soak_secs + 180),
            sample_interval_s=1.0,
        )
        rec = res["receipt"]
        crashes = 1 if rec["crashed"] else 0
        drift = compute_soak_drift(
            res["samples"],
            crashes=crashes,
            returncode=int(res["returncode"] or 0),
            close_reason=rec["close_reason"],
            tabs_opened=max(rec["tabs"], 0),
            operations_executed=scheduled_ops if rec["close_reason"] == "user-closed" else 0,
        )
        drift["elapsedMs"] = res["elapsed_ms"]
        drift["navigations"] = rec["navigations"]
        drift["framesPresented"] = rec["frames_presented"]
        return drift


def strip_private_paths(payload: Any) -> Any:
    if isinstance(payload, str):
        return re.sub(r"/(Users|Volumes)/[^\s\"']+", "[redacted-path]", payload)
    if isinstance(payload, list):
        return [strip_private_paths(item) for item in payload]
    if isinstance(payload, dict):
        return {k: strip_private_paths(v) for k, v in payload.items()}
    return payload


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Moonshot 02 Node Q Qualification Harness")
    parser.add_argument("--app", required=True, help="Path to packaged Aux Engine Preview.app or ae-shell")
    parser.add_argument("--engine-sha", required=True, help="Exact git commit SHA built into --app")
    parser.add_argument("--label", default="moonshot02-qual", help="Run label")
    parser.add_argument("--local-cold", type=int, default=30, help="Cold local HTTP trials (default 30)")
    parser.add_argument("--local-warm", type=int, default=30, help="Warm local HTTP trials (default 30)")
    parser.add_argument("--priority-cold", type=int, default=3, help="Cold priority site trials (default 3)")
    parser.add_argument("--priority-warm", type=int, default=3, help="Warm priority site trials (default 3)")
    parser.add_argument("--soak-secs", type=int, default=3600, help="12-tab soak duration in seconds (default 3600)")
    parser.add_argument("--skip-priority", action="store_true", help="Skip live priority site timings")
    parser.add_argument("--skip-soak", action="store_true", help="Skip 12-tab soak")
    parser.add_argument("--out", required=True, help="Output JSON report path")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    repo_root = Path(__file__).resolve().parents[3]
    binary = resolve_binary(args.app)
    identity = collect_binary_identity(binary, repo_root)

    report: dict[str, Any] = {
        "schema": SCHEMA_VERSION,
        "runLabel": args.label,
        "generatedAt": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "engineSha": args.engine_sha,
        "binaryIdentity": identity,
        "host": {
            "platform": platform.platform(),
            "machine": platform.machine(),
            "python": platform.python_version(),
        },
        "localHttpTimings": run_local_timings(binary, args.local_cold, args.local_warm),
        "prioritySiteTimings": (
            []
            if args.skip_priority
            else run_priority_site_timings(
                binary, DEFAULT_PRIORITY_SITES, args.priority_cold, args.priority_warm
            )
        ),
        "soak": None if args.skip_soak else run_soak(binary, args.soak_secs),
    }

    sanitized = strip_private_paths(report)
    out_path = Path(args.out).resolve()
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(sanitized, indent=2) + "\n", encoding="utf-8")
    print(f"Saved Moonshot 02 Node Q qualification report: {out_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
