"""Compare full WPT reftest receipts by case, per Aux Engine SPEC §24."""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

import bundle

# A rendered failure supplies more evidence than a harness error or a skip.
STATUS_RANK = {"skip": 0, "error": 1, "fail": 2, "pass": 3}


def cases(document: dict, where: str, *, legacy: bool = False) -> dict[str, dict]:
    if document.get("schema") != bundle.REFTEST_SCHEMA:
        raise bundle.BundleError(f"{where}: expected {bundle.REFTEST_SCHEMA}")
    metrics = bundle.reftest_metrics(document, where, require_side_counts=not legacy)
    if bundle.require_count(document, "executed", where) != metrics.total:
        raise bundle.BundleError(f"{where}: executed count disagrees with cases")
    bundle.require_string(document, "suite", where)
    bundle.require_object_field(document, "policy", where)
    bundle.require_object_field(document, "viewport", where)
    rows = {}
    for row in document["tests"]:
        name = row["name"]
        if row["status"] not in bundle.REFTEST_STATUSES:
            raise bundle.BundleError(f"{where}: unexpected status for {name}")
        for field in ("threshold", "pixel_budget"):
            bundle.require_count(row, field, name)
        if row["status"] in {"pass", "fail"}:
            validate_comparison(row)
        rows[name] = row
    return rows


def validate_comparison(row: dict) -> None:
    """Check the same three verdict conditions as the Rust reftest runner."""
    name = row["name"]
    must_differ = row.get("comparison_kind") == "mismatch"
    prefix = "mismatch_" if must_differ else ""
    pixels = bundle.require_count(row, f"{prefix}differing_pixels", name)
    delta = bundle.require_count(row, f"{prefix}max_channel_delta", name)
    if delta > 255 or (delta == 0) != (pixels == 0):
        raise bundle.BundleError(f"{name}: pixel count contradicts channel delta")
    hashes = bundle.require_object_field(row, "artifact_hashes", name)
    for role in bundle.RENDER_ROLES:
        bundle.require_sha256(hashes.get(role), f"{name}.{role}")
        bundle.require_string(row, f"{role}_size", name)
    same_size = row["actual_size"] == row["expected_size"]
    if (same_size and pixels == 0) != (hashes["actual"] == hashes["expected"]):
        raise bundle.BundleError(f"{name}: pixel count contradicts deterministic PNG hashes")
    matches = same_size and pixels <= row["pixel_budget"] and delta <= row["threshold"]
    passed = matches != must_differ
    if passed != (row["status"] == "pass"):
        raise bundle.BundleError(f"{name}: status contradicts comparison")


def regressions(baseline: dict, current: dict) -> list[str]:
    before = cases(baseline, "baseline", legacy=True)
    after = cases(current, "current")
    problems = []
    for field in ("suite", "viewport", "policy"):
        if baseline[field] != current[field]:
            problems.append(f"{field} changed")
    for name in sorted(before.keys() | after.keys()):
        if name not in after:
            problems.append(f"{name}: missing from run")
        elif name not in before:
            if after[name]["status"] != "pass":
                problems.append(f"{name}: new {after[name]['status']}")
        else:
            old, new = before[name], after[name]
            if STATUS_RANK[new["status"]] < STATUS_RANK[old["status"]]:
                problems.append(f"{name}: {old['status']} -> {new['status']}")
            if (old["status"] == new["status"] == "pass"
                    and any(old.get(field, 0) for field in bundle.PIXEL_COUNTS)
                    and not any(new[field] for field in bundle.PIXEL_COUNTS)):
                problems.append(f"{name}: visible pass became blank on both sides")
            limits = ["threshold", "pixel_budget"]
            for role in bundle.RENDER_ROLES:
                count = f"{role}_scripts_executed"
                if count not in old:
                    continue
                if count not in new:
                    if new["status"] == old["status"]:
                        problems.append(f"{name}: missing {role} render")
                    continue
                if new[count] < old[count]:
                    problems.append(f"{name}: decreased {count}")
                limits.extend((f"{role}_script_errors", f"{role}_unsupported_svg_elements"))
            must_differ = "mismatch" in (old.get("comparison_kind"), new.get("comparison_kind"))
            if old["status"] == new["status"] and old["status"] in {"pass", "fail"} and not must_differ:
                # Preserve improvements even within fuzzy limits and on known failures.
                if old["actual_size"] == old["expected_size"] and new["actual_size"] != new["expected_size"]:
                    problems.append(f"{name}: new size mismatch")
                limits.extend(("max_channel_delta", "differing_pixels"))
            for field in limits:
                if new[field] > old[field]:
                    problems.append(f"{name}: increased {field}")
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
        print(problem, file=sys.stderr)
    print(f"{current['suite']}: {len(current['tests'])} cases, {len(problems)} regressions")
    return int(bool(problems))


if __name__ == "__main__":
    sys.exit(main())
