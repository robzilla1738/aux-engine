#!/usr/bin/env python3
"""Moonshot 03 verdict template per milestone (node Q).

Emits the required-proof table from the plan verbatim — thresholds are copied,
never rounded — with a status column, the exact command that produces the
number, and the evidence path. An overlays file can mark rows measured or
failed once a run exists; rows without an overlay stay `unmeasured` so an
unproven gate can never read as green by omission.

Usage:
    python3 verdict.py --out evidence/perf/moonshot03/VERDICT-TEMPLATE.md
    python3 verdict.py --state evidence/perf/moonshot03/verdict-state.json --out /tmp/v.md

State file shape (all keys optional, `note` free text):
    {"architecture/M1": {"status": "failed", "evidence": "path", "note": "child idle"}}
"""

from __future__ import annotations

import argparse
import json
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

SCHEMA = "aux-engine/moonshot03-verdict/1"

# Copied from the plan's acceptance table. Do not paraphrase thresholds.
ROWS: list[dict[str, str]] = [
    {
        "id": "architecture/M1",
        "proof": "M1 exit: both hosts display the same controlled page through the isolated path; two sites have independently verifiable process identities",
        "m2": "Isolated page execution by default in both Mac hosts; all renderer, site swap, iframe, storage and recovery tests pass",
        "m3": "No legacy in-process execution in the shipping-intent Mac path; an independent headless client exercises the same public contract",
        "command": "python3 tools/compat/ms03/replay.py --suite identity",
        "owner": "P + I (proof), Q (verdict)",
    },
    {
        "id": "native-browsing",
        "proof": "Two independent strict 100-site runs",
        "m2": "≥85/100 strict and ≥18/20 priority on each of two independent runs",
        "m3": "≥90/100 and ≥19/20, external blocks kept in the denominator",
        "command": "node tools/compat/native-journey-lab.ts --all --save-evidence evidence/perf/moonshot03/native-<run>.json",
        "owner": "W + Q",
    },
    {
        "id": "overlap",
        "proof": "Native/headless overlap on the same SHA",
        "m2": "≥85/100 recognizable at both widths and ≥16/20 Strong priority preserved",
        "m3": "≥85/100 that pass the native task are recognizable at both widths on the same SHA",
        "command": "node tools/compat/native-report.ts --overlap <native.json> <headless.json>",
        "owner": "W + Q",
    },
    {
        "id": "input-load",
        "proof": "UI latency and page latency reported separately",
        "m2": "p95 input-to-visible ≤50 ms including a background page load; controlled meaningful paint p95 ≤1 s warm and ≤2 s cold",
        "m3": "Maintained under multi-tab contention; reachable priority pages p75 ≤2.5 s warm and ≤4 s cold",
        "command": "python3 tools/compat/ms03/replay.py --suite input && python3 tools/compat/ms03/replay.py --suite paint",
        "owner": "J (engine), Q (measurement)",
    },
    {
        "id": "display",
        "proof": "Scroll frames on time, presented frames only",
        "m2": "≥99% on-time 60 Hz scroll frames; recorded as presented, not submitted",
        "m3": "SPEC zero-drop 120 Hz scroll target on actual supported hardware; synthetic results cannot close it",
        "command": "python3 evidence/perf/preview-cpu/qualify.py --scenarios infinite-css-scroll-and-sticky --enable-trace -- <baseline> <candidate>",
        "owner": "D (engine), Q (measurement)",
    },
    {
        "id": "cpu-energy",
        "proof": "Settled tree CPU, hidden CPU, moving fixture, improvement over baseline",
        "m2": "≤1% settled tree CPU, ≤0.5% hidden without required work, ≤10% moving fixture, ≥90% improvement over the reproducible original high baseline",
        "m3": "Preserved across both hosts; GPU load, energy, wakeups, CPU and memory compared together; any work moved outside the sampled processes flagged",
        "command": "python3 evidence/perf/preview-cpu/qualify.py --binary target/debug/ae-shell",
        "owner": "Q",
    },
    {
        "id": "endurance",
        "proof": "12-tab one-hour soak with mixed operations",
        "m2": "12 tabs, one hour, ≥100 mixed operations, zero unexpected crashes or stalls, no wrong-view commits; last warmed ten-minute median footprint within 10% of the first comparable interval",
        "m3": "Repeated with renderer and graphics recovery in separate controlled trials; leaked surfaces, workers and media tracked after close",
        "command": "python3 evidence/perf/moonshot02-qual/qualify.py soak --binary target/debug/ae-shell",
        "owner": "Q",
    },
    {
        "id": "negative-tests",
        "proof": "Negative tests fail loudly when a boundary is bypassed",
        "m2": "All five boundaries have a detector that bites: frozen page, early exit, stale frame, ignored input, duplicate commit",
        "m3": "Same detectors green on the shipping-intent path",
        "command": "python3 tools/compat/ms03/negatives.py --self-test && python3 tools/compat/ms03/negatives.py",
        "owner": "Q",
    },
]

