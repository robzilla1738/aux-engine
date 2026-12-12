"""Require the same Test262 cases to pass on each native tier. Aux Engine §24."""

from __future__ import annotations

import argparse
from collections import Counter
from pathlib import Path

import bundle


TIERS = (
    "tier0-interpreter",
    "tier1-baseline-jit",
    "tier2-fast-optimizing-jit",
    "tier3-peak-optimizing-compiler",
)
NATIVE = {"emitted", "osr"}


def cases(report: dict, where: str) -> dict[str, dict]:
    metrics = bundle.test262_metrics(report, where)
    rows = bundle.require_object_field(report, "case_results", where)
    if not rows or len(rows) != metrics.total or set(report["tiers"]) != set(TIERS):
        raise bundle.BundleError(f"{where}: expected one row per case and all four tiers")
    for name, cells in rows.items():
        cells = bundle.require_object(cells, name)
        if not name or set(cells) != set(TIERS):
            raise bundle.BundleError(f"{where}: incomplete row for {name!r}")
        for tier, state in cells.items():
            accepted = {"interpreted"} if tier == TIERS[0] else NATIVE | {"deoptimized", "unavailable"}
            if not isinstance(state, str) or state not in accepted or (tier == TIERS[2] and state == "osr"):
                raise bundle.BundleError(f"{where}: {name} {tier} invalid execution state {state!r}")
    osr_passes = 0
    for tier in TIERS:
        summary = bundle.require_object_field(report["tiers"], tier, where)
        counts = Counter(row[tier] for row in rows.values())
        passed = counts["interpreted"] + counts["emitted"] + counts["osr"]
        expected = {
            "passed": passed, "total": len(rows), "harness_errors": 0,
            **{state: counts[state] for state in ("unavailable", "deoptimized", "emitted", "osr")},
        }
        if tier != TIERS[0]:
            for state in NATIVE:
                expected[f"{state}_passed"] = counts[state]
                expected[f"{state}_not_passed"] = 0
            osr_passes += counts["osr"]
        for field, count in expected.items():
            if bundle.require_count(summary, field, tier) != count:
                raise bundle.BundleError(f"{where}: {tier} {field} disagrees with case results")
    # Loop observations include partially executed variants and loops in
    # cells that also emitted a region. Every OSR pass needs its own entry,
    # but those passes need not account for every observed iteration.
    if osr_passes:
        osr = bundle.require_object_field(report, "osr", where)
        for field in ("cases_with_compiled_entries", "compiled_loops", "compiled_entries", "compiled_iterations"):
            if bundle.require_count(osr, field, f"{where}.osr") < osr_passes:
                raise bundle.BundleError(f"{where}: {field} too low for {osr_passes} OSR passes")
        if bundle.require_count(osr, "emulated_iterations", f"{where}.osr"):
            raise bundle.BundleError(f"{where}: OSR passes require native execution")
    return rows


def regressions(baseline: dict, current: dict) -> list[str]:
    before = cases(baseline, "baseline")
    after = cases(current, "current")
    problems = []
    for name in sorted(before):
        if name not in after:
            problems.append(f"{name}: missing from run")
            continue
        for tier in TIERS[1:]:
            if before[name][tier] in NATIVE and after[name][tier] not in NATIVE:
                problems.append(f"{name}: lost native pass in {tier}")
    return problems


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    try:
        baseline = bundle.decode_json(args.baseline.read_text(encoding="utf-8"), str(args.baseline))
        current = bundle.decode_json(args.current.read_text(encoding="utf-8"), str(args.current))
        problems = regressions(baseline, current)
    except (OSError, ValueError, bundle.BundleError) as error:
        parser.error(str(error))
    for problem in problems:
        print(problem)
    print(f"Test262: {len(current['case_results'])} cases across four tiers, {len(problems)} regressions")
    return int(bool(problems))


if __name__ == "__main__":
    raise SystemExit(main())
