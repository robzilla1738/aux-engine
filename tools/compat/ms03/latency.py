#!/usr/bin/env python3
"""Display-timing analysis over a recorded baseline run (node Q).

Consumes a directory produced by `replay.py` and derives, from the frozen trace
alone:

* the presented-frame interval distribution inside scroll windows,
* the share of intervals inside one 60 Hz and one 120 Hz period,
* the committed-vs-presented accounting,
* UI and page input latency reported separately and never merged.

Caveat kept in the output: an interval is measured from one present call to the
next, so "on time" here means "the host handed the next frame to Core Animation
inside the period". It is not scanout confirmation, which the engine cannot see
yet (see AUDIT.md, missing instrumentation).

Usage:
    python3 latency.py --run evidence/perf/moonshot03/baseline/<label>
"""

from __future__ import annotations

import argparse
import json
import statistics
import sys
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

import trace as trace_mod  # noqa: E402

PERIOD_60_MS = 1000.0 / 60.0
PERIOD_120_MS = 1000.0 / 120.0
SCROLL_TAIL_MS = 400.0  # keep analysing after the last wheel event


def _p(values: list[float], fraction: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, max(0, round(fraction * (len(ordered) - 1))))]


def analyse_trial(trace_path: Path) -> dict[str, Any]:
    events = trace_mod.read(trace_path)
    wheels = [e["t_ns"] for e in events if e["kind"] == "input" and e.get("input_kind") == "scroll"]
    presented = [e for e in events if e["kind"] == "frame_presented"]
    window = None
    if wheels:
        window = (wheels[0], wheels[-1] + int(SCROLL_TAIL_MS * 1e6))
    inside = [e for e in presented if window and window[0] <= e["t_ns"] <= window[1]]
    intervals = [
        (b["t_ns"] - a["t_ns"]) / 1e6 for a, b in zip(inside, inside[1:])
    ]
    derived = trace_mod.derive(events)
    return {
        "trace": str(trace_path),
        "wheel_events": len(wheels),
        "frames_in_window": len(inside),
        "frames_with_pixels": sum(1 for e in inside if (e.get("bytes") or 0) > 0),
        "interval_ms": {
            "count": len(intervals),
            "p50": round(_p(intervals, 0.50), 3) if intervals else None,
            "p95": round(_p(intervals, 0.95), 3) if intervals else None,
            "max": round(max(intervals), 3) if intervals else None,
        },
        "share_within_60hz_period": round(
            sum(1 for i in intervals if i <= PERIOD_60_MS) / len(intervals), 4
        ) if intervals else None,
        "share_within_120hz_period": round(
            sum(1 for i in intervals if i <= PERIOD_120_MS) / len(intervals), 4
        ) if intervals else None,
        "ui_latency_us": derived["ui_to_present_us"],
        "page_latency_us": derived["input_to_present_us"],
        "duplicate_presented": derived["duplicate_presented"],
        "unmatched_inputs": derived["unmatched_inputs"],
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", type=Path, required=True)
    parser.add_argument("--suite", default="scroll")
    parser.add_argument("--out", type=Path, default=None)
    args = parser.parse_args(argv)

    trials = sorted(args.run.glob(f"{args.suite}-*/trace.jsonl"))
    if not trials:
        print(f"no {args.suite}-* traces under {args.run}", file=sys.stderr)
        return 2

    rows = [analyse_trial(path) for path in trials]
    pooled = [
        (b["t_ns"] - a["t_ns"]) / 1e6
        for path in trials for a, b in zip(
            [e for e in trace_mod.read(path) if e["kind"] == "frame_presented"],
            [e for e in trace_mod.read(path) if e["kind"] == "frame_presented"][1:],
        )
    ]
    report = {
        "schema": "aux-engine/moonshot03-display@1",
        "run": str(args.run),
        "suite": args.suite,
        "trials": len(rows),
        "pooled_interval_ms": {
            "count": len(pooled),
            "p50": round(_p(pooled, 0.50), 3) if pooled else None,
            "p95": round(_p(pooled, 0.95), 3) if pooled else None,
        },
        "pooled_share_within_60hz_period": round(
            sum(1 for i in pooled if i <= PERIOD_60_MS) / len(pooled), 4
        ) if pooled else None,
        "on_time_60hz_gate": 0.99,
        "caveat": "intervals are present-call to present-call, not scanout",
        "cadence_note": (
            "a scripted scroll_down is a discrete jump: one wheel event, one upload. "
            "Intervals therefore measure the scripted step rate, not a 60 Hz cadence. "
            "A 60 Hz judgement needs an animated scroll."
        ),
        "per_trial": rows,
        "ui_latency_pooled_p95_us": _p(
            [r["ui_latency_us"]["p95"] for r in rows if r["ui_latency_us"]["p95"]], 0.95),
        "page_latency_pooled_p95_us": _p(
            [r["page_latency_us"]["p95"] for r in rows if r["page_latency_us"]["p95"]], 0.95),
        "median_frames_in_window": statistics.median([r["frames_in_window"] for r in rows]),
    }
    text = json.dumps(report, indent=2)
    if args.out:
        args.out.write_text(text + "\n", encoding="utf-8")
        print(f"wrote {args.out}")
    else:
        print(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