HEADER = """# Moonshot 03 verdict template (node Q)

Generated {stamp} from BASE `{sha}`. Thresholds are copied from the plan; see
`evidence/perf/moonshot03/AUDIT.md` for what the harness can and cannot see today.

Status vocabulary — exactly one per row:

- `measured` — a run exists at the evidence path and the number is in the report.
- `failed` — a run exists and missed the threshold. The number is quoted, never averaged away.
- `unmeasured` — no run, or the needed instrumentation does not exist yet. Stays open.
- `blocked-external` — the attempt ran and the site/path was externally blocked; stays in the denominator.

Rules carried from the plan: external blocks stay in the denominator; UI and page
latency are reported separately; a failure is never averaged out; a passing
benchmark cannot close an architecture row.
"""


def render(sha: str, state: dict[str, Any]) -> str:
    lines = [HEADER.format(stamp=datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%MZ"),
                           sha=sha or "unknown")]
    for row in ROWS:
        entry = state.get(row["id"], {})
        status = entry.get("status", "unmeasured")
        lines.append(f"## {row['id']} — `{status}`\n")
        lines.append(f"- **Proof**: {row['proof']}")
        lines.append(f"- **M2 gate**: {row['m2']}")
        lines.append(f"- **M3 target**: {row['m3']}")
        lines.append(f"- **Command**: `{row['command']}`")
        lines.append(f"- **Evidence**: {entry.get('evidence', '_none yet_')}")
        lines.append(f"- **Measured value**: {entry.get('value', '_not measured_')}")
        lines.append(f"- **Owner**: {row['owner']}")
        if entry.get("note"):
            lines.append(f"- **Note**: {entry['note']}")
        lines.append("")
    counts: dict[str, int] = {}
    for row in ROWS:
        status = state.get(row["id"], {}).get("status", "unmeasured")
        counts[status] = counts.get(status, 0) + 1
    lines.append("## Totals\n")
    lines.append("| status | rows |")
    lines.append("| --- | ---: |")
    for status in ("measured", "failed", "blocked-external", "unmeasured"):
        lines.append(f"| {status} | {counts.get(status, 0)} |")
    lines.append(f"| **total** | {len(ROWS)} |")
    lines.append("")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--state", type=Path, default=None)
    parser.add_argument("--sha", default="")
    args = parser.parse_args(argv)

    state: dict[str, Any] = {}
    if args.state and args.state.is_file():
        state = json.loads(args.state.read_text(encoding="utf-8"))
        unknown = set(state) - {row["id"] for row in ROWS}
        if unknown:
            raise SystemExit(f"state has unknown row ids: {sorted(unknown)}")

    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(render(args.sha, state), encoding="utf-8")
    print(f"wrote {args.out} ({len(ROWS)} rows)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
