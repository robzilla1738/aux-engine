"""Judge a perf lab report from a hosted runner.

Hosted runners are shared virtual machines, so their times and sizes back no
claim and no product target is judged on them (roadmap rule for performance
hosts; packet TRUTH-20). What this checks is that the lab itself works there:
both labs measured something, and the gates that do not depend on the host's
speed or size pass. Every other gate is printed with its real result.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

SCHEMA = "aux-engine-perf-lab/2"
# Simulated clocks: the same on every host.
HOST_INDEPENDENT = ("energy_background_throttle", "frames_zero_drops_60_120_240hz")
MIN_LAUNCHES = 30


def result(gate: object) -> tuple[str, str]:
    if isinstance(gate, str):
        return gate, ""
    if isinstance(gate, dict):
        return str(gate.get("result")), str(gate.get("detail", ""))
    return "missing", ""


def problems(report: dict) -> list[str]:
    if report.get("schema") != SCHEMA:
        return [f"expected a report with schema {SCHEMA}"]
    found = []
    gates = report.get("gates") or {}
    for name in HOST_INDEPENDENT:
        verdict, detail = result(gates.get(name))
        if verdict != "pass":
            found.append(f"{name}: {verdict} {detail}".rstrip())
    startup = report.get("startup_lab") or {}
    for mode in ("warm", "cold"):
        if not (startup.get(mode) or {}).get("p50_ns"):
            found.append(f"startup lab measured no {mode} launches")
    if startup.get("launches", 0) < MIN_LAUNCHES:
        found.append(f"startup lab ran {startup.get('launches', 0)} launches, not {MIN_LAUNCHES}")
    rows = (report.get("memory_lab") or {}).get("aux_rows") or []
    if len(rows) < 2:
        found.append(f"memory lab measured {len(rows)} tab counts, and a rate per tab needs two")
    return found


def summary(report: dict) -> str:
    lines = [
        "## Hosted perf smoke run",
        "",
        "Shared virtual machine: numbers for investigation, not claims. Product targets",
        "are listed with their result but do not decide this check.",
        "",
        "| Gate | Result here | Detail |",
        "| --- | --- | --- |",
    ]
    for name, gate in sorted((report.get("gates") or {}).items()):
        verdict, detail = result(gate)
        lines.append(f"| `{name}` | {verdict} | {detail.replace('|', '/')} |")
    for row in (report.get("memory_lab") or {}).get("aux_rows") or []:
        lines.append(f"| memory, {row.get('tabs')} tabs | {int(row.get('pss_bytes', 0)) >> 20} MiB | |")
    return "\n".join(lines) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    parser.add_argument("--summary", type=Path, help="append the table to this file")
    args = parser.parse_args()
    try:
        report = json.loads(args.report.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        parser.error(str(error))
    table = summary(report)
    print(table)
    if args.summary:
        with args.summary.open("a", encoding="utf-8") as out:
            out.write(table)
    found = problems(report)
    for problem in found:
        print(f"perf smoke: {problem}", file=sys.stderr)
    return int(bool(found))


if __name__ == "__main__":
    sys.exit(main())
