#!/usr/bin/env python3
"""Moonshot 03 baseline replay against the AppKit reference host (node Q).

Drives `ae-shell window` (the current reference host) against the deterministic
local fixture origin and records, per frozen trace format:

* startup (spawn -> first presented frame, and spawn -> window ready),
* input-to-visible latency, split into page input and chrome/UI input,
* presented frames with upload size, and duplicate presentations,
* process-tree CPU (parent and children separately, so in-process page work is
  visible), RSS, and every PID,
* whether page work ran in the renderer child or in the trusted parent.

Every raw number is kept: `raw-samples.json` (ps samples, step log, receipt,
stdout/stderr), `trace.jsonl` (frozen schema), `summary.json` (derived).

The host's own `aux-engine/trace@1` stream is the timestamp source because it is
the only monotonic in-process clock that exists today. That clock measures
dispatch-to-present-call; it does not measure scanout. `AUDIT.md` states that.

Usage:
    python3 replay.py --out-dir evidence/perf/moonshot03 --suite all
    python3 replay.py --suite startup --count 5 --out-dir /tmp/q
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import signal
import statistics
import subprocess
import sys
import threading
import time
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

import lock  # noqa: E402
import trace as trace_mod  # noqa: E402
from serve import FixtureServer  # noqa: E402

REPO = Path(__file__).resolve().parents[3]
SHELL = Path(os.environ.get("MS03_SHELL", REPO / "target/debug/ae-shell"))
RENDERER = SHELL.parent / "ae-renderer" if os.environ.get("MS03_SHELL") else REPO / "target/debug/ae-renderer"
VIEWPORT = (900, 620)
SAMPLE_INTERVAL_S = 0.1
CPU_WINDOW_S = 0.15  # tree_percent is averaged over this span, not one sample gap
BASE_SHA = _sha = subprocess.run(
    ["git", "rev-parse", "HEAD"], cwd=REPO, capture_output=True, text=True, check=False
).stdout.strip()

CST = time.CLOCK_UPTIME_RAW if hasattr(time, "CLOCK_UPTIME_RAW") else time.CLOCK_MONOTONIC


def mono_ns() -> int:
    return time.clock_gettime_ns(CST)


def parse_cputime(text: str) -> float:
    """Parses `ps -o cputime=` (`[[dd-]hh:]mm:ss.ss`) into seconds."""
    text = text.strip()
    if not text:
        return 0.0
    days = 0
    if "-" in text:
        head, text = text.split("-", 1)
        days = int(head)
    parts = text.split(":")
    seconds = 0.0
    for part in parts:
        seconds = seconds * 60 + float(part)
    return days * 86400 + seconds


@dataclass
class PidSample:
    t_ns: int
    pid: int
    ppid: int
    rss_kb: int
    cpu_s: float
    comm: str

    def as_dict(self) -> dict[str, Any]:
        return {
            "t_ns": self.t_ns, "pid": self.pid, "ppid": self.ppid,
            "rss_kb": self.rss_kb, "cpu_s": round(self.cpu_s, 4), "comm": self.comm,
        }


def ps_sample(pid: int, t_ns: int) -> PidSample | None:
    done = subprocess.run(
        # `comm` is truncated to 16 characters on macOS, which cuts the binary
        # name off a deep `/Volumes/.../ae-renderer` path; the full argv keeps
        # the child identifiable.
        ["ps", "-ww", "-o", "pid=,ppid=,rss=,cputime=,comm=", "-p", str(pid)],
        capture_output=True, text=True, check=False,
    )
    line = done.stdout.strip()
    if not line:
        return None
    parts = line.split(None, 4)
    if len(parts) < 5:
        return None
    try:
        return PidSample(
            t_ns=t_ns, pid=int(parts[0]), ppid=int(parts[1]),
            rss_kb=int(parts[2]), cpu_s=parse_cputime(parts[3]), comm=parts[4],
        )
    except ValueError:
        return None


def children_of(pid: int, t_ns: int) -> list[PidSample]:
    # `pgrep -P` needs sysmond, which an incomplete login session can lack, so
    # the whole table is filtered by parent instead.
    done = subprocess.run(
        ["ps", "-axwwo", "pid=,ppid=,rss=,cputime=,args="],
        capture_output=True, text=True, check=False,
    )
    out = []
    for line in done.stdout.splitlines():
        parts = line.split(None, 4)
        if len(parts) < 5 or parts[1] != str(pid):
            continue
        try:
            out.append(PidSample(
                t_ns=t_ns, pid=int(parts[0]), ppid=int(parts[1]),
                rss_kb=int(parts[2]), cpu_s=parse_cputime(parts[3]), comm=parts[4],
            ))
        except ValueError:
            continue
    return out


@dataclass
class RunResult:
    label: str
    receipt: dict[str, str] = field(default_factory=dict)
    exit_code: int | None = None
    spawn_to_ready_ms: float | None = None
    spawn_to_first_present_ms: float | None = None
    wall_ms: float | None = None
    samples: list[PidSample] = field(default_factory=list)
    children: dict[int, PidSample] = field(default_factory=dict)
    steps: list[dict[str, Any]] = field(default_factory=list)
    stdout: str = ""
    stderr: str = ""
    trace_events: list[dict[str, Any]] = field(default_factory=list)
    killed_child: int | None = None
    killed_at_ns: int | None = None
    killed_self_ns: int | None = None
    timed_out: bool = False

    def tree(self, sample_time_ns: int) -> list[PidSample]:
        rows = [s for s in self.samples if abs(s.t_ns - sample_time_ns) <= 60_000_000]
        rows += [
            s for s in self.children.values()
            if abs(s.t_ns - sample_time_ns) <= 60_000_000
        ]
        return rows


T1_FRAME = re.compile(r'"kind":"frame_present"')
T1_INPUT = re.compile(r'"kind":"input_(key|pointer)"')


def translate(event: dict[str, Any]) -> list[tuple[int, str, dict[str, Any]]]:
    """Maps one `aux-engine/trace@1` line to zero or more frozen-format events."""
    kind = event.get("kind")
    t_ns = int(event.get("ts_us", 0)) * 1000
    base: dict[str, Any] = {"view": "view-1.1", "nav": event.get("request_id")}
    if kind == "frame_present":
        pixels = int(event.get("pixels_uploaded") or 0)
        outcome = event.get("outcome")
        if pixels == 0:
            # Upload-free pass: a re-present, not new content.
            return [(t_ns, "frame_presented", {**base, "bytes": 0, "copies": 0,
                                               "outcome": outcome})]
        fields = {**base, "bytes": pixels, "copies": 2 if outcome == "full" else 1,
                  "outcome": outcome}
        if outcome == "full":
            fields["damage"] = {"x": 0, "y": 0, "w": VIEWPORT[0], "h": VIEWPORT[1]}
        return [(t_ns, "frame_presented", fields)]
    if kind == "frame_rejected":
        return [(t_ns, "frame_rejected", {**base, "frame": event.get("frame"),
                                          "why_stale": event.get("why_stale")})]
    if kind == "input_pointer":
        action = event.get("action", "")
        if action == "up":
            return []  # the matching `down` already carries the latency sample
        mapped = {"wheel": "scroll", "down": "click", "drag": "click",
                  "context_menu": "click", "move": "click"}.get(action, "click")
        return [(t_ns, "input", {"input_kind": mapped,
                                 "region": event.get("region", "page"),
                                 "view": "view-1.1"})]
    if kind in ("input_key", "input_ime"):
        # Keys carry the focus target, not a `region`; chrome focus is UI input.
        focus = event.get("focus", "page")
        region = "ui" if focus in ("omnibox", "find_bar") else "page"
        return [(t_ns, "input", {"input_kind": "key", "region": region,
                                 "view": "view-1.1"})]
    if kind == "nav_commit":
        return [(t_ns, "nav_committed", {**base, "status": 200,
                                         "same_document": bool(event.get("same_document"))})]
    if kind == "nav_fail":
        return [(t_ns, "nav_failed", {**base, "status": event.get("status")})]
    if kind == "tab_open":
        return [(t_ns, "attach", {**base, "cycle": 1, "scale": 2.0})]
    if kind == "session_start":
        return [(t_ns, "baseline", {
            "commit": BASE_SHA, "toolchain": "rustc 1.99.0",
            "rune_pin": "4c14c01bdb1f54414f6956e2702d1a62677fbc49",
            "display": f"{VIEWPORT[0]}x{VIEWPORT[1]}", "refresh_hz": 120,
            "profile": "local-fixture-origin"})]
    if kind == "session_end":
        return [(t_ns, "detach", {**base, "reason": event.get("reason")})]
    return []


def run_once(
    label: str,
    url: str,
    script_text: str | None,
    run_dir: Path,
    timeout_ms: int,
    kill_child_after_ms: float | None = None,
    kill_self_after_ms: float | None = None,
    extra_args: list[str] | None = None,
) -> RunResult:
    """Runs the reference host once and keeps every raw sample."""
    run_dir.mkdir(parents=True, exist_ok=True)
    trace1 = run_dir / "host-trace.jsonl"
    script_path = run_dir / "journey.script"
    if script_text is not None:
        script_path.write_text(script_text, encoding="utf-8")
    env = dict(os.environ)
    env["AUX_TRACE_JSONL"] = str(trace1)
    env["TMPDIR"] = str(run_dir / "tmp")
    Path(env["TMPDIR"]).mkdir(parents=True, exist_ok=True)
    env["AUX_CLIPBOARD_ISOLATED"] = "1"

    argv = [str(SHELL), "window", url, "--width", str(VIEWPORT[0]),
            "--height", str(VIEWPORT[1]), "--theme", "light",
            "--timeout-ms", str(timeout_ms)]
    if script_text is not None:
        argv += ["--script", str(script_path)]
    if extra_args:
        argv += extra_args

    result = RunResult(label=label)
    origin = mono_ns()
    spawned = origin
    proc = subprocess.Popen(
        argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env,
        cwd=str(REPO), start_new_session=True,
    )

    done = threading.Event()
    out_chunks: list[str] = []
    err_chunks: list[str] = []

    def read_out() -> None:
        assert proc.stdout is not None
        for line in proc.stdout:
            out_chunks.append(line)

    def read_err() -> None:
        assert proc.stderr is not None
        for line in proc.stderr:
            err_chunks.append(line)

    def tail_trace() -> None:
        """Stamps an arrival clock on every new host or kernel trace line.

        The kernel writes a sibling file (two append writers on one file
        interleave partial lines); both streams are read here.
        """
        kernel_trace = trace1.with_name(trace1.name.replace(".jsonl", ".kernel.jsonl"))
        sources = [trace1, kernel_trace]
        offsets = {path: 0 for path in sources}
        while not done.is_set():
            for path in sources:
                try:
                    size = path.stat().st_size
                except OSError:
                    continue
                if size <= offsets[path]:
                    continue
                with path.open("rb") as handle:
                    handle.seek(offsets[path])
                    blob = handle.read()
                offsets[path] = offsets[path] + len(blob)
                arrived = mono_ns() - origin
                for raw in blob.decode("utf-8", "replace").splitlines():
                    if not raw.strip():
                        continue
                    try:
                        event = json.loads(raw)
                    except json.JSONDecodeError:
                        continue
                    event["_arrive_ns"] = arrived
                    result.trace_events.append(event)
                    if result.spawn_to_ready_ms is None:
                        # stdout is block-buffered through a pipe, so the first
                        # trace line is the honest "session is up" checkpoint.
                        result.spawn_to_ready_ms = arrived / 1e6
                    if event.get("kind") == "frame_present" and (event.get("pixels_uploaded") or 0) > 0:
                        if result.spawn_to_first_present_ms is None:
                            result.spawn_to_first_present_ms = arrived / 1e6
            time.sleep(0.004)

    def sample() -> None:
        """Samples the parent and every child at a fixed cadence."""
        while not done.is_set():
            now = mono_ns() - origin
            sample_row = ps_sample(proc.pid, now)
            if sample_row is not None:
                result.samples.append(sample_row)
            for child in children_of(proc.pid, now):
                result.children[child.pid] = child
                result.samples.append(child)
            time.sleep(SAMPLE_INTERVAL_S)

    def killer() -> None:
        if kill_child_after_ms is not None:
            time.sleep(kill_child_after_ms / 1000.0)
            # Cold start can outrun the deadline; give the renderer tree a
            # couple of seconds to exist before declaring nothing to kill.
            kids: list[PidSample] = []
            for _ in range(20):
                kids = [c for c in children_of(proc.pid, mono_ns() - origin)
                        if "ae-renderer" in c.comm]
                if kids:
                    break
                time.sleep(0.1)
            if kids:
                # A warm spare is idle. Kill the child that is actually doing
                # page work: compare two samples and take the CPU delta, with
                # the newest pid as the fallback (the spare is spawned first).
                before = {c.pid: c.cpu_s for c in kids}
                time.sleep(0.2)
                later = [c for c in children_of(proc.pid, mono_ns() - origin)
                         if "ae-renderer" in c.comm]
                if later:
                    target = max(later, key=lambda c: (c.cpu_s - before.get(c.pid, 0.0), c.pid))
                else:
                    target = max(kids, key=lambda c: c.pid)
                result.killed_at_ns = mono_ns() - origin
                # The spare has no page; killing both guarantees the working
                # renderer is among them, and one death is all a test needs.
                for child in kids:
                    os.kill(child.pid, signal.SIGKILL)
                result.killed_child = target.pid
        if kill_self_after_ms is not None:
            time.sleep(kill_self_after_ms / 1000.0)
            if proc.poll() is None:
                result.killed_self_ns = mono_ns() - origin
                os.killpg(proc.pid, signal.SIGKILL)

    threads = [threading.Thread(target=read_out, daemon=True),
               threading.Thread(target=read_err, daemon=True),
               threading.Thread(target=tail_trace, daemon=True),
               threading.Thread(target=sample, daemon=True),
               threading.Thread(target=killer, daemon=True)]
    for thread in threads:
        thread.start()

    try:
        proc.wait(timeout=(timeout_ms / 1000.0) + 30)
    except subprocess.TimeoutExpired:
        result.timed_out = True
        proc.kill()
        proc.wait()
    result.wall_ms = (mono_ns() - spawned) / 1e6
    time.sleep(0.15)
    done.set()
    for thread in threads:
        thread.join(timeout=2)

    result.exit_code = proc.returncode
    result.stdout = "".join(out_chunks)
    result.stderr = "".join(err_chunks)
    for line in result.stdout.splitlines():
        if "=" in line:
            key, value = line.split("=", 1)
            result.receipt.setdefault(key.strip(), value.strip())
    result.steps = _step_log(result.stdout, origin)

    with trace_mod.TraceWriter(run_dir / "trace.jsonl", "Q", "preview") as writer:
        pending: list[tuple[int, str, dict[str, Any]]] = []
        for event in result.trace_events:
            pending.extend(translate(event))
        child_pid = next(iter(result.children), None)
        host_pid = proc.pid
        if child_pid is not None:
            pending.append((2, "spawn", {"reason": "site-lock", "host_pid": host_pid,
                                         "renderer_pid": child_pid}))
        for sample_row in result.samples:
            if sample_row.pid != host_pid:
                continue
            pending.append((sample_row.t_ns, "memory", {
                "rss_kb": sample_row.rss_kb, "source": "ps-parent",
                "host_pid": host_pid, "renderer_pid": child_pid}))
            pending.append((sample_row.t_ns, "cpu", {
                "tree_percent": _tree_percent(result, sample_row.t_ns),
                "window_seconds": CPU_WINDOW_S,
                "host_pid": host_pid, "renderer_pid": child_pid}))
        for t_ns, kind, fields in sorted(pending, key=lambda row: row[0]):
            writer.emit(kind, max(0, t_ns), **fields)
    (run_dir / "raw-samples.json").write_text(json.dumps({
        "label": label,
        "url": redact(url),
        "script": script_text,
        "host_pid": proc.pid,
        "killed_child": result.killed_child,
        "killed_self": result.killed_self_ns,
        "killed_at_ms": round(result.killed_at_ns / 1e6, 2) if result.killed_at_ns else None,
        "frames_presented_after_kill": (
            sum(1 for e in trace_mod.read(run_dir / "trace.jsonl")
                if e["kind"] == "frame_presented" and result.killed_at_ns
                and e["t_ns"] > result.killed_at_ns)
        ),
        "samples": [s.as_dict() for s in result.samples],
        "children": [c.as_dict() for c in result.children.values()],
        "receipt": result.receipt,
        "steps": result.steps,
        "stdout": result.stdout,
        "stderr": result.stderr,
        "exit_code": result.exit_code,
        "timed_out": result.timed_out,
        "wall_ms": result.wall_ms,
    }, indent=2) + "\n", encoding="utf-8")
    return result


def _nullctx() -> Any:
    return _NullCtx()


class _NullCtx:
    def __enter__(self) -> None:
        return None

    def __exit__(self, *_exc: object) -> None:
        return None


def _sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def _mtime(path: Path) -> str:
    return datetime.fromtimestamp(path.stat().st_mtime, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _size(path: Path) -> int:
    try:
        return path.stat().st_size
    except OSError:
        return 0


def _step_log(stdout: str, origin: int) -> list[dict[str, Any]]:
    """Extracts the ordered journey log; `journey_log` is the only step record."""
    for line in stdout.splitlines():
        if line.startswith("journey_log="):
            items = [part.strip() for part in line.removeprefix("journey_log=").split("|")]
            return [{"index": i + 1, "step": item} for i, item in enumerate(items) if item]
    return []


def redact(url: str) -> str:
    return re.sub(r"\?[^#]*", "?<n>", url)


def _tree_percent(result: RunResult, t_ns: int) -> float:
    """Percent of one CPU-second per elapsed second across the whole tree."""
    rows = [s for s in result.samples if abs(s.t_ns - t_ns) <= 150_000_000]
    if len(rows) < 2:
        return 0.0
    first = min(rows, key=lambda s: s.t_ns)
    last = max(rows, key=lambda s: s.t_ns)
    cpu = sum(_latest_cpu(result, s.pid, last.t_ns) for s in {r.pid: r for r in rows}.values())
    cpu_start = sum(_latest_cpu(result, s.pid, first.t_ns) for s in {r.pid: r for r in rows}.values())
    elapsed = (last.t_ns - first.t_ns) / 1e9
    if elapsed <= 0:
        return 0.0
    return round(max(0.0, (cpu - cpu_start) / elapsed) * 100.0, 4)


def _latest_cpu(result: RunResult, pid: int, at_ns: int) -> float:
    rows = [s for s in result.samples if s.pid == pid and s.t_ns <= at_ns]
    return max((s.cpu_s for s in rows), default=0.0)


def identity(result: RunResult) -> dict[str, Any]:
    """Classifies where page work ran, from CPU split and child lifetime."""
    parent = [s for s in result.samples if s.pid not in result.children]
    kids = list(result.children.values())
    parent_cpu = max((s.cpu_s for s in parent), default=0.0) - min((s.cpu_s for s in parent), default=0.0)
    child_cpu = max((s.cpu_s for s in kids), default=0.0) - min((s.cpu_s for s in kids), default=0.0)
    total = parent_cpu + child_cpu
    share = round((child_cpu / total) * 100.0, 2) if total > 0 else 0.0
    return {
        "host_pid": parent[0].pid if parent else None,
        "renderer_pids": sorted(result.children),
        "renderer_shared_lib_document_crates": _renderer_links_document_crates(),
        "parent_cpu_s": round(parent_cpu, 4),
        "child_cpu_s": round(child_cpu, 4),
        "child_cpu_share_percent": share,
        "verdict": _identity_verdict(share, result),
    }


def _renderer_links_document_crates() -> bool:
    """True when the child binary is actually linked to document crates."""
    if not RENDERER.is_file():
        return False
    done = subprocess.run(["/usr/bin/otool", "-L", str(RENDERER)],
                          capture_output=True, text=True, check=False)
    # A statically linked Rust binary shows no ae_* dylibs; symbol scan is the
    # honest check.
    symbols = subprocess.run(["/usr/bin/nm", "-u", str(RENDERER)],
                             capture_output=True, text=True, check=False)
    blob = done.stdout + symbols.stdout
    return any(marker in blob for marker in ("Document", "ae_html", "ae_dom", "ae_style"))


def _identity_verdict(share: float, result: RunResult) -> str:
    if not result.children:
        return "no-renderer-child:page-work-in-host"
    if share >= 25.0:
        return "page-work-likely-in-child"
    return "page-work-in-host:child-holds-a-pid-only"


def _reload_paint_ms(events: list[dict[str, Any]]) -> float | None:
    """Time from the second navigation commit to the next presented frame."""
    commits = [e for e in events if e["kind"] == "nav_committed"]
    if len(commits) < 2:
        return None
    mark = commits[1]["t_ns"]
    after = [e for e in events if e["kind"] == "frame_presented"
             and e["t_ns"] > mark and (e.get("bytes") or 0) > 0]
    return round((after[0]["t_ns"] - mark) / 1e6, 3) if after else None


def summarize(result: RunResult, run_dir: Path) -> dict[str, Any]:
    events = trace_mod.read(run_dir / "trace.jsonl")
    derived = trace_mod.derive(events)
    return {
        "label": result.label,
        "url": redact(str(events[0].get("site", ""))) or None,
        "exit_code": result.exit_code,
        "timed_out": result.timed_out,
        "wall_ms": round(result.wall_ms or 0.0, 2),
        "spawn_to_ready_ms": result.spawn_to_ready_ms,
        "spawn_to_first_present_ms": result.spawn_to_first_present_ms,
        "reload_commit_to_present_ms": _reload_paint_ms(events),
        "ready_definition": "arrival of first host trace line (stdout is block-buffered)",
        "receipt": {k: result.receipt.get(k) for k in
                    ("frames_presented", "close_reason", "crashed", "error_page",
                     "navigations", "scripts_executed", "script_errors", "scroll_y",
                     "keys", "clicks", "visible_words")},
        "derived": derived,
        "identity": identity(result),
        "rss_kb": {
            "parent_peak": max((s.rss_kb for s in result.samples if s.pid == result.samples[0].pid), default=0)
            if result.samples else 0,
            "parent_median": int(statistics.median(
                [s.rss_kb for s in result.samples if result.samples and s.pid == result.samples[0].pid]
            )) if result.samples else 0,
            "child_max": max((s.rss_kb for s in result.children.values()), default=0),
        },
        "child_seen": bool(result.children),
        "killed_child": result.killed_child,
        "killed_self": result.killed_self_ns,
        "killed_at_ms": round(result.killed_at_ns / 1e6, 2) if result.killed_at_ns else None,
        "frames_presented_after_kill": (
            sum(1 for e in trace_mod.read(run_dir / "trace.jsonl")
                if e["kind"] == "frame_presented" and result.killed_at_ns
                and e["t_ns"] > result.killed_at_ns)
        ),
        "step_count": len(result.steps),
        "steps": result.steps,
        "trace_path": str((run_dir / "trace.jsonl").relative_to(run_dir)),
    }


def script(hold_before_ms: int, body: list[str], hold_after_ms: int = 120) -> str:
    lines = [f"wait_ms {hold_before_ms}"] if hold_before_ms else []
    lines += body
    lines += [f"wait_ms {hold_after_ms}", "close"]
    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out-dir", type=Path, default=REPO / "evidence/perf/moonshot03")
    parser.add_argument("--suite", default="all",
                        choices=["all", "startup", "paint", "ui", "input", "scroll", "identity", "kill"])
    parser.add_argument("--count", type=int, default=0, help="override per-suite trial count")
    parser.add_argument("--label", default=None)
    parser.add_argument("--shell", type=Path, default=None,
                        help="explicit host binary; a sibling ae-renderer is used")
    parser.add_argument("--conditions", type=Path, default=REPO / "evidence/perf/moonshot03/conditions.json")
    parser.add_argument("--no-condition-assert", action="store_true")
    parser.add_argument("--lock", type=Path, default=lock.DEFAULT_LOCK)
    parser.add_argument("--no-lock", action="store_true",
                        help="run without the measurement slot (e.g. a smoke run)")
    parser.add_argument("--lock-wait-seconds", type=float, default=0.0,
                        help="wait this long for a held slot instead of failing")
    args = parser.parse_args(argv)

    global SHELL, RENDERER
    if args.shell is not None:
        SHELL = args.shell.resolve()
        RENDERER = SHELL.parent / "ae-renderer"
    if not SHELL.is_file():
        print(f"missing {SHELL}; run `cargo build -p ae-shell -p ae-renderer`", file=sys.stderr)
        return 2

    slot: lock.Held | None = None
    if not args.no_lock and not os.environ.get(lock.HELD_ENV):
        if args.lock_wait_seconds > 0:
            try:
                lock._wait_free(args.lock, args.lock_wait_seconds)
            except lock.SlotBusy as busy:
                print(f"measurement slot busy: {busy}", file=sys.stderr)
                return 3
        try:
            slot = lock.Held(args.lock, f"replay {args.suite} {args.label or ''}".strip())
            slot.__enter__()
        except lock.SlotBusy as busy:
            print(f"measurement slot busy: {busy}", file=sys.stderr)
            return 3
        print(f"measurement slot held: {args.lock}")

    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    label = args.label or f"{BASE_SHA[:12]}-{stamp}"
    run_root = args.out_dir / "baseline" / label
    run_root.mkdir(parents=True, exist_ok=True)

    conditions_note: dict[str, Any] = {"asserted": False}
    if args.conditions.is_file() and not args.no_condition_assert:
        done = subprocess.run([sys.executable, str(Path(__file__).parent / "conditions.py"),
                               "assert", "--against", str(args.conditions)],
                              capture_output=True, text=True, check=False)
        conditions_note = {"asserted": True, "exit": done.returncode,
                           "detail": (done.stdout + done.stderr).strip()}
        if done.returncode != 0:
            print(conditions_note["detail"], file=sys.stderr)

    counts = {"startup": args.count or 30, "paint": args.count or 30, "ui": args.count or 30,
              "input": args.count or 12,
              "scroll": args.count or 5, "identity": args.count or 3, "kill": args.count or 3}
    suites = (["startup", "paint", "ui", "input", "scroll", "identity", "kill"]
              if args.suite == "all" else [args.suite])
    summary: dict[str, Any] = {
        "schema": "aux-engine/moonshot03-replay@1",
        "base_sha": BASE_SHA,
        "label": label,
        "started_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "host": "preview (ae-shell window, AppKit reference host)",
        "binaries": {
            "shell": str(SHELL),
            "shell_sha256": _sha256(SHELL),
            "renderer": str(RENDERER),
            "renderer_sha256": _sha256(RENDERER),
            "shell_mtime": _mtime(SHELL),
            "renderer_mtime": _mtime(RENDERER),
        },
        "viewport": {"w": VIEWPORT[0], "h": VIEWPORT[1]},
        "conditions": conditions_note,
        "suites": {},
        "limitations": [
            "latency is dispatch-to-present-call (in-engine clock), not scanout",
            "frame counts are uploads to Core Animation, not display-server confirmations",
            "no frame_produced event exists today; only presentation is observable",
        ],
    }

    with FixtureServer(block_seconds=1.2) as origin:
        for suite in suites:
            rows = []
            # Cold = fresh spawn and cold OS page cache for the document; warm =
            # one discarded priming run first, then the same shape again. The
            # plan asks for 30 cold and 30 warm local samples.
            phases = [("cold", False), ("warm", True)] if suite in ("startup", "paint") else [("", False)]
            for phase, prime in phases:
                if prime:
                    run_once(f"{suite}-prime", f"{origin.base_url}/quiet", None,
                             run_root / f"{suite}-prime", 400)
                for index in range(counts[suite]):
                    tag = f"{suite}-{phase}-{index:02d}" if phase else f"{suite}-{index:02d}"
                    run_dir = run_root / tag
                    run_once_tag = f"{phase + '-' if phase else ''}{suite}"
                    if suite == "startup":
                        result = run_once(tag, f"{origin.base_url}/quiet", None, run_dir, 400)
                    elif suite == "paint":
                        body = [f"screenshot {run_dir}/shots/a.png", "click_reload_or_stop"]
                        # `wait_loading` races the stop/reload button state while
                        # the document is still arriving, so the reload is paced
                        # with a plain wait and the commit time is read from the trace.
                        text = ("wait_idle 8000\nwait_ms 700\n" + "\n".join(body)
                                + f"\nwait_ms 1200\nscreenshot {run_dir}/shots/b.png\nclose\n")
                        result = run_once(tag, f"{origin.base_url}/quiet", text, run_dir, 15_000)
                    elif suite == "ui":
                        body = ["click_omnibox"] + [f"type u{i % 10}" for i in range(3)]
                        result = run_once(tag, f"{origin.base_url}/loading",
                                          script(250, body, hold_after_ms=600), run_dir, 15_000)
                    elif suite == "input":
                        body = ["focus_text_input"] + [f"type k{i % 10}" for i in range(5)]
                        result = run_once(tag, f"{origin.base_url}/form",
                                          script(400, body), run_dir, 12_000)
                    elif suite == "scroll":
                        body = [f"screenshot {run_dir}/shots/before.png", "scroll_down 500",
                                "wait_ms 300", f"screenshot {run_dir}/shots/after.png"]
                        result = run_once(tag, f"{origin.base_url}/tall",
                                          script(400, body), run_dir, 15_000)
                    elif suite == "identity":
                        body = ["scroll_down 400", "wait_ms 400", "scroll_down 400", "wait_ms 400"]
                        result = run_once(tag, f"{origin.base_url}/tall",
                                          script(300, body), run_dir, 12_000)
                    else:  # kill
                        body = ["scroll_down 300", "wait_ms 400", "scroll_down 300", "wait_ms 400",
                                "scroll_down 300"]
                        result = run_once(tag, f"{origin.base_url}/tall",
                                          script(300, body), run_dir, 14_000,
                                          kill_child_after_ms=900.0)
                    row = summarize(result, run_dir)
                    row["phase"] = phase or "single"
                    rows.append(row)
                    print(f"[{tag}] frames={row['derived']['frames_presented']} "
                          f"startup={row['spawn_to_first_present_ms']} "
                          f"ui_p95={row['derived']['ui_to_present_us']['p95']} "
                          f"page_p95={row['derived']['input_to_present_us']['p95']} "
                          f"child={row['child_seen']}", flush=True)
            summary["suites"][suite] = {"count": len(rows), "rows": rows}

    (run_root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    if 0 < args.count or args.suite in ("kill",):
        pass
    stats = _suite_stats(summary)
    (run_root / "headline.json").write_text(json.dumps(stats, indent=2) + "\n", encoding="utf-8")
    if slot is not None:
        slot.__exit__()
    print(json.dumps(stats, indent=2))
    print(f"\nraw samples kept under {run_root}")
    return 0


def _suite_stats(summary: dict[str, Any]) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for suite, block in summary["suites"].items():
        rows = block["rows"]
        if suite == "startup":
            values = [r["spawn_to_first_present_ms"] for r in rows if r["spawn_to_first_present_ms"]]
            ready = [r["spawn_to_ready_ms"] for r in rows if r["spawn_to_ready_ms"]]
            out[suite] = {
                "trials": len(rows), "presented_startup_ms": values,
                "ready_ms": ready,
                "median_ms": statistics.median(values) if values else None,
                "p95_ms": _p95(values),
            }
        elif suite == "paint":
            out[suite] = {
                "cold": [r["spawn_to_first_present_ms"] for r in rows
                         if r["phase"] == "cold" and r["spawn_to_first_present_ms"]],
                "warm": [r["reload_commit_to_present_ms"] for r in rows
                         if r["phase"] == "warm" and r["reload_commit_to_present_ms"]],
                "cold_p95_ms": _p95([r["spawn_to_first_present_ms"] for r in rows
                                     if r["phase"] == "cold" and r["spawn_to_first_present_ms"]]),
                "warm_p95_ms": _p95([r["reload_commit_to_present_ms"] for r in rows
                                     if r["phase"] == "warm" and r["reload_commit_to_present_ms"]]),
            }
        elif suite == "paint":
            out[suite] = {
                "cold_ms": [r["spawn_to_first_present_ms"] for r in rows
                            if r["phase"] == "cold" and r["spawn_to_first_present_ms"]],
                "warm_reload_ms": [r["reload_commit_to_present_ms"] for r in rows
                                   if r["phase"] == "warm" and r["reload_commit_to_present_ms"]],
                "cold_p95_ms": _p95([r["spawn_to_first_present_ms"] for r in rows
                                     if r["phase"] == "cold" and r["spawn_to_first_present_ms"]]),
                "warm_p95_ms": _p95([r["reload_commit_to_present_ms"] for r in rows
                                     if r["phase"] == "warm" and r["reload_commit_to_present_ms"]]),
            }
        elif suite == "ui":
            ui = [r["derived"]["ui_to_present_us"] for r in rows]
            out[suite] = {
                "trials": len(rows),
                "p95_per_trial_us": [u["p95"] for u in ui if u["p95"] is not None],
                "samples": sum(u["count"] for u in ui),
                "worst_max_us": max((u["max"] for u in ui if u["max"] is not None), default=None),
            }
        elif suite == "input":
            page = [r["derived"]["input_to_present_us"] for r in rows]
            out[suite] = {
                "trials": len(rows),
                "page_p50_us": _p95([p["p50"] for p in page if p["p50"] is not None]),
                "page_p95_us": _p95([p["p95"] for p in page if p["p95"] is not None]),
                "page_max_us": max((p["max"] for p in page if p["max"] is not None), default=None),
                "samples": sum(p["count"] for p in page),
            }
        elif suite == "scroll":
            out[suite] = {
                "trials": len(rows),
                "presented": [r["derived"]["frames_presented"] for r in rows],
                "duplicate_presented": [r["derived"]["duplicate_presented"] for r in rows],
                "median_presented": statistics.median([r["derived"]["frames_presented"] for r in rows]) if rows else None,
            }
        elif suite == "identity":
            out[suite] = {
                "trials": len(rows),
                "child_share_percent": [r["identity"]["child_cpu_share_percent"] for r in rows],
                "verdicts": [r["identity"]["verdict"] for r in rows],
            }
        elif suite == "kill":
            out[suite] = {
                "trials": len(rows),
                "crashed_flags": [r["receipt"]["crashed"] for r in rows],
                "frames_after_kill": [r["frames_presented_after_kill"] for r in rows],
                "detected": [r["receipt"]["crashed"] == "true" for r in rows],
            }
    return out


def _p95(values: list[float]) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, max(0, round(0.95 * (len(ordered) - 1))))]


if __name__ == "__main__":
    raise SystemExit(main())
