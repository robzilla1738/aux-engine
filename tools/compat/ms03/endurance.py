#!/usr/bin/env python3
"""Moonshot 03 endurance gate: 12 tabs, one hour, ≥100 mixed operations (node Q).

Plan wording this encodes, verbatim: *"12 tabs, one hour, ≥100 mixed operations,
zero unexpected crashes or stalls, no wrong-view commits. Last warmed ten-minute
median footprint within 10% of first comparable interval."*

The gate fails on any of:

* fewer than `--tabs` tabs still open at the end,
* fewer than `--min-ops` operations executed,
* any crash, non-zero exit or missing terminal close,
* a stall — no trace activity at all for longer than `--stall-s`,
* a wrong-view commit — a navigation committing into a tab that is not the one
  that was active when it started,
* footprint drift over 10 % between the first warmed window and the last one.

Footprint is whole-tree resident memory (host plus every renderer child), sampled
at 1 Hz, and the compared windows are medians so one allocation spike cannot move
the gate. The first `--warm-s` seconds are excluded from both windows.

A short run is a smoke test, not the gate: `--duration-s 120 --warm-s 20
--window-s 40` keeps the shape and finishes in minutes.

Usage:
    python3 endurance.py --duration-s 3600 --out-dir evidence/perf/moonshot03/endurance
    python3 endurance.py --duration-s 120 --warm-s 20 --window-s 40 --min-ops 100
"""

from __future__ import annotations

import argparse
import json
import os
import statistics
import subprocess
import sys
import threading
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

import lock  # noqa: E402
import replay  # noqa: E402
import trace as trace_mod  # noqa: E402
from serve import FixtureServer  # noqa: E402

REPO = Path(__file__).resolve().parents[3]
PLAN_DRIFT_PCT = 10.0
DEFAULT_TABS = 12
DEFAULT_MIN_OPS = 100

ROUTES = ["/", "/alt", "/tall", "/form", "/frames", "/quiet", "/loading"]

# One cycle is six mixed operations. 1.2 s is the *budgeted* cost including the
# navigation the waits cannot predict, so a one-hour script finishes inside its
# own timeout instead of being closed by it.
CYCLE_OPS = 6
CYCLE_MS = 1200


