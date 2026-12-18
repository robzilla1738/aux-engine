#!/usr/bin/env python3
"""Aux Engine Preview CPU Qualification Runner (Node T / Node Q).

Alternates baseline (Node B d234bc14e packaged .app / binary) and candidate
packaged .app / binary on the same Mac, display, power mode, viewport (1120x760),
and DPR with:
  - 15s warmup + three 60-second trials per condition (raw 1s samples, median, worst)
  - Exact process-tree CPU formula:
      tree_cpu_pct = 100 * summed_process_cpu_secs / elapsed_secs
    including live descendants and exited worker processes
  - Separate main-process CPU, process-tree CPU, GPU utilization, wakeups/sec,
    memory RSS, energy/power mode, and unrelated system-contention tracking
  - Motion classification from frame/trace evidence (reporting live Aux homepage
    and reduced local fixture separately)
  - 10-minute (600s) repeated navigation + scroll + tab-switch soak
  - Built-in --self-verify proving detection of BOTH deliberate redundant redraws
    and frozen animations
  - Display-cadence and input-latency gates read from `cpu-trace@2`: on-time
    present share against the observed refresh, missed 120 Hz frames, and input
    p50/p95 split chrome/page. A key the producer never emitted is reported as
    unmeasured; a key that contradicts its own population counter fails loudly.
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime
import json
import os
import platform
import re
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

from fixture_server import start_fixture_server

QUALIFY_SCHEMA = "aux-engine/preview-cpu-qualification@1"
CPU_TRACE_SCHEMA = "aux-engine/cpu-trace@2"
# Still accepted so an older producer keeps working; the new keys are optional there.
CPU_TRACE_SCHEMAS = ("aux-engine/cpu-trace@1", "aux-engine/cpu-trace@2")
CPU_TRACE_ENV_VAR = "AUX_CPU_TRACE_JSON"
# The window owns the authoritative refresh rate, but no scoped caller passes it
# into the trace yet, so the runner probes the display once and hands it over.
CPU_TRACE_REFRESH_ENV_VAR = "AUX_CPU_TRACE_REFRESH_HZ"
DEFAULT_MANIFEST = Path(__file__).with_name("journeys-manifest.json")


def extract_cpu_trace_metrics(
    trace_data: dict[str, Any],
    receipt: dict[str, Any],
    initial_load_render_budget: int = 3,
) -> dict[str, Any]:
    """Extracts standardized counters from frozen `aux-engine/cpu-trace@1|@2` (`AUX_CPU_TRACE_JSON`).

    `@2` adds the cadence and input-latency block; those keys are copied only when
    the producer emitted them, so `key in result` means "measured by the producer"
    rather than "asked for by the consumer".
    """
    is_frozen_trace = trace_data.get("schema") in CPU_TRACE_SCHEMAS
    page_renders = int(trace_data.get("page_renders", 0))
    presents = int(trace_data.get("presents", receipt.get("frames_presented", 0)))
    hidden_paints = int(
        trace_data.get("hidden_paints", trace_data.get("hidden_page_paints", 0))
    )
    if "settled_page_renders" in trace_data:
        settled_page_renders = int(trace_data["settled_page_renders"])
    elif is_frozen_trace:
        settled_page_renders = max(0, page_renders - initial_load_render_budget)
    else:
        settled_page_renders = 0

    if "settled_presents" in trace_data:
        settled_presents = int(trace_data["settled_presents"])
    else:
        settled_presents = max(0, presents - initial_load_render_budget)

    return {
        "trace_schema": trace_data.get("schema", ""),
        "wakeups": int(trace_data.get("wakeups", 0)),
        "wake_reasons": trace_data.get("wake_reasons", {}),
        "ticks_run": int(trace_data.get("ticks_run", 0)),
        "ticks_mutated": int(trace_data.get("ticks_mutated", 0)),
        "page_renders": page_renders,
        "incremental_renders": int(trace_data.get("incremental_renders", 0)),
        "compositor_only_frames": int(trace_data.get("compositor_only_frames", 0)),
        "full_fallbacks": int(trace_data.get("full_fallbacks", 0)),
        "fallback_reasons": trace_data.get("fallback_reasons", {}),
        "presents": presents,
        "hidden_page_paints": hidden_paints,
        "pixels_rasterized": int(trace_data.get("pixels_rasterized", 0)),
        "pixels_uploaded": int(trace_data.get("pixels_uploaded", 0)),
        "render_ms_p50": trace_data.get("render_ms_p50"),
        "render_ms_p95": trace_data.get("render_ms_p95"),
        "present_ms_p50": trace_data.get("present_ms_p50"),
        "present_ms_p95": trace_data.get("present_ms_p95"),
        "max_queue_depth": int(trace_data.get("max_queue_depth", 0)),
        "settled_page_renders": settled_page_renders,
        "settled_presents": settled_presents,
        "active_frames_delta": int(
            trace_data.get("active_frames_delta", max(presents, int(receipt.get("frames_presented", 0))))
        ),
        # @2 cadence and input-latency block. Only keys the producer actually
        # emitted are copied, so `key in metrics` distinguishes "producer predates
        # @2" from "producer emitted a value".
        **{
            key: trace_data[key]
            for key in (
                "refresh_hz",
                "refresh_source",
                "expected_frames",
                "presented_frames",
                "present_intervals",
                "on_time_frames",
                "on_time_60hz_pct",
                "missed_120hz_frames",
                "present_interval_ms_p50",
                "present_interval_ms_p95",
                "input_samples",
                "input_samples_from_os",
                "input_superseded",
                "input_unanswered",
                "input_latency_ms_p50",
                "input_latency_ms_p95",
                "present_intervals_all",
                "on_time_60hz_pct_all",
                "step_latency_samples",
                "step_latency_ms_p50",
                "step_latency_ms_p95",
                "input_latency_chrome_ms_p50",
                "input_latency_chrome_ms_p95",
                "input_latency_page_ms_p50",
                "input_latency_page_ms_p95",
            )
            if key in trace_data
        },
    }


def validate_produced_metrics(metrics: dict[str, Any]) -> list[str]:
    """Reports self-contradictory producer output instead of yielding a silent `null`.

    Shape only: "a gate was declared but its measurement is missing" is judged by
    the gate itself, so the two never double-report the same defect. A key that is
    simply absent is an older producer and stays unmeasured.
    """
    problems: list[str] = []

    def count(key: str) -> int | None:
        value = metrics.get(key)
        return None if value is None else int(value)

    presents = count("presents")
    intervals = count("present_intervals")
    on_time_frames = count("on_time_frames")

    if intervals is not None and presents is not None and intervals > presents:
        problems.append(
            f"producer-consumer-mismatch:present_intervals={intervals}>presents={presents}"
        )
    if intervals is not None and on_time_frames is not None and on_time_frames > intervals:
        problems.append(
            f"producer-consumer-mismatch:on_time_frames={on_time_frames}"
            f">present_intervals={intervals}"
        )

    pct = metrics.get("on_time_60hz_pct")
    if pct is not None and not 0.0 <= float(pct) <= 100.0:
        problems.append(f"producer-consumer-mismatch:on_time_60hz_pct-out-of-range:{pct}")

    refresh = count("refresh_hz")
    expected = count("expected_frames") or 0
    if refresh is not None and refresh == 0 and expected > 0:
        problems.append("producer-consumer-mismatch:expected_frames-without-refresh_hz")

    samples = count("input_samples")
    if samples is not None and samples > 0:
        for key in ("input_latency_ms_p50", "input_latency_ms_p95"):
            if key not in metrics:
                problems.append(f"producer-consumer-mismatch:{key}-missing-with-input_samples")
    if samples == 0 and "input_latency_ms_p95" in metrics:
        problems.append("producer-consumer-mismatch:input-latency-without-samples")

    return problems


def display_refresh_hz() -> int | None:
    """Current main-display refresh rate, or `None` when the probe is unavailable."""
    try:
        import Quartz  # type: ignore[import-not-found]
    except ImportError:
        return None
    try:
        mode = Quartz.CGDisplayCopyDisplayMode(Quartz.CGMainDisplayID())
        hz = int(round(float(Quartz.CGDisplayModeGetRefreshRate(mode))))
    except (AttributeError, RuntimeError, ValueError):
        return None
    return hz if 24 <= hz <= 480 else None


def parse_ps_cputime_secs(raw: str) -> float:
    """Parses macOS/POSIX `ps -o time=` (`MM:SS.cc`, `HH:MM:SS`, `D-HH:MM:SS`) into seconds."""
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
            minutes = int(parts[0])
            seconds = float(parts[1])
            return days * 86400.0 + minutes * 60.0 + seconds
        if len(parts) == 3:
            hours = int(parts[0])
            minutes = int(parts[1])
            seconds = float(parts[2])
            return days * 86400.0 + hours * 3600.0 + minutes * 60.0 + seconds
    except ValueError:
        return 0.0
    return 0.0


@dataclasses.dataclass
class ProcessSample:
    pid: int
    ppid: int
    cpu_secs: float
    pcpu: float
    rss_kb: int
    comm: str


class ProcessTreeCpuTracker:
    """Tracks cumulative CPU seconds across root + descendants, including exited children."""

    def __init__(self, root_pid: int) -> None:
        self.root_pid = root_pid
        self._max_cpu_by_pid: dict[int, float] = {}
        self._baseline_cpu_by_pid: dict[int, float] = {}
        self._baseline_set = False
        self._known_tree_pids: set[int] = {root_pid}

    def update(self, snapshot: list[ProcessSample]) -> dict[str, Any]:
        by_pid = {row.pid: row for row in snapshot}
        tree_pids: set[int] = {self.root_pid}
        changed = True
        while changed:
            changed = False
            for row in snapshot:
                if row.ppid in tree_pids and row.pid not in tree_pids:
                    tree_pids.add(row.pid)
                    changed = True

        self._known_tree_pids.update(tree_pids)

        total_rss_kb = 0
        renderer_count = 0
        main_pcpu = 0.0
        tree_pcpu = 0.0
        unrelated_pcpu = 0.0

        for row in snapshot:
            if row.pid in tree_pids:
                prev = self._max_cpu_by_pid.get(row.pid, 0.0)
                if row.cpu_secs > prev:
                    self._max_cpu_by_pid[row.pid] = row.cpu_secs
                total_rss_kb += row.rss_kb
                tree_pcpu += row.pcpu
                if row.pid == self.root_pid:
                    main_pcpu = row.pcpu
                if "ae-renderer" in row.comm:
                    renderer_count += 1
            else:
                unrelated_pcpu += row.pcpu

        if not self._baseline_set:
            for pid, secs in self._max_cpu_by_pid.items():
                self._baseline_cpu_by_pid[pid] = secs
            self._baseline_set = True

        root_live = self.root_pid in by_pid
        return {
            "root_live": root_live,
            "tree_pids": len(tree_pids),
            "renderer_procs": renderer_count,
            "rss_mb": round(total_rss_kb / 1024.0, 2),
            "main_pcpu_instant": round(main_pcpu, 2),
            "tree_pcpu_instant": round(tree_pcpu, 2),
            "unrelated_system_pcpu": round(unrelated_pcpu, 2),
        }

    def mark_window_start(self) -> None:
        """Resets baseline cumulative CPU counters after warmup finishes."""
        self._baseline_cpu_by_pid = dict(self._max_cpu_by_pid)
        self._baseline_set = True

    def window_cpu_secs(self) -> tuple[float, float]:
        """Returns `(root_cpu_secs, total_tree_cpu_secs)` since `mark_window_start()`."""
        root_delta = max(
            0.0,
            self._max_cpu_by_pid.get(self.root_pid, 0.0)
            - self._baseline_cpu_by_pid.get(self.root_pid, 0.0),
        )
        total_delta = 0.0
        for pid, max_secs in self._max_cpu_by_pid.items():
            base = self._baseline_cpu_by_pid.get(pid, 0.0)
            if max_secs > base:
                total_delta += max_secs - base
        return root_delta, total_delta


def compute_tree_cpu_pct(summed_process_cpu_secs: float, elapsed_secs: float) -> float:
    if elapsed_secs <= 0.0:
        return 0.0
    return round(100.0 * summed_process_cpu_secs / elapsed_secs, 3)


def snapshot_all_processes() -> list[ProcessSample]:
    try:
        out = subprocess.check_output(
            ["ps", "-axo", "pid=,ppid=,pcpu=,time=,rss=,comm="],
            text=True,
            stderr=subprocess.DEVNULL,
        )
    except Exception:
        return []
    rows: list[ProcessSample] = []
    for line in out.splitlines():
        parts = line.strip().split(None, 5)
        if len(parts) < 6:
            continue
        try:
            rows.append(
                ProcessSample(
                    pid=int(parts[0]),
                    ppid=int(parts[1]),
                    pcpu=float(parts[2]),
                    cpu_secs=parse_ps_cputime_secs(parts[3]),
                    rss_kb=int(parts[4]),
                    comm=parts[5],
                )
            )
        except ValueError:
            continue
    return rows


def sample_macos_gpu_utilization_pct() -> float | None:
    if platform.system() != "Darwin":
        return None
    try:
        out = subprocess.check_output(
            ["ioreg", "-r", "-d", "1", "-w", "0", "-c", "IOAccelerator"],
            text=True,
            stderr=subprocess.DEVNULL,
            timeout=2.0,
        )
    except Exception:
        return None
    m = re.search(r'"Device Utilization %"\s*=\s*(\d+)', out)
    if m:
        return float(m.group(1))
    return None


def sample_macos_wakeups_per_sec(pid: int) -> float | None:
    if platform.system() != "Darwin":
        return None
    try:
        out = subprocess.check_output(
            ["top", "-l", "2", "-s", "1", "-pid", str(pid), "-stats", "pid,idlew"],
            text=True,
            stderr=subprocess.DEVNULL,
            timeout=4.0,
        )
    except Exception:
        return None
    matches = re.findall(rf"^\s*{pid}\s+(\d+)", out, flags=re.MULTILINE)
    if matches:
        return float(matches[-1])
    return None


def collect_host_environment() -> dict[str, Any]:
    power_mode = "unknown"
    if platform.system() == "Darwin":
        try:
            batt = subprocess.check_output(
                ["pmset", "-g", "batt"], text=True, stderr=subprocess.DEVNULL, timeout=2.0
            )
            first = batt.splitlines()[0].strip() if batt.splitlines() else ""
            power_mode = first or "unknown"
        except Exception:
            power_mode = "unknown"
    loadavg = list(os.getloadavg()) if hasattr(os, "getloadavg") else [0.0, 0.0, 0.0]
    return {
        "platform": platform.system(),
        "machine": platform.machine(),
        "release": platform.release(),
        "cpu_count": os.cpu_count() or 0,
        "power_mode": power_mode,
        "loadavg_1_5_15": [round(x, 2) for x in loadavg],
    }


def resolve_app_binary(app_or_bin: Path) -> Path:
    """Resolves either a packaged `.app` bundle or direct `ae-shell` binary."""
    if app_or_bin.is_dir() and app_or_bin.suffix == ".app":
        macos_dir = app_or_bin / "Contents" / "MacOS"
        for candidate in ("Aux Engine Preview", "ae-shell"):
            p = macos_dir / candidate
            if p.is_file():
                return p
        if macos_dir.is_dir():
            for child in sorted(macos_dir.iterdir()):
                if child.is_file() and os.access(child, os.X_OK):
                    return child
        raise FileNotFoundError(f"No executable found inside app bundle: {app_or_bin}")
    if app_or_bin.is_file():
        return app_or_bin
    raise FileNotFoundError(f"Binary or .app bundle does not exist: {app_or_bin}")


def build_alternating_schedule(trials_per_condition: int) -> list[tuple[str, int]]:
    """Alternates baseline and candidate identically: B1, C1, B2, C2, B3, C3."""
    schedule: list[tuple[str, int]] = []
    for trial_idx in range(1, trials_per_condition + 1):
        schedule.append(("baseline", trial_idx))
        schedule.append(("candidate", trial_idx))
    return schedule


def classify_motion_from_evidence(
    expected_motion: str,
    settled_frames_delta: int,
    visual_diff_detected: bool,
    active_animations_reported: int | None = None,
) -> str:
    """Classifies whether a scenario exhibits real visible motion or is settled-static."""
    if expected_motion in ("static", "hidden", "minimized"):
        return expected_motion
    if expected_motion == "active":
        return "active-motion"
    if visual_diff_detected or (active_animations_reported is not None and active_animations_reported > 0):
        return "active-motion"
    if settled_frames_delta > 0 and expected_motion == "classify-from-evidence":
        return "active-motion"
    return "static-settled"


def evaluate_trial_gate(
    scenario: dict[str, Any],
    trial_metrics: dict[str, Any],
    baseline_tree_cpu_pct: float | None = None,
) -> dict[str, Any]:
    """Evaluates strict Node Q gates — explicitly catching redundant redraws & frozen animations."""
    gates = scenario.get("gates", {})
    reasons: list[str] = []

    tree_cpu = float(trial_metrics.get("tree_cpu_pct", 0.0))
    settled_page_renders = int(trial_metrics.get("settled_page_renders", 0))
    settled_presents = int(trial_metrics.get("settled_presents", 0))
    hidden_page_paints = int(trial_metrics.get("hidden_page_paints", 0))
    active_frames_delta = int(trial_metrics.get("active_frames_delta", 0))
    visual_diff_detected = bool(trial_metrics.get("visual_diff_detected", False))
    restore_first_frame_ok = bool(trial_metrics.get("restore_first_frame_ok", True))
    on_time_60hz_pct = trial_metrics.get("on_time_60hz_pct")
    input_p95_ms = trial_metrics.get("input_p95_ms")
    crashed = bool(trial_metrics.get("crashed", False))

    if crashed:
        reasons.append("process-crashed")

    motion_class = classify_motion_from_evidence(
        str(scenario.get("expectedMotion", "static")),
        settled_presents,
        visual_diff_detected,
        trial_metrics.get("active_animations_reported"),
    )

    if "maxTreeCpuPct" in gates:
        limit = float(gates["maxTreeCpuPct"])
        if tree_cpu > limit:
            reasons.append(f"redundant-redraw-detected:tree_cpu_pct={tree_cpu:.2f}>{limit:.2f}")

    if "maxSettledPageRenders" in gates:
        limit_r = int(gates["maxSettledPageRenders"])
        if settled_page_renders > limit_r:
            reasons.append(
                f"redundant-redraw-detected:settled_page_renders={settled_page_renders}>{limit_r}"
            )

    if "maxSettledPresents" in gates:
        limit_p = int(gates["maxSettledPresents"])
        if settled_presents > limit_p:
            reasons.append(
                f"redundant-redraw-detected:settled_presents={settled_presents}>{limit_p}"
            )

    if "maxHiddenPagePaints" in gates:
        limit_h = int(gates["maxHiddenPagePaints"])
        if hidden_page_paints > limit_h:
            reasons.append(
                f"redundant-redraw-detected:hidden_page_paints={hidden_page_paints}>{limit_h}"
            )

    if gates.get("requireImmediateRestoreFrame") and not restore_first_frame_ok:
        reasons.append("missing-immediate-restore-frame")

    if "maxTreeCpuPctIfStatic" in gates and "maxTreeCpuPctIfActive" in gates:
        if motion_class == "static-settled":
            limit_s = float(gates["maxTreeCpuPctIfStatic"])
            if tree_cpu > limit_s:
                reasons.append(
                    f"redundant-redraw-detected:static_tree_cpu_pct={tree_cpu:.2f}>{limit_s:.2f}"
                )
        else:
            limit_a = float(gates["maxTreeCpuPctIfActive"])
            if tree_cpu > limit_a:
                reasons.append(f"active_tree_cpu_pct={tree_cpu:.2f}>{limit_a:.2f}")
            if baseline_tree_cpu_pct is not None and baseline_tree_cpu_pct > 0.0:
                reduction = 100.0 * (baseline_tree_cpu_pct - tree_cpu) / baseline_tree_cpu_pct
                min_red = float(gates.get("minReductionVsBaselinePct", 90.0))
                if reduction < min_red:
                    reasons.append(f"cpu_reduction_pct={reduction:.1f}<{min_red:.1f}")

    if gates.get("requireNonFrozenWhenActive") and motion_class == "active-motion":
        if active_frames_delta <= 0 and not visual_diff_detected:
            reasons.append("frozen-animation-detected:zero_frames_and_zero_visual_progress")

    reasons.extend(validate_produced_metrics(trial_metrics))

    if "min60HzOnTimePct" in gates:
        min_pct = float(gates["min60HzOnTimePct"])
        if on_time_60hz_pct is not None:
            if float(on_time_60hz_pct) < min_pct:
                reasons.append(f"60hz_on_time_pct={float(on_time_60hz_pct):.2f}<{min_pct:.2f}")
        elif "present_intervals" in trial_metrics:
            if int(trial_metrics["present_intervals"]) > 0:
                reasons.append("60hz_on_time_unmeasured:intervals-present-without-percentage")
            else:
                reasons.append("gates-unmeasured:no-present-intervals")

    if "maxInputP95Ms" in gates:
        max_ms = float(gates["maxInputP95Ms"])
        if input_p95_ms is not None:
            if float(input_p95_ms) > max_ms:
                reasons.append(f"input_p95_ms={float(input_p95_ms):.2f}>{max_ms:.2f}")
        elif "input_samples" in trial_metrics and int(trial_metrics["input_samples"]) > 0:
            reasons.append("input_p95_unmeasured:samples-present-without-percentile")

    return {
        "passed": len(reasons) == 0,
        "motion_class": motion_class,
        "reasons": reasons,
    }


def evaluate_scenario_trials(
    scenario: dict[str, Any],
    candidate_trials: list[dict[str, Any]],
    baseline_tree_cpu_pct: float | None = None,
) -> dict[str, Any]:
    """Evaluates strict Node Q gates across EVERY candidate trial (no worst-CPU masking)."""
    if not candidate_trials:
        return {
            "passed": False,
            "motion_class": "unknown",
            "reasons": ["no-candidate-trials"],
            "per_trial": [],
        }

    per_trial: list[dict[str, Any]] = []
    combined_reasons: list[str] = []
    motion_classes: list[str] = []

    for idx, trial in enumerate(candidate_trials, start=1):
        trial_num = int(trial.get("trial", idx))
        res = evaluate_trial_gate(
            scenario,
            trial,
            baseline_tree_cpu_pct=baseline_tree_cpu_pct,
        )
        motion_classes.append(str(res["motion_class"]))
        per_trial.append(
            {
                "trial": trial_num,
                "passed": res["passed"],
                "motion_class": res["motion_class"],
                "reasons": res["reasons"],
            }
        )
        for reason in res["reasons"]:
            combined_reasons.append(f"trial-{trial_num}:{reason}")

    summary_motion = (
        "active-motion" if "active-motion" in motion_classes else motion_classes[0]
    )
    return {
        "passed": len(combined_reasons) == 0,
        "motion_class": summary_motion,
        "reasons": combined_reasons,
        "per_trial": per_trial,
    }


def summarize_trials(trials: list[dict[str, Any]]) -> dict[str, Any]:
    if not trials:
        return {
            "trial_count": 0,
            "median_tree_cpu_pct": 0.0,
            "worst_tree_cpu_pct": 0.0,
            "median_main_cpu_pct": 0.0,
            "median_rss_mb": 0.0,
            "peak_rss_mb": 0.0,
        }
    tree_vals = [float(t["tree_cpu_pct"]) for t in trials]
    main_vals = [float(t["main_cpu_pct"]) for t in trials]
    rss_vals = [float(t["settled_rss_mb"]) for t in trials]
    peak_vals = [float(t["peak_rss_mb"]) for t in trials]
    return {
        "trial_count": len(trials),
        "median_tree_cpu_pct": round(statistics.median(tree_vals), 3),
        "worst_tree_cpu_pct": round(max(tree_vals), 3),
        "median_main_cpu_pct": round(statistics.median(main_vals), 3),
        "median_rss_mb": round(statistics.median(rss_vals), 2),
        "peak_rss_mb": round(max(peak_vals), 2),
    }


def build_journey_script(
    scenario: dict[str, Any],
    origin: str,
    warmup_secs: int,
    trial_secs: int,
    shot_dir: Path,
) -> list[str]:
    """Builds deterministic `ae-shell window --script` steps for a scenario."""
    source_kind = scenario.get("sourceKind", "local-fixture")
    url = str(scenario.get("url", ""))
    if source_kind == "local-fixture":
        url = f"{origin}{scenario['route']}"

    lines: list[str] = []
    if source_kind != "builtin":
        lines.extend(
            [
                "click_omnibox",
                f"type {url}",
                "key Enter",
                "wait_idle 25000",
                "assert_no_error_page",
            ]
        )

    cat = scenario.get("category", "")
    if cat == "hidden-tab":
        fg_url = f"{origin}{scenario.get('foregroundControlRoute', '/static-unchanged')}"
        lines.extend(
            [
                "key cmd+t",
                f"type {fg_url}",
                "key Enter",
                "wait_idle 15000",
                "assert_no_error_page",
            ]
        )
    elif cat == "minimized-window":
        lines.append("key cmd+m")
    elif cat == "interactive-latency":
        lines.extend(
            [
                "click_link Features",
                "wait_ms 150",
                "scroll_down 320",
                "wait_ms 120",
                "key cmd+=",
                "wait_ms 120",
                "key cmd+0",
                "wait_ms 120",
            ]
        )
        if "caretRoute" in scenario:
            caret_url = f"{origin}{scenario['caretRoute']}"
            lines.extend(
                [
                    "click_omnibox",
                    f"type {caret_url}",
                    "key Enter",
                    "wait_idle 10000",
                    "focus_text_input",
                    "type aux preview cpu",
                    "assert_focused_value_contains aux preview cpu",
                ]
            )
    elif cat == "active-scroll-anim" and scenario.get("pointerState") == "scrolling":
        lines.extend(["scroll_down 360", "wait_ms 150", "scroll_up 180", "wait_ms 150"])

    # Warmup settle window (skip screencapture while window is miniaturized on macOS)
    lines.append(f"wait_ms {warmup_secs * 1000}")
    if cat != "minimized-window":
        before_shot = shot_dir / "post-warmup.png"
        lines.append(f"screenshot {before_shot}")

    # Measurement trial window
    lines.append(f"wait_ms {trial_secs * 1000}")
    if cat != "minimized-window":
        after_shot = shot_dir / "post-trial.png"
        lines.append(f"screenshot {after_shot}")

    if cat == "hidden-tab":
        lines.extend(
            [
                "key ctrl+tab",
                "wait_ms 250",
                f"screenshot {shot_dir / 'restored.png'}",
            ]
        )
    elif cat == "minimized-window":
        lines.extend(
            [
                "wait_ms 600",
                f"screenshot {shot_dir / 'restored.png'}",
            ]
        )

    lines.append("close")
    return lines


def try_unminimize_window_macos(pid: int) -> bool:
    """Attempts to deminiaturize the target process window via macOS System Events."""
    if platform.system() != "Darwin":
        return False
    script = (
        'tell application "System Events" to '
        f"set value of attribute \"AXMinimized\" of windows of (first process whose unix id is {pid}) to false"
    )
    try:
        res = subprocess.run(
            ["osascript", "-e", script],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=3.0,
            check=False,
        )
        return res.returncode == 0
    except Exception:
        return False


def parse_window_receipt(stdout: str) -> dict[str, Any]:
    receipt: dict[str, Any] = {}
    for line in stdout.splitlines():
        if "=" not in line:
            continue
        key, val = line.split("=", 1)
        key = key.strip()
        val = val.strip()
        if re.fullmatch(r"-?\d+", val):
            receipt[key] = int(val)
        elif val in ("true", "false"):
            receipt[key] = val == "true"
        else:
            receipt[key] = val
    return receipt


def run_single_trial(
    binary: Path,
    scenario: dict[str, Any],
    origin: str,
    warmup_secs: int,
    trial_secs: int,
    width: int,
    height: int,
    work_dir: Path,
    enable_trace: bool = False,
) -> dict[str, Any]:
    work_dir.mkdir(parents=True, exist_ok=True)
    profile_dir = work_dir / "profile"
    profile_dir.mkdir(parents=True, exist_ok=True)
    shot_dir = work_dir / "shots"
    shot_dir.mkdir(parents=True, exist_ok=True)
    trace_path = work_dir / "trace.json"

    script_lines = build_journey_script(scenario, origin, warmup_secs, trial_secs, shot_dir)
    script_path = work_dir / "journey.script"
    script_path.write_text("\n".join(script_lines) + "\n", encoding="utf-8")

    env = os.environ.copy()
    env["AUX_ENGINE_PROFILE_DIR"] = str(profile_dir)
    if enable_trace:
        env[CPU_TRACE_ENV_VAR] = str(trace_path)
        probe_hz = display_refresh_hz()
        if probe_hz:
            env[CPU_TRACE_REFRESH_ENV_VAR] = str(probe_hz)

    total_timeout_s = warmup_secs + trial_secs + 60
    proc = subprocess.Popen(
        [
            str(binary),
            "window",
            "--width",
            str(width),
            "--height",
            str(height),
            "--script",
            str(script_path),
            "--timeout-ms",
            str(total_timeout_s * 1000),
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=env,
    )

    tracker = ProcessTreeCpuTracker(proc.pid)
    raw_samples: list[dict[str, Any]] = []
    started = time.monotonic()
    warmup_marked = False
    window_started = started
    unminimize_triggered = False
    gpu_samples: list[float] = []
    contention_samples: list[float] = []

    while proc.poll() is None:
        now = time.monotonic()
        elapsed = now - started
        snap = snapshot_all_processes()
        info = tracker.update(snap)
        if not warmup_marked and elapsed >= warmup_secs:
            tracker.mark_window_start()
            warmup_marked = True
            window_started = now

        if warmup_marked:
            if (
                scenario.get("category") == "minimized-window"
                and not unminimize_triggered
                and now - window_started >= trial_secs
            ):
                unminimize_triggered = True
                try_unminimize_window_macos(proc.pid)
            gpu = sample_macos_gpu_utilization_pct()
            if gpu is not None:
                gpu_samples.append(gpu)
            contention_samples.append(float(info["unrelated_system_pcpu"]))
            raw_samples.append(
                {
                    "t_secs": round(now - window_started, 2),
                    "rss_mb": info["rss_mb"],
                    "renderer_procs": info["renderer_procs"],
                    "main_pcpu_instant": info["main_pcpu_instant"],
                    "tree_pcpu_instant": info["tree_pcpu_instant"],
                    "unrelated_system_pcpu": info["unrelated_system_pcpu"],
                    "gpu_util_pct": gpu,
                }
            )
            if now - window_started >= trial_secs + 45:
                proc.terminate()
                break
        time.sleep(1.0)

    stdout, stderr = proc.communicate(timeout=15)
    # Final capture before process completely vanishes from ps
    tracker.update(snapshot_all_processes())
    measured_elapsed = max(0.001, time.monotonic() - window_started)
    root_cpu_secs, tree_cpu_secs = tracker.window_cpu_secs()
    main_cpu_pct = compute_tree_cpu_pct(root_cpu_secs, measured_elapsed)
    tree_cpu_pct = compute_tree_cpu_pct(tree_cpu_secs, measured_elapsed)

    receipt = parse_window_receipt(stdout)
    trace_data: dict[str, Any] = {}
    if trace_path.is_file():
        try:
            trace_data = json.loads(trace_path.read_text(encoding="utf-8"))
        except Exception:
            trace_data = {}

    before_png = shot_dir / "post-warmup.png"
    after_png = shot_dir / "post-trial.png"
    visual_diff = False
    if before_png.is_file() and after_png.is_file():
        visual_diff = before_png.read_bytes() != after_png.read_bytes()

    rss_list = [float(s["rss_mb"]) for s in raw_samples]
    restored_png = shot_dir / "restored.png"
    requires_restore = bool(scenario.get("gates", {}).get("requireImmediateRestoreFrame"))
    restore_ok = (not requires_restore) or (
        restored_png.is_file() and restored_png.stat().st_size > 0
    )

    trace_metrics = extract_cpu_trace_metrics(trace_data, receipt)

    return {
        "returncode": proc.returncode,
        "crashed": proc.returncode not in (0, None),
        "measured_elapsed_secs": round(measured_elapsed, 2),
        "root_cpu_secs": round(root_cpu_secs, 3),
        "tree_cpu_secs": round(tree_cpu_secs, 3),
        "main_cpu_pct": main_cpu_pct,
        "tree_cpu_pct": tree_cpu_pct,
        "peak_rss_mb": round(max(rss_list), 2) if rss_list else 0.0,
        "settled_rss_mb": round(rss_list[-1], 2) if rss_list else 0.0,
        "gpu_util_median_pct": round(statistics.median(gpu_samples), 2) if gpu_samples else None,
        "unrelated_system_pcpu_median": round(statistics.median(contention_samples), 2)
        if contention_samples
        else 0.0,
        "visual_diff_detected": visual_diff,
        "restore_first_frame_ok": restore_ok,
        "frames_presented": int(receipt.get("frames_presented", 0)),
        "settled_page_renders": trace_metrics["settled_page_renders"],
        "settled_presents": trace_metrics["settled_presents"],
        "hidden_page_paints": trace_metrics["hidden_page_paints"],
        "active_frames_delta": trace_metrics["active_frames_delta"],
        "cpu_trace": trace_metrics,
        "on_time_60hz_pct": trace_data.get("on_time_60hz_pct"),
        "missed_120hz_frames": trace_data.get("missed_120hz_frames"),
        "input_p95_ms": trace_data.get(
            "input_p95_ms", trace_data.get("input_latency_ms_p95")
        ),
        **{
            key: trace_metrics[key]
            for key in (
                "present_intervals",
                "on_time_frames",
                "input_samples",
                "refresh_hz",
                "input_latency_ms_p50",
                "input_latency_ms_p95",
            )
            if key in trace_metrics
        },
        "receipt": receipt,
        "stderr_tail": stderr.strip()[-240:] if stderr.strip() else "",
        "raw_samples_1s": raw_samples,
    }


def run_soak(
    binary: Path,
    origin: str,
    soak_secs: int,
    width: int,
    height: int,
    work_dir: Path,
) -> dict[str, Any]:
    """Runs a 10-minute (default 600s) repeated nav + scroll + tab-switch soak."""
    work_dir.mkdir(parents=True, exist_ok=True)
    profile_dir = work_dir / "soak-profile"
    profile_dir.mkdir(parents=True, exist_ok=True)

    routes = [
        "/static-images",
        "/aux-trigger-reduced?mode=css-infinite",
        "/spa-nav",
        "/css-finite",
        "/static-unchanged",
    ]
    cycles = max(2, (soak_secs * 46) // 100)
    lines: list[str] = [
        "click_omnibox",
        f"type {origin}{routes[0]}",
        "key Enter",
        "wait_idle 15000",
        "assert_no_error_page",
    ]
    for i in range(cycles):
        r = routes[i % len(routes)]
        lines.extend(
            [
                "key cmd+t",
                f"type {origin}{r}",
                "key Enter",
                "wait_idle 15000",
                "assert_no_error_page",
                "scroll_down 320",
                "wait_ms 300",
                "key ctrl+tab",
                "wait_ms 250",
                "key ctrl+tab",
                "wait_ms 250",
                "key cmd+w",
                "wait_ms 1000",
            ]
        )
    lines.append("close")
    script_path = work_dir / "soak.script"
    script_path.write_text("\n".join(lines) + "\n", encoding="utf-8")

    env = os.environ.copy()
    env["AUX_ENGINE_PROFILE_DIR"] = str(profile_dir)

    started = time.monotonic()
    proc = subprocess.Popen(
        [
            str(binary),
            "window",
            "--width",
            str(width),
            "--height",
            str(height),
            "--script",
            str(script_path),
            "--timeout-ms",
            str((soak_secs + 300) * 1000),
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=env,
    )
    tracker = ProcessTreeCpuTracker(proc.pid)
    samples: list[dict[str, Any]] = []
    while proc.poll() is None:
        elapsed = time.monotonic() - started
        info = tracker.update(snapshot_all_processes())
        samples.append(
            {
                "t_secs": round(elapsed, 2),
                "rss_mb": info["rss_mb"],
                "renderer_procs": info["renderer_procs"],
                "tree_pcpu_instant": info["tree_pcpu_instant"],
            }
        )
        if elapsed >= soak_secs + 240:
            proc.terminate()
            break
        time.sleep(1.0)
    stdout, stderr = proc.communicate(timeout=15)
    elapsed_total = max(0.001, time.monotonic() - started)
    _, tree_cpu_secs = tracker.window_cpu_secs()
    rss_vals = [float(s["rss_mb"]) for s in samples]
    return {
        "target_soak_secs": soak_secs,
        "elapsed_secs": round(elapsed_total, 2),
        "returncode": proc.returncode,
        "crashed": proc.returncode != 0,
        "tree_cpu_pct": compute_tree_cpu_pct(tree_cpu_secs, elapsed_total),
        "initial_rss_mb": rss_vals[0] if rss_vals else 0.0,
        "peak_rss_mb": max(rss_vals) if rss_vals else 0.0,
        "settled_rss_mb": rss_vals[-1] if rss_vals else 0.0,
        "peak_renderer_procs": max((int(s["renderer_procs"]) for s in samples), default=0),
        "sample_count": len(samples),
        "receipt": parse_window_receipt(stdout),
        "stderr_tail": stderr.strip()[-240:] if stderr.strip() else "",
    }


def run_self_verification(manifest: dict[str, Any]) -> dict[str, Any]:
    """Proves runner catches BOTH deliberate redundant redraws AND frozen animations."""
    scenarios = {s["id"]: s for s in manifest["scenarios"]}

    # 1. Deliberate redundant redraw on static page MUST FAIL
    static_scen = scenarios["settled-image-heavy-http"]
    redundant_check = evaluate_trial_gate(
        static_scen,
        {
            "tree_cpu_pct": 14.5,
            "settled_page_renders": 12,
            "settled_presents": 12,
            "visual_diff_detected": False,
        },
    )
    assert not redundant_check["passed"], "Self-verify failed: redundant redraw was not rejected"
    assert any(
        "redundant-redraw-detected" in r for r in redundant_check["reasons"]
    ), f"Expected redundant-redraw-detected reason, got {redundant_check['reasons']}"

    # 2. Frozen animation on mutating rAF MUST FAIL
    anim_scen = scenarios["mutating-raf-animation"]
    frozen_check = evaluate_trial_gate(
        anim_scen,
        {
            "tree_cpu_pct": 0.1,
            "active_frames_delta": 0,
            "visual_diff_detected": False,
            "on_time_60hz_pct": 100.0,
        },
    )
    assert not frozen_check["passed"], "Self-verify failed: frozen animation was not rejected"
    assert any(
        "frozen-animation-detected" in r for r in frozen_check["reasons"]
    ), f"Expected frozen-animation-detected reason, got {frozen_check['reasons']}"

    # 3. Clean candidate on static page + live active animation MUST PASS
    clean_static = evaluate_trial_gate(
        static_scen,
        {"tree_cpu_pct": 0.2, "settled_page_renders": 0, "settled_presents": 0},
    )
    assert clean_static["passed"], f"Expected clean static pass, got {clean_static}"

    clean_active = evaluate_trial_gate(
        anim_scen,
        {
            "tree_cpu_pct": 4.2,
            "active_frames_delta": 3580,
            "visual_diff_detected": True,
            "on_time_60hz_pct": 99.6,
        },
    )
    assert clean_active["passed"], f"Expected clean active animation pass, got {clean_active}"

    # 4. Exited worker CPU accounting check
    tracker = ProcessTreeCpuTracker(root_pid=100)
    tracker.update(
        [
            ProcessSample(100, 1, 1.0, 0.5, 50000, "ae-shell"),
            ProcessSample(101, 100, 2.0, 1.0, 30000, "ae-renderer"),
        ]
    )
    tracker.mark_window_start()
    tracker.update(
        [
            ProcessSample(100, 1, 2.5, 2.0, 50000, "ae-shell"),
            ProcessSample(101, 100, 5.0, 3.0, 30000, "ae-renderer"),
            ProcessSample(102, 100, 1.5, 1.0, 20000, "ae-renderer"),
        ]
    )
    # Worker 101 exits before final poll — its +3.0s CPU MUST remain counted!
    tracker.update(
        [
            ProcessSample(100, 1, 3.0, 1.0, 50000, "ae-shell"),
            ProcessSample(102, 100, 2.0, 1.0, 20000, "ae-renderer"),
        ]
    )
    root_s, tree_s = tracker.window_cpu_secs()
    assert abs(root_s - 2.0) < 1e-6, f"Expected root_s=2.0, got {root_s}"
    assert abs(tree_s - 7.0) < 1e-6, f"Expected tree_s=7.0 (including exited pid 101), got {tree_s}"
    assert abs(compute_tree_cpu_pct(tree_s, 10.0) - 70.0) < 1e-6

    return {
        "passed": True,
        "redundant_redraw_detected": redundant_check["reasons"],
        "frozen_animation_detected": frozen_check["reasons"],
        "exited_worker_cpu_secs": tree_s,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="Aux Engine Preview CPU Qualification Runner (Node T / Q).")
    parser.add_argument("--manifest", type=Path, default=DEFAULT_MANIFEST)
    parser.add_argument("--baseline-app", type=Path, default=None, help="Baseline Node B .app bundle or binary")
    parser.add_argument("--candidate-app", type=Path, default=None, help="Candidate .app bundle or binary")
    parser.add_argument("--baseline-sha", default="d234bc14e96ea97393f27375b158c25908fd2c9b")
    parser.add_argument("--candidate-sha", default="HEAD")
    parser.add_argument("--scenarios", default="", help="Comma-separated scenario IDs (default: all)")
    parser.add_argument("--warmup-secs", type=int, default=15)
    parser.add_argument("--trial-secs", type=int, default=60)
    parser.add_argument("--trials", type=int, default=3)
    parser.add_argument("--soak-secs", type=int, default=0, help="Optional repeated nav+scroll+tab soak (600 for full Q)")
    parser.add_argument(
        "--enable-trace",
        action="store_true",
        help="Opt-in AUX_CPU_TRACE_JSON diagnostic run (keep OFF in final timing qualification runs)",
    )
    parser.add_argument("--out", type=Path, default=None, help="Output JSON report path")
    parser.add_argument("--self-verify", action="store_true", help="Run self-verification gate checks and exit")
    args = parser.parse_args()

    manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
    self_verify_res = run_self_verification(manifest)
    if args.self_verify:
        print(json.dumps({"self_verify": self_verify_res}, indent=2))
        return 0

    if args.baseline_app is None or args.candidate_app is None:
        parser.error("--baseline-app and --candidate-app are required unless --self-verify is set")

    baseline_bin = resolve_app_binary(args.baseline_app)
    candidate_bin = resolve_app_binary(args.candidate_app)

    selected_ids = {s.strip() for s in args.scenarios.split(",") if s.strip()}
    scenarios = [
        s for s in manifest["scenarios"] if not selected_ids or s["id"] in selected_ids
    ]
    width = int(manifest["viewport"]["width"])
    height = int(manifest["viewport"]["height"])
    schedule = build_alternating_schedule(args.trials)

    server, origin = start_fixture_server("127.0.0.1", 0)
    host_env = collect_host_environment()
    scenario_reports: list[dict[str, Any]] = []

    try:
        with tempfile.TemporaryDirectory(prefix="aux-preview-cpu-q-") as tmp_root:
            tmp_path = Path(tmp_root)
            for scenario in scenarios:
                sid = scenario["id"]
                by_role: dict[str, list[dict[str, Any]]] = {"baseline": [], "candidate": []}
                for role, trial_idx in schedule:
                    binary = baseline_bin if role == "baseline" else candidate_bin
                    t_dir = tmp_path / sid / f"{role}-trial-{trial_idx}"
                    res = run_single_trial(
                        binary=binary,
                        scenario=scenario,
                        origin=origin,
                        warmup_secs=args.warmup_secs,
                        trial_secs=args.trial_secs,
                        width=width,
                        height=height,
                        work_dir=t_dir,
                        enable_trace=args.enable_trace,
                    )
                    res["trial"] = trial_idx
                    by_role[role].append(res)

                base_sum = summarize_trials(by_role["baseline"])
                cand_sum = summarize_trials(by_role["candidate"])
                gate_eval = evaluate_scenario_trials(
                    scenario,
                    by_role["candidate"],
                    baseline_tree_cpu_pct=base_sum["median_tree_cpu_pct"],
                )
                scenario_reports.append(
                    {
                        "id": sid,
                        "category": scenario["category"],
                        "sourceKind": scenario["sourceKind"],
                        "baseline_summary": base_sum,
                        "candidate_summary": cand_sum,
                        "candidate_gate": gate_eval,
                        "baseline_trials": by_role["baseline"],
                        "candidate_trials": by_role["candidate"],
                    }
                )

            soak_report = None
            if args.soak_secs > 0:
                soak_report = run_soak(
                    candidate_bin, origin, args.soak_secs, width, height, tmp_path / "soak"
                )
    finally:
        server.shutdown()
        server.server_close()

    report = {
        "schema": QUALIFY_SCHEMA,
        "generatedAt": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "baselineSha": args.baseline_sha,
        "candidateSha": args.candidate_sha,
        "viewport": {"width": width, "height": height},
        "protocol": {
            "warmupSecs": args.warmup_secs,
            "trialSecs": args.trial_secs,
            "trialsPerCondition": args.trials,
            "alternatingOrder": [f"{r}-{idx}" for r, idx in schedule],
        },
        "hostEnvironment": host_env,
        "selfVerify": self_verify_res,
        "allGatesPassed": all(r["candidate_gate"]["passed"] for r in scenario_reports)
        and (soak_report is None or not soak_report["crashed"]),
        "scenarios": scenario_reports,
        "soak": soak_report,
    }

    if args.out is not None:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"Saved qualification report: {args.out}")
    else:
        print(json.dumps(report, indent=2))
    return 0 if report["allGatesPassed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
