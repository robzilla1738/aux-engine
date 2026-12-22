#!/usr/bin/env python3
"""Build the deterministic failure-ranking input for the scoreboard lane.

Spec: Aux Engine SPEC §1 (conformance north-star targets) and §24 (honest
measured conformance evidence). Existing receipts are read verbatim; counts are
never inferred from prose and missing receipts are skipped rather than assumed
green. Every row carries the failing/blocked test count, the blocked-site count
when the source is the 100-site compatibility lab, and the exact input receipt
path plus SHA-256.

Primary ranking is by `(sites_blocked, tests_blocked)` descending, so
whole-site blockers rank first for the 100-site scoreboard while conformance
test clusters remain ordered by their blocked test/subtest counts. Separate
`rank_by_tests` and `rank_by_sites` fields let the scoreboard re-sort without
re-reading receipts.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path
from typing import Any

SCHEMA = "aux-engine/conformance/failure-ranking/1"
WPT_FULL_SUITE_SCHEMA = "aux-engine/conformance/wpt-full-suite/1"
DEFAULT_COMPAT_LAB = "evidence/compat-lab/moonshot02-rc2-100-2026-12-17.json"
DEFAULT_IDL_RECEIPTS = (
    "evidence/moonshot04/idl-4-after-selection.json",
    "evidence/moonshot04/idl-4-after-html-dom.json",
)
DEFAULT_TEST262_TIER2 = "evidence/test262-full-2026-12-19-tier2.json"


class RankingError(Exception):
    pass


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def _read_json(path: Path) -> dict[str, Any]:
    document = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(document, dict):
        raise RankingError(f"{path}: expected a JSON object")
    return document


def _non_negative_int(value: Any, where: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        raise RankingError(f"{where}: expected a non-negative integer")
    return value


def _wpt_dom_inputs(repo: Path) -> list[Path]:
    choices: dict[str, dict[str, Path]] = {}
    for path in sorted((repo / "evidence").glob("wpt-dom-*.json")):
        name = path.name[len("wpt-dom-") : -len(".json")]
        if name.endswith("-full"):
            suite, kind = name[: -len("-full")], "full"
        elif name.endswith("-toplevel-testharness"):
            suite, kind = name[: -len("-toplevel-testharness")], "toplevel"
        else:
            suite, kind = name, "other"
        choices.setdefault(suite, {})[kind] = path
    selected: list[Path] = []
    for suite in sorted(choices):
        variants = choices[suite]
        selected.append(variants.get("full") or variants.get("toplevel") or variants.get("other"))
    return selected


def _idl_inputs(repo: Path) -> list[Path]:
    explicit = [repo / relative for relative in DEFAULT_IDL_RECEIPTS if (repo / relative).is_file()]
    if explicit:
        return explicit
    return sorted((repo / "evidence").glob("wpt-idlharness-*.json"))


def _compat_lab_input(repo: Path) -> Path | None:
    preferred = repo / DEFAULT_COMPAT_LAB
    if preferred.is_file():
        return preferred
    candidates = sorted(
        path
        for path in (repo / "evidence" / "compat-lab").glob("*-100-*.json")
        if "native-journeys" not in path.name
    )
    return candidates[-1] if candidates else None


def _row_for_wpt_dom(path: Path, repo: Path) -> dict[str, Any] | None:
    document = _read_json(path)
    totals = document.get("totals")
    if not isinstance(totals, dict):
        return None
    subtests = _non_negative_int(totals.get("subtests"), f"{path}.totals.subtests")
    passed = _non_negative_int(totals.get("pass"), f"{path}.totals.pass")
    failed = _non_negative_int(totals.get("fail", 0), f"{path}.totals.fail")
    errors = _non_negative_int(totals.get("error", 0), f"{path}.totals.error")
    unsupported = _non_negative_int(totals.get("unsupported", 0), f"{path}.totals.unsupported")
    blocked = max(0, subtests - passed)
    if blocked == 0:
        return None
    suite = path.name[len("wpt-dom-") : -len(".json")]
    if suite.endswith("-full"):
        suite = suite[: -len("-full")]
    elif suite.endswith("-toplevel-testharness"):
        suite = suite[: -len("-toplevel-testharness")]
    missing_apis = []
    for api in document.get("missing_apis", []):
        if isinstance(api, dict) and "name" in api:
            missing_apis.append(
                {
                    "name": str(api["name"]),
                    "occurrences": _non_negative_int(api.get("occurrences", 0), f"{path}.missing_apis"),
                }
            )
    missing_apis.sort(key=lambda row: (-row["occurrences"], row["name"]))
    return {
        "id": f"wpt-dom:{suite}",
        "area": "wpt-dom",
        "bucket": suite,
        "owner_hint": "runtime-dom",
        "tests_total": subtests,
        "tests_passed": passed,
        "tests_blocked": blocked,
        "tests_failing": failed + errors,
        "tests_unsupported": unsupported,
        "sites_blocked": 0,
        "priority_sites_blocked": 0,
        "evidence": [path.relative_to(repo).as_posix()],
        "detail": {
            "files_selected": totals.get("files_selected"),
            "fail": failed,
            "error": errors,
            "unsupported": unsupported,
            "missing_apis": missing_apis[:20],
        },
    }


def _row_for_idl(path: Path, repo: Path) -> dict[str, Any] | None:
    document = _read_json(path)
    totals = document.get("totals")
    if not isinstance(totals, dict):
        return None
    subtests = _non_negative_int(totals.get("subtests"), f"{path}.totals.subtests")
    passed = _non_negative_int(totals.get("pass"), f"{path}.totals.pass")
    failed = _non_negative_int(totals.get("fail", 0), f"{path}.totals.fail")
    errors = _non_negative_int(totals.get("error", 0), f"{path}.totals.error")
    unsupported = _non_negative_int(totals.get("unsupported", 0), f"{path}.totals.unsupported")
    blocked = max(0, subtests - passed)
    if blocked == 0:
        return None
    if "html-dom" in path.name:
        bucket = "html-dom-idlharness"
    elif "selection" in path.name:
        bucket = "dom-idlharness-14-files"
    else:
        bucket = path.stem
    missing_interfaces = []
    for item in document.get("missing_interfaces", []):
        if isinstance(item, dict) and "name" in item:
            missing_interfaces.append(str(item["name"]))
        elif isinstance(item, str):
            missing_interfaces.append(item)
    missing_interfaces.sort()
    return {
        "id": f"wpt-idlharness:{bucket}",
        "area": "wpt-idlharness",
        "bucket": bucket,
        "owner_hint": "runtime-idl",
        "tests_total": subtests,
        "tests_passed": passed,
        "tests_blocked": blocked,
        "tests_failing": failed + errors,
        "tests_unsupported": unsupported,
        "sites_blocked": 0,
        "priority_sites_blocked": 0,
        "evidence": [path.relative_to(repo).as_posix()],
        "detail": {
            "files_selected": totals.get("files_selected"),
            "fail": failed,
            "error": errors,
            "unsupported": unsupported,
            "missing_interfaces": missing_interfaces[:30],
        },
    }


def _row_for_reflection(path: Path, repo: Path) -> dict[str, Any] | None:
    document = _read_json(path)
    totals = document.get("totals")
    if not isinstance(totals, dict):
        return None
    subtests = _non_negative_int(totals.get("subtests"), f"{path}.totals.subtests")
    passed = _non_negative_int(totals.get("pass"), f"{path}.totals.pass")
    failed = _non_negative_int(totals.get("fail", 0), f"{path}.totals.fail")
    errors = _non_negative_int(totals.get("error", 0), f"{path}.totals.error")
    unsupported = _non_negative_int(totals.get("unsupported", 0), f"{path}.totals.unsupported")
    blocked = max(0, subtests - passed)
    if blocked == 0:
        return None
    category = path.stem[len("wpt-html-dom-reflection-") :] if path.stem.startswith("wpt-html-dom-reflection-") else path.stem
    return {
        "id": f"wpt-html-reflection:{category}",
        "area": "wpt-html-reflection",
        "bucket": category,
        "owner_hint": "runtime-html",
        "tests_total": subtests,
        "tests_passed": passed,
        "tests_blocked": blocked,
        "tests_failing": failed + errors,
        "tests_unsupported": unsupported,
        "sites_blocked": 0,
        "priority_sites_blocked": 0,
        "evidence": [path.relative_to(repo).as_posix()],
        "detail": {
            "files_selected": totals.get("files_selected"),
            "fail": failed,
            "error": errors,
            "unsupported": unsupported,
        },
    }


def _row_for_reftest(path: Path, repo: Path) -> dict[str, Any] | None:
    document = _read_json(path)
    total = _non_negative_int(document.get("total"), f"{path}.total")
    passed = _non_negative_int(document.get("passed"), f"{path}.passed")
    failed = _non_negative_int(document.get("failed", 0), f"{path}.failed")
    errors = _non_negative_int(document.get("errors", 0), f"{path}.errors")
    skipped = _non_negative_int(document.get("skipped", 0), f"{path}.skipped")
    blocked = max(0, total - passed)
    if blocked == 0:
        return None
    suite = str(document.get("suite") or path.stem)
    return {
        "id": f"wpt-reftest:{suite}",
        "area": "wpt-reftests",
        "bucket": suite,
        "owner_hint": "render-eng",
        "tests_total": total,
        "tests_passed": passed,
        "tests_blocked": blocked,
        "tests_failing": failed + errors,
        "tests_unsupported": skipped,
        "sites_blocked": 0,
        "priority_sites_blocked": 0,
        "evidence": [path.relative_to(repo).as_posix()],
        "detail": {
            "failed": failed,
            "errors": errors,
            "skipped": skipped,
            "policy": document.get("policy"),
        },
    }


def _row_for_test262(path: Path, repo: Path) -> dict[str, Any] | None:
    document = _read_json(path)
    tiers = document.get("tiers")
    case_results = document.get("case_results")
    if not isinstance(tiers, dict) or not isinstance(case_results, dict):
        return None
    tier_label = "tier2-fast-optimizing-jit" if "tier2-fast-optimizing-jit" in tiers else sorted(tiers)[0]
    summary = tiers.get(tier_label)
    if not isinstance(summary, dict):
        return None
    total = _non_negative_int(summary.get("total"), f"{path}.tiers.{tier_label}.total")
    passed = _non_negative_int(summary.get("passed"), f"{path}.tiers.{tier_label}.passed")
    blocked = max(0, total - passed)
    if blocked == 0:
        return None
    state_counts: dict[str, int] = {}
    for row in case_results.values():
        if not isinstance(row, dict):
            continue
        state = str(row.get(tier_label, "missing"))
        state_counts[state] = state_counts.get(state, 0) + 1
    failing = state_counts.get("failed", 0) + state_counts.get("error", 0)
    return {
        "id": f"test262:{path.stem}",
        "area": "test262",
        "bucket": f"test262-{tier_label}-full-corpus",
        "owner_hint": "runtime-js",
        "tests_total": total,
        "tests_passed": passed,
        "tests_blocked": blocked,
        "tests_failing": failing,
        "tests_unsupported": state_counts.get("unavailable", 0) + state_counts.get("deoptimized", 0),
        "sites_blocked": 0,
        "priority_sites_blocked": 0,
        "evidence": [path.relative_to(repo).as_posix()],
        "detail": {
            "tier": tier_label,
            "states": dict(sorted(state_counts.items())),
            "case_count": document.get("case_count"),
            "harness_errors": summary.get("harness_errors"),
        },
    }


def _rows_for_compat_lab(path: Path, repo: Path) -> list[dict[str, Any]]:
    document = _read_json(path)
    sites = document.get("sites")
    clusters = document.get("rootCauseClusters")
    if not isinstance(sites, list) or not isinstance(clusters, list):
        raise RankingError(f"{path}: expected sites and rootCauseClusters lists")
    by_bucket: dict[str, list[dict[str, Any]]] = {}
    for site in sites:
        if isinstance(site, dict):
            bucket = str(site.get("primaryRootCauseBucket", "unknown"))
            by_bucket.setdefault(bucket, []).append(site)
    rows: list[dict[str, Any]] = []
    for cluster in clusters:
        if not isinstance(cluster, dict):
            continue
        bucket = str(cluster.get("bucket", ""))
        if not bucket or bucket == "healthy-or-minor-diff":
            continue
        bucket_sites = sorted(by_bucket.get(bucket, []), key=lambda site: str(site.get("id", "")))
        site_ids = [str(site.get("id", "")) for site in bucket_sites]
        priority_sites = [
            str(site.get("id", ""))
            for site in bucket_sites
            if bool(site.get("priority"))
        ]
        count = len(bucket_sites) if bucket_sites else _non_negative_int(cluster.get("count", 0), f"{path}.rootCauseClusters.count")
        priority_count = (
            len(priority_sites)
            if bucket_sites
            else _non_negative_int(cluster.get("priorityCount", 0), f"{path}.rootCauseClusters.priorityCount")
        )
        if count == 0 and priority_count == 0:
            continue
        rows.append(
            {
                "id": f"compat-lab:{bucket}",
                "area": "100-site-lab",
                "bucket": bucket,
                "owner_hint": str(cluster.get("ownerHint", "unknown")),
                "tests_total": 0,
                "tests_passed": 0,
                "tests_blocked": 0,
                "tests_failing": 0,
                "tests_unsupported": 0,
                "sites_blocked": count,
                "priority_sites_blocked": priority_count,
                "evidence": [path.relative_to(repo).as_posix()],
                "detail": {
                    "run_label": document.get("runLabel"),
                    "engine_sha": document.get("engineSha"),
                    "chrome_version": document.get("chromeVersion"),
                    "total_sites_denominator": document.get("metrics", {}).get("totalSites", len(sites)),
                    "blocked_site_ids": site_ids,
                    "priority_blocked_site_ids": priority_sites,
                },
            }
        )
    return rows


def _display_path(path: Path, repo: Path) -> str:
    try:
        return path.resolve().relative_to(repo.resolve()).as_posix()
    except ValueError:
        return f"<external>/{path.name}"


def _wpt_full_suite_input(repo: Path, override: Path | None) -> Path | None:
    if override is not None:
        if not override.is_file():
            raise RankingError(f"WPT full-suite report not found: {override.name}")
        return override
    candidates = sorted(
        path
        for path in (repo / "evidence").glob("wpt-full-suite-*.json")
        if not path.name.endswith(".receipt.json")
    )
    return candidates[-1] if candidates else None


def _rows_for_wpt_full_suite(path: Path, repo: Path) -> list[dict[str, Any]]:
    document = _read_json(path)
    if document.get("schema") != WPT_FULL_SUITE_SCHEMA:
        raise RankingError(
            f"{path.name}: expected schema {WPT_FULL_SUITE_SCHEMA!r}, got {document.get('schema')!r}"
        )
    run = document.get("run")
    if not isinstance(run, dict):
        raise RankingError(f"{path.name}: missing run object")
    by_directory = run.get("by_directory")
    if not isinstance(by_directory, dict):
        raise RankingError(f"{path.name}: missing run.by_directory object")
    rel_path = _display_path(path, repo)
    rows: list[dict[str, Any]] = []
    included_sum = 0
    for directory in sorted(by_directory):
        record = by_directory[directory]
        if not isinstance(record, dict):
            raise RankingError(f"{path.name}.run.by_directory.{directory}: expected object")
        total = _non_negative_int(
            record.get("total"), f"{path.name}.run.by_directory.{directory}.total"
        )
        statuses = record.get("statuses")
        if not isinstance(statuses, dict):
            raise RankingError(f"{path.name}.run.by_directory.{directory}.statuses: expected object")
        parsed_statuses: dict[str, int] = {}
        for key, value in statuses.items():
            parsed_statuses[str(key)] = _non_negative_int(
                value, f"{path.name}.run.by_directory.{directory}.statuses.{key}"
            )
        if sum(parsed_statuses.values()) != total:
            raise RankingError(
                f"{path.name}.run.by_directory.{directory}: statuses sum "
                f"{sum(parsed_statuses.values())} != total {total}"
            )
        if record.get("excluded") is True:
            continue
        included_total = total - parsed_statuses.get("excluded", 0)
        included_sum += included_total
        passed = parsed_statuses.get("pass", 0)
        blocked = included_total - passed
        if blocked <= 0:
            continue
        failing = (
            parsed_statuses.get("fail", 0)
            + parsed_statuses.get("error", 0)
            + parsed_statuses.get("timeout", 0)
            + parsed_statuses.get("crash", 0)
        )
        unsupported = parsed_statuses.get("unmeasured", 0)
        reasons = record.get("unmeasured_reasons")
        parsed_reasons = (
            {str(k): _non_negative_int(v, f"{directory}.unmeasured_reasons.{k}") for k, v in sorted(reasons.items())}
            if isinstance(reasons, dict)
            else {}
        )
        rows.append(
            {
                "id": f"wpt-full-suite:{directory}",
                "area": "wpt-full-suite",
                "bucket": directory,
                "owner_hint": "wpt-conformance",
                "tests_total": included_total,
                "tests_passed": passed,
                "tests_blocked": blocked,
                "tests_failing": failing,
                "tests_unsupported": unsupported,
                "sites_blocked": 0,
                "priority_sites_blocked": 0,
                "evidence": [rel_path],
                "detail": {
                    "statuses": dict(sorted(parsed_statuses.items())),
                    "unmeasured_reasons": parsed_reasons,
                },
            }
        )
    denominator = run.get("denominator")
    if isinstance(denominator, dict) and "included_items" in denominator:
        expected_included = _non_negative_int(
            denominator["included_items"], f"{path.name}.run.denominator.included_items"
        )
        if included_sum != expected_included:
            raise RankingError(
                f"{path.name}: non-excluded directory totals sum {included_sum} "
                f"!= denominator.included_items {expected_included}"
            )
    return rows


def build_ranking(repo: Path, *, wpt_report: Path | None = None) -> dict[str, Any]:
    repo = Path(repo)
    rows: list[dict[str, Any]] = []
    input_paths: set[Path] = set()

    wpt_full_path = _wpt_full_suite_input(repo, wpt_report)
    if wpt_full_path is not None:
        input_paths.add(wpt_full_path)
        rows.extend(_rows_for_wpt_full_suite(wpt_full_path, repo))

    compat_path = _compat_lab_input(repo)
    if compat_path is not None:
        input_paths.add(compat_path)
        rows.extend(_rows_for_compat_lab(compat_path, repo))

    for path in _wpt_dom_inputs(repo):
        input_paths.add(path)
        row = _row_for_wpt_dom(path, repo)
        if row is not None:
            rows.append(row)

    for path in _idl_inputs(repo):
        input_paths.add(path)
        row = _row_for_idl(path, repo)
        if row is not None:
            rows.append(row)

    for path in sorted((repo / "evidence").glob("wpt-html-dom-reflection-*.json")):
        input_paths.add(path)
        row = _row_for_reflection(path, repo)
        if row is not None:
            rows.append(row)

    for path in sorted((repo / "evidence" / "reftests").glob("*.json")):
        input_paths.add(path)
        row = _row_for_reftest(path, repo)
        if row is not None:
            rows.append(row)

    test262_candidates = [repo / DEFAULT_TEST262_TIER2]
    test262_candidates.extend(sorted((repo / "evidence").glob("test262-full-*-tier2.json")))
    seen_test262: set[Path] = set()
    for path in test262_candidates:
        if path in seen_test262 or not path.is_file():
            continue
        seen_test262.add(path)
        input_paths.add(path)
        row = _row_for_test262(path, repo)
        if row is not None:
            rows.append(row)

    # Deduplicate by id in case alternate receipt names map to the same bucket.
    deduplicated: dict[str, dict[str, Any]] = {}
    for row in rows:
        deduplicated[row["id"]] = row
    ordered = [deduplicated[key] for key in sorted(deduplicated)]

    # Compute component ranks and primary rank.
    by_tests = sorted(ordered, key=lambda row: (-row["tests_blocked"], row["id"]))
    for index, row in enumerate(by_tests, 1):
        row["rank_by_tests"] = index
    by_sites = sorted(ordered, key=lambda row: (-row["sites_blocked"], row["id"]))
    for index, row in enumerate(by_sites, 1):
        row["rank_by_sites"] = index
    ordered.sort(key=lambda row: (-row["sites_blocked"], -row["tests_blocked"], row["id"]))
    for index, row in enumerate(ordered, 1):
        row["rank"] = index

    inputs = [
        {"path": _display_path(path, repo), "sha256": sha256_file(path)}
        for path in sorted(input_paths, key=lambda item: _display_path(item, repo))
    ]
    return {
        "schema": SCHEMA,
        "generator": "tools/conformance/failure_ranking.py",
        "ranking_policy": (
            "primary rank sorts by sites_blocked desc, tests_blocked desc, id asc; "
            "rank_by_tests and rank_by_sites expose independent orders"
        ),
        "inputs": inputs,
        "inputs_sha256": hashlib.sha256(
            json.dumps(inputs, sort_keys=True, separators=(",", ":")).encode("utf-8")
        ).hexdigest(),
        "rows": ordered,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", default=".")
    parser.add_argument("--wpt-report", default="")
    parser.add_argument("--out", required=True)
    args = parser.parse_args(argv)
    repo = Path(args.repo_root).resolve()
    wpt_report = Path(args.wpt_report) if args.wpt_report else None
    if wpt_report is not None and not wpt_report.is_absolute():
        wpt_report = Path.cwd() / wpt_report
    try:
        ranking = build_ranking(repo, wpt_report=wpt_report)
    except (RankingError, OSError, ValueError, json.JSONDecodeError) as error:
        print(f"failure-ranking: {error}", file=sys.stderr)
        return 2
    out = Path(args.out)
    if not out.is_absolute():
        out = Path.cwd() / out
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(ranking, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(
        f"failure-ranking: {len(ranking['rows'])} rows from {len(ranking['inputs'])} receipts -> {out}",
        file=sys.stderr,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