def build_script(origin: str, tabs: int, duration_s: int) -> tuple[str, int]:
    """Returns a script that opens `tabs` tabs, churns mixed ops, then closes."""
    # `wait_idle` returns at once on a settled page, so the first tab needs a
    # real settle before a second surface is bound (otherwise the bind races the
    # initial install and reports "surface generation 1 is already installed").
    lines = ["wait_idle 15000", "wait_ms 1200"]
    for index in range(1, tabs):
        lines.append(f"open_tab {origin}{ROUTES[index % len(ROUTES)]}")
        lines.append("wait_ms 800")
    # Every tab must have bound its surface before the count is asserted.
    lines.append("wait_ms 1500")
    lines.append(f"assert_tab_count {tabs}")

    cycles = max(1, duration_s * 1000 // CYCLE_MS)
    routes = [f"{origin}{route}" for route in ROUTES]
    for cycle in range(cycles):
        target = routes[cycle % len(routes)]
        # Mixed, non-destructive: switch tab, scroll, reload, navigate, scroll up.
        lines.append("key ctrl+tab")  # next tab
        lines.append("wait_ms 100")
        lines.append("scroll_down 240")
        lines.append("wait_ms 100")
        lines.append("scroll_up 120")
        lines.append("wait_ms 100")
        lines.append("click_reload_or_stop")
        lines.append("wait_ms 150")
        lines.append("click_omnibox")
        lines.append(f"type {target}")
        lines.append("key Enter")
        lines.append("wait_ms 150")
    lines.append(f"assert_tab_count {tabs}")
    lines.append("close")
    return "\n".join(lines) + "\n", cycles * CYCLE_OPS


def tree_rss_kb(pid: int) -> tuple[int, int]:
    """`(tree_kb, process_count)` over the host and its descendants."""
    total = 0
    count = 0
    frontier = [pid]
    seen = set()
    while frontier:
        current = frontier.pop()
        if current in seen:
            continue
        seen.add(current)
        done = subprocess.run(
            ["ps", "-o", "rss=", "-p", str(current)], capture_output=True, text=True, check=False
        )
        value = done.stdout.strip()
        if value.isdigit():
            total += int(value)
            count += 1
        kids = subprocess.run(
            ["pgrep", "-P", str(current)], capture_output=True, text=True, check=False
        )
        frontier.extend(int(part) for part in kids.stdout.split() if part.isdigit())
    return total, count


def _read_host_events(path: Path) -> list[dict[str, Any]]:
    """Reads the host `aux-engine/trace@1` stream into ordered dicts.

    The shell writes its own kind names (`nav_commit`, `frame_present`, …). The
    gate counts and checks the frozen names (`nav_committed`, `nav_started`), so
    every line goes through the same translator `replay` uses.
    """
    events: list[dict[str, Any]] = []
    if not path.is_file():
        return events
    for raw in path.read_text(encoding="utf-8").splitlines():
        if not raw.strip():
            continue
        try:
            event = json.loads(raw)
        except json.JSONDecodeError:
            continue
        translated = replay.translate(event)
        if not translated:
            events.append(event)
            continue
        for _, kind, fields in translated:
            events.append({**event, **fields, "kind": kind})
    return events


def wrong_view_commits(events: list[dict[str, Any]]) -> list[str]:
    """Finds commits landing in a tab that was not active when they started."""
    active_tab = None
    started: dict[int, int] = {}
    problems: list[str] = []
    for event in events:
        kind = event["kind"]
        if kind == "tab_activate":
            active_tab = event.get("tab")
        if kind == "nav_started" and event.get("nav") is not None:
            started[int(event["nav"])] = active_tab
        if kind == "nav_committed":
            nav = event.get("nav")
            owner = started.get(int(nav)) if nav is not None else None
            # `active_tab` here is the tab at commit time. A commit is wrong-view
            # when the tab it belonged to stopped being active before it landed.
            if owner is not None and active_tab is not None and owner != active_tab:
                problems.append(
                    f"nav {nav} started in tab {owner} but committed while tab {active_tab} was active"
                )
    return problems


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--duration-s", type=int, default=3600)
    parser.add_argument("--tabs", type=int, default=DEFAULT_TABS)
    parser.add_argument("--min-ops", type=int, default=DEFAULT_MIN_OPS)
    parser.add_argument("--warm-s", type=int, default=300)
    parser.add_argument("--window-s", type=int, default=600)
    parser.add_argument("--stall-s", type=float, default=20.0)
    parser.add_argument("--max-drift-pct", type=float, default=PLAN_DRIFT_PCT)
    parser.add_argument("--out-dir", type=Path, default=REPO / "evidence/perf/moonshot03/endurance")
    parser.add_argument("--shell", type=Path, default=replay.SHELL)
    parser.add_argument("--no-lock", action="store_true")
    parser.add_argument("--conditions", type=Path,
                        default=REPO / "evidence/perf/moonshot03/conditions.json")
    args = parser.parse_args(argv)

    if args.shell is not None:
        replay.SHELL = args.shell.resolve()
        replay.RENDERER = replay.SHELL.parent / "ae-renderer"
    if not replay.SHELL.is_file():
        print(f"missing {replay.SHELL}", file=sys.stderr)
        return 2

    slot = None
    if not args.no_lock and not os.environ.get(lock.HELD_ENV):
        try:
            slot = lock.Held(lock.DEFAULT_LOCK, f"endurance {args.duration_s}s")
            slot.__enter__()
        except lock.SlotBusy as busy:
            print(f"measurement slot busy: {busy}", file=sys.stderr)
            return 3

    drift_note = ""
    if args.conditions.is_file():
        done = subprocess.run(
            [sys.executable, str(Path(__file__).parent / "conditions.py"), "assert",
             "--against", str(args.conditions)], capture_output=True, text=True, check=False)
        if done.returncode != 0:
            drift_note = (done.stdout + done.stderr).strip()

    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    run_dir = args.out_dir / f"{replay.BASE_SHA[:12]}-{stamp}"
    run_dir.mkdir(parents=True, exist_ok=True)

    with FixtureServer(block_seconds=0.4) as origin:
        script, planned_ops = build_script(origin.base_url, args.tabs, args.duration_s)
        (run_dir / "endurance.script").write_text(script, encoding="utf-8")
        trace1 = run_dir / "host-trace.jsonl"
        env = dict(os.environ)
        env["AUX_TRACE_JSONL"] = str(trace1)
        env["AUX_CLIPBOARD_ISOLATED"] = "1"
        env["TMPDIR"] = str(run_dir / "tmp")
        (run_dir / "tmp").mkdir(exist_ok=True)

        argv_proc = [str(replay.SHELL), "window", f"{origin.base_url}/", "--width", "1120",
                     "--height", "760", "--theme", "light",
                     "--timeout-ms", str((args.duration_s + 300) * 1000),
                     "--script", str(run_dir / "endurance.script")]
        started_ns = replay.mono_ns()
        proc = subprocess.Popen(argv_proc, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                text=True, env=env, cwd=str(REPO), start_new_session=True)

        stop = threading.Event()
        samples: list[dict[str, Any]] = []
        activity: list[float] = []

        def watch_trace() -> None:
            offset = 0
            while not stop.is_set():
                try:
                    size = trace1.stat().st_size
                except OSError:
                    time.sleep(0.25)
                    continue
                if size > offset:
                    offset = size
                    activity.append((replay.mono_ns() - started_ns) / 1e9)
                time.sleep(0.25)

        def sample() -> None:
            while not stop.is_set():
                elapsed = (replay.mono_ns() - started_ns) / 1e9
                kb, procs = tree_rss_kb(proc.pid)
                samples.append({"t_s": round(elapsed, 3), "tree_rss_kb": kb, "processes": procs})
                time.sleep(1.0)

        threads = [threading.Thread(target=watch_trace, daemon=True),
                   threading.Thread(target=sample, daemon=True)]
        for thread in threads:
            thread.start()
        print(f"running {args.duration_s}s, {args.tabs} tabs, ~{planned_ops} planned operations")
        try:
            proc.wait(timeout=args.duration_s + 600)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
        elapsed_s = (replay.mono_ns() - started_ns) / 1e9
        stop.set()
        for thread in threads:
            thread.join(timeout=3)
        stdout, stderr = proc.communicate()

    receipt: dict[str, str] = {}
    for line in stdout.splitlines():
        if "=" in line:
            key, value = line.split("=", 1)
            receipt.setdefault(key.strip(), value.strip())

    events = _read_host_events(trace1)
    committed = sum(1 for e in events if e["kind"] == "nav_committed")
    stalls = []
    for previous, current in zip(activity, activity[1:]):
        if current - previous > args.stall_s:
            stalls.append(round(current - previous, 1))

    def window_median(start_s: float, end_s: float) -> float | None:
        rows = [s["tree_rss_kb"] for s in samples if start_s <= s["t_s"] <= end_s]
        return statistics.median(rows) if rows else None

    first_window = window_median(args.warm_s, args.warm_s + args.window_s)
    last_window = window_median(max(0.0, elapsed_s - args.window_s), elapsed_s)
    drift_pct = None
    if first_window and last_window:
        drift_pct = round((last_window - first_window) / first_window * 100.0, 2)

    failures: list[str] = []
    tabs_final = int(receipt.get("tabs", 0) or 0)
    if proc.returncode != 0:
        failures.append(f"nonzero-exit:{proc.returncode}")
    if receipt.get("close_reason") != "user-closed":
        failures.append(f"no-terminal-close:{receipt.get('close_reason') or 'empty'}")
    if receipt.get("crashed") == "true":
        failures.append("crashed")
    if tabs_final < args.tabs:
        failures.append(f"tabs-below-target:{tabs_final}<{args.tabs}")
    if committed < args.min_ops:
        failures.append(f"ops-below-target:{committed}<{args.min_ops}")
    if stalls:
        failures.append(f"stalls-over:{args.stall_s}s:{stalls}")
    if drift_pct is None:
        failures.append("no-comparable-footprint-window")
    elif drift_pct > args.max_drift_pct:
        failures.append(f"footprint-drift:{drift_pct}%>{args.max_drift_pct}%")
    wrong = wrong_view_commits(events)
    failures.extend(wrong)

    report = {
        "schema": "aux-engine/moonshot03-endurance@1",
        "base_sha": replay.BASE_SHA,
        "binaries": {"shell": str(replay.SHELL), "shell_sha256": replay._sha256(replay.SHELL),
                     "renderer_sha256": replay._sha256(replay.RENDERER)},
        "started_at": stamp,
        "duration_s": round(elapsed_s, 1),
        "tabs_target": args.tabs,
        "tabs_final": tabs_final,
        "planned_ops": planned_ops,
        "committed_navigations": committed,
        "min_ops": args.min_ops,
        "stall_threshold_s": args.stall_s,
        "stalls": stalls,
        "footprint_kb": {"first_window_median": first_window, "last_window_median": last_window,
                         "drift_pct": drift_pct, "gate_pct": args.max_drift_pct},
        "peak_tree_rss_kb": max((s["tree_rss_kb"] for s in samples), default=0),
        "max_processes": max((s["processes"] for s in samples), default=0),
        "wrong_view_commits": wrong,
        "condition_drift": drift_note,
        "receipt": receipt,
        "stderr_tail": stderr.strip()[-400:],
        "failures": failures,
        "passed": not failures,
    }
    (run_dir / "summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    (run_dir / "samples.json").write_text(json.dumps(samples, indent=2) + "\n", encoding="utf-8")
    if slot is not None:
        slot.__exit__()

    print(json.dumps({k: report[k] for k in
                      ("passed", "duration_s", "tabs_final", "committed_navigations",
                       "footprint_kb", "stalls", "failures")}, indent=2))
    print(f"evidence: {run_dir}")
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
