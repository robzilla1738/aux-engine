#!/usr/bin/env python3
"""Whole-corpus Test262 all-four-tiers orchestrator with checkpoint/resume.

Spec: Aux Engine SPEC §1 (>= 99.8% of non-staging Test262 across all four JS
tiers) and §24 (Test262 Tier 0/1/2/3 forced on, including Annex B).

This orchestrator has no sampling, filter, skip, exclusion, tier-selection or
timeout override options. It enumerates every non-staging Test262 JavaScript
test (excluding `_FIXTURE.js` helper files, matching the Rust runner's
`load_selected_test262_cases` selection authority), partitions the sorted list
into deterministic chunks, stages each chunk by hard-link/copy so test ids stay
root-relative, runs the pinned `test262_runner` with `--tier all`, validates
every shard report, and merges the shards into one deterministic parity-matrix
JSON compatible with `tools/evidence/test262_ratchet.py` and
`tools/evidence/bundle.py`.

Checkpoint/resume: each completed chunk report is stored under `--state-dir`
and skipped on resume only when the corpus manifest, chunk layout, harness
digest and runner binary digest all match. A changed configuration is rejected
unless `--fresh` is passed. Nothing is reported as a full-corpus run unless the
tests root is the pinned `.corpora/test262/test` directory and every enumerated
case is present in the merged result.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import time
from collections import Counter
from pathlib import Path
from typing import Any

SCHEMA = "aux-engine/conformance/test262-all-tiers/1"
TIERS = (
    "tier0-interpreter",
    "tier1-baseline-jit",
    "tier2-fast-optimizing-jit",
    "tier3-peak-optimizing-compiler",
)
TIER_SUMMARY_FIELDS = {
    "tier0-interpreter": (
        "passed",
        "total",
        "harness_errors",
        "interpreted",
        "failed",
        "emitted",
        "deoptimized",
        "unavailable",
        "osr",
    ),
    "tier1-baseline-jit": (
        "passed",
        "total",
        "harness_errors",
        "interpreted",
        "failed",
        "emitted",
        "deoptimized",
        "unavailable",
        "osr",
        "emitted_passed",
        "osr_passed",
        "emitted_not_passed",
        "osr_not_passed",
    ),
    "tier2-fast-optimizing-jit": (
        "passed",
        "total",
        "harness_errors",
        "interpreted",
        "failed",
        "emitted",
        "deoptimized",
        "unavailable",
        "osr",
        "emitted_passed",
        "osr_passed",
        "emitted_not_passed",
        "osr_not_passed",
    ),
    "tier3-peak-optimizing-compiler": (
        "passed",
        "total",
        "harness_errors",
        "interpreted",
        "failed",
        "emitted",
        "deoptimized",
        "unavailable",
        "osr",
        "emitted_passed",
        "osr_passed",
        "emitted_not_passed",
        "osr_not_passed",
    ),
}
COMPILED_COVERAGE_FIELDS = (
    "emitted",
    "osr",
    "deoptimized",
    "unavailable",
    "unreported",
    "deoptimized_failed",
    "unavailable_failed",
)
ACCOUNTING_FIELDS = (
    "correct",
    "wrong",
    "not_compiled",
    "not_run",
    "native_entered",
    "native_correct",
    "native_wrong",
    "native_error",
)
DIAGNOSTIC_KIND_STATES = {
    "completion": "failed",
    "harness_error": "error",
    "deoptimized": "deoptimized",
    "unavailable": "unavailable",
}
OSR_FIELDS = (
    "cases_with_compiled_entries",
    "compiled_loops",
    "compiled_entries",
    "compiled_iterations",
    "emulated_iterations",
    "deopts",
)
ACCEPTED_STATES = {
    TIERS[0]: {"interpreted", "unavailable", "failed", "error"},
    TIERS[1]: {"emitted", "osr", "deoptimized", "unavailable", "failed", "error"},
    TIERS[2]: {"emitted", "deoptimized", "unavailable", "failed", "error"},
    TIERS[3]: {"emitted", "osr", "deoptimized", "unavailable", "failed", "error"},
}
REPO_ROOT = Path(__file__).resolve().parents[2]


class OrchestratorError(Exception):
    """Fatal orchestrator configuration, staging, runner, or merge failure."""


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def sha256_tree(root: Path) -> str:
    digest = hashlib.sha256()
    entries: list[str] = []
    for path in sorted(root.rglob("*")):
        if path.is_file():
            relative = path.relative_to(root).as_posix()
            entries.append(f"{relative}\t{sha256_file(path)}")
    digest.update("\n".join(entries).encode("utf-8"))
    return digest.hexdigest()


def display_path(path: Path, repo_root: Path) -> str:
    try:
        relative = os.path.relpath(os.path.abspath(path), os.path.abspath(repo_root))
    except ValueError:
        return f"<external>/{Path(path).name}"
    if relative == ".." or relative.startswith("../") or os.path.isabs(relative):
        return f"<external>/{Path(path).name}"
    return relative.replace(os.sep, "/")


def enumerate_test_ids(tests_root: Path) -> list[str]:
    """Enumerate every non-staging, non-`_FIXTURE.js` case in root-relative order."""
    root = Path(tests_root)
    if not root.is_dir():
        raise OrchestratorError(f"Test262 tests root is not a directory: {root}")
    ids: list[str] = []
    for path in root.rglob("*.js"):
        if not path.is_file():
            continue
        relative = path.relative_to(root).as_posix()
        parts = relative.split("/")
        if any(part == "staging" for part in parts):
            continue
        if path.name.endswith("_FIXTURE.js"):
            continue
        ids.append(relative)
    ids.sort()
    if not ids:
        raise OrchestratorError(f"no Test262 JavaScript tests found below {root}")
    return ids


def partition(ids: list[str], chunk_size: int) -> list[list[str]]:
    if chunk_size < 1:
        raise OrchestratorError("--chunk-size must be positive")
    return [ids[index : index + chunk_size] for index in range(0, len(ids), chunk_size)]


def _support_relative_paths(tests_root: Path, candidate_ids: set[str]) -> list[str]:
    support: list[str] = []
    for path in tests_root.rglob("*"):
        if not path.is_file():
            continue
        relative = path.relative_to(tests_root).as_posix()
        parts = relative.split("/")
        if any(part == "staging" for part in parts):
            continue
        if relative in candidate_ids:
            continue
        support.append(relative)
    support.sort()
    return support


def _link_or_copy(source: Path, destination: Path) -> None:
    destination.parent.mkdir(parents=True, exist_ok=True)
    if destination.exists():
        return
    try:
        os.link(source, destination)
    except OSError:
        shutil.copy2(source, destination)


def build_staging(
    tests_root: Path,
    shard_root: Path,
    chunk_ids: list[str],
    support_ids: list[str],
) -> None:
    if shard_root.exists():
        shutil.rmtree(shard_root)
    shard_root.mkdir(parents=True)
    for relative in support_ids:
        _link_or_copy(tests_root / relative, shard_root / relative)
    for relative in chunk_ids:
        _link_or_copy(tests_root / relative, shard_root / relative)


def _corpora_root(repo_root: Path) -> Path:
    override = os.environ.get("AUX_CORPORA_DIR", "").strip()
    if override:
        path = Path(override)
        return path if path.is_absolute() else repo_root / path
    return repo_root / ".corpora"


def _probe_corpus_revision(tests_root: Path) -> str | None:
    root = tests_root.resolve().parent
    if not (root / ".git").exists():
        return None
    completed = subprocess.run(
        ["git", "-C", str(root), "rev-parse", "HEAD"],
        capture_output=True,
        text=True,
        check=False,
    )
    if completed.returncode != 0:
        return None
    sha = completed.stdout.strip()
    if len(sha) == 40 and all(ch in "0123456789abcdef" for ch in sha):
        return sha
    return None


def _is_count(value: Any) -> bool:
    return not isinstance(value, bool) and isinstance(value, int) and value >= 0


def _reconcile_tier(
    tier: str,
    summary: dict[str, Any],
    counts: Counter[str],
    expected_total: int,
) -> None:
    if summary["total"] != expected_total:
        raise OrchestratorError(
            f"shard tier {tier}.total {summary['total']} != {expected_total}"
        )
    expected_passed = counts["interpreted"] + counts["emitted"] + counts["osr"]
    exact_checks = {
        "passed": expected_passed,
        "interpreted": counts["interpreted"],
        "deoptimized": counts["deoptimized"],
        "unavailable": counts["unavailable"],
        "failed": counts["failed"],
        "harness_errors": counts["error"],
    }
    for field, expected_value in exact_checks.items():
        if summary[field] != expected_value:
            raise OrchestratorError(
                f"shard tier {tier}.{field} {summary[field]} != case_results {expected_value}"
            )
    partition_sum = (
        summary["passed"]
        + summary["deoptimized"]
        + summary["unavailable"]
        + summary["failed"]
        + summary["harness_errors"]
    )
    if partition_sum != expected_total:
        raise OrchestratorError(
            f"shard tier {tier} partition sum {partition_sum} != {expected_total}"
        )
    if summary["emitted"] < counts["emitted"] or summary["osr"] < counts["osr"]:
        raise OrchestratorError(
            f"shard tier {tier} compiled counts below passing case_results"
        )
    if tier != TIERS[0]:
        if summary["emitted_passed"] != counts["emitted"]:
            raise OrchestratorError(f"shard tier {tier}.emitted_passed disagrees with case_results")
        if summary["osr_passed"] != counts["osr"]:
            raise OrchestratorError(f"shard tier {tier}.osr_passed disagrees with case_results")
        if summary["emitted_passed"] + summary["emitted_not_passed"] != summary["emitted"]:
            raise OrchestratorError(f"shard tier {tier}.emitted breakdown disagrees")
        if summary["osr_passed"] + summary["osr_not_passed"] != summary["osr"]:
            raise OrchestratorError(f"shard tier {tier}.osr breakdown disagrees")
    coverage = summary.get("compiled_coverage")
    if not isinstance(coverage, dict):
        raise OrchestratorError(f"shard tier {tier}.compiled_coverage is not an object")
    for field in COMPILED_COVERAGE_FIELDS:
        if not _is_count(coverage.get(field)):
            raise OrchestratorError(f"shard tier {tier}.compiled_coverage.{field} is not a count")
    coverage_total = (
        coverage["emitted"]
        + coverage["osr"]
        + coverage["deoptimized"]
        + coverage["unavailable"]
        + coverage["unreported"]
    )
    if coverage_total != expected_total:
        raise OrchestratorError(
            f"shard tier {tier}.compiled_coverage sum {coverage_total} != {expected_total}"
        )
    if coverage["emitted"] != summary["emitted"] or coverage["osr"] != summary["osr"]:
        raise OrchestratorError(f"shard tier {tier}.compiled_coverage disagrees with emitted/osr")
    if coverage["deoptimized"] != summary["deoptimized"] + coverage["deoptimized_failed"]:
        raise OrchestratorError(f"shard tier {tier}.compiled_coverage.deoptimized disagrees")
    if coverage["unavailable"] != summary["unavailable"] + coverage["unavailable_failed"]:
        raise OrchestratorError(f"shard tier {tier}.compiled_coverage.unavailable disagrees")
    accounting = summary.get("accounting")
    if not isinstance(accounting, dict):
        raise OrchestratorError(f"shard tier {tier}.accounting is not an object")
    for field in ACCOUNTING_FIELDS:
        if not _is_count(accounting.get(field)):
            raise OrchestratorError(f"shard tier {tier}.accounting.{field} is not a count")
    outcome_total = (
        accounting["correct"]
        + accounting["wrong"]
        + accounting["not_compiled"]
        + accounting["not_run"]
    )
    if outcome_total != expected_total:
        raise OrchestratorError(
            f"shard tier {tier}.accounting sum {outcome_total} != {expected_total}"
        )
    native_total = (
        accounting["native_correct"]
        + accounting["native_wrong"]
        + accounting["native_error"]
    )
    if accounting["native_entered"] != native_total:
        raise OrchestratorError(f"shard tier {tier}.accounting native breakdown disagrees")
    if accounting["correct"] != summary["passed"]:
        raise OrchestratorError(f"shard tier {tier}.accounting.correct disagrees with passed")
    if accounting["wrong"] > summary["failed"]:
        raise OrchestratorError(f"shard tier {tier}.accounting.wrong exceeds failed")
    if accounting["wrong"] < coverage["deoptimized_failed"] + coverage["unavailable_failed"]:
        raise OrchestratorError(
            f"shard tier {tier}.accounting.wrong drops uncompiled failed cases"
        )
    if accounting["not_run"] < summary["harness_errors"]:
        raise OrchestratorError(f"shard tier {tier}.accounting.not_run below harness_errors")
    expected_native_correct = (
        0 if tier == TIERS[0] else summary["emitted_passed"] + summary["osr_passed"]
    )
    if accounting["native_correct"] != expected_native_correct:
        raise OrchestratorError(f"shard tier {tier}.accounting.native_correct disagrees")
    if accounting["native_entered"] > summary["emitted"] + summary["osr"]:
        raise OrchestratorError(f"shard tier {tier}.accounting.native_entered exceeds compiled")
    if accounting["native_wrong"] > accounting["wrong"]:
        raise OrchestratorError(f"shard tier {tier}.accounting.native_wrong exceeds wrong")
    if accounting["native_error"] > summary["harness_errors"]:
        raise OrchestratorError(
            f"shard tier {tier}.accounting.native_error exceeds harness_errors"
        )


def validate_shard_report(report: Any, expected_ids: list[str]) -> None:
    if not isinstance(report, dict):
        raise OrchestratorError("shard report is not a JSON object")
    case_results = report.get("case_results")
    if not isinstance(case_results, dict):
        raise OrchestratorError("shard report lacks case_results object")
    if set(case_results) != set(expected_ids):
        missing = sorted(set(expected_ids) - set(case_results))[:5]
        extra = sorted(set(case_results) - set(expected_ids))[:5]
        raise OrchestratorError(
            f"shard case_ids mismatch (missing={missing}, extra={extra})"
        )
    if report.get("case_count") != len(expected_ids):
        raise OrchestratorError(
            f"shard case_count {report.get('case_count')!r} != {len(expected_ids)}"
        )
    tier_counts: dict[str, Counter[str]] = {tier: Counter() for tier in TIERS}
    for test_id, cells in case_results.items():
        if not isinstance(cells, dict) or set(cells) != set(TIERS):
            raise OrchestratorError(f"shard case {test_id} lacks all four tiers")
        for tier, state in cells.items():
            if not isinstance(state, str) or state not in ACCEPTED_STATES[tier]:
                raise OrchestratorError(
                    f"shard case {test_id} has invalid {tier} state {state!r}"
                )
            tier_counts[tier][state] += 1
    tiers = report.get("tiers")
    if not isinstance(tiers, dict) or set(tiers) != set(TIERS):
        raise OrchestratorError("shard report lacks all four tier summaries")
    for tier, fields in TIER_SUMMARY_FIELDS.items():
        summary = tiers.get(tier)
        if not isinstance(summary, dict):
            raise OrchestratorError(f"shard tier summary {tier} is not an object")
        for field in fields:
            if not _is_count(summary.get(field)):
                raise OrchestratorError(f"shard tier {tier}.{field} is not a count")
        _reconcile_tier(tier, summary, tier_counts[tier], len(expected_ids))
    osr = report.get("osr")
    if not isinstance(osr, dict):
        raise OrchestratorError("shard report lacks osr summary")
    for field in OSR_FIELDS:
        if not _is_count(osr.get(field)):
            raise OrchestratorError(f"shard osr.{field} is not a count")
    if not isinstance(osr.get("refusals"), dict):
        raise OrchestratorError("shard osr.refusals is not an object")
    for field in ("divergent_cases", "tier0_failures"):
        if not isinstance(report.get(field), list):
            raise OrchestratorError(f"shard report lacks {field} list")
    for field in ("diagnostic_samples", "variant_traces"):
        if not isinstance(report.get(field), dict):
            raise OrchestratorError(f"shard report lacks {field} object")
    for tier, samples in report["diagnostic_samples"].items():
        if tier not in TIERS or not isinstance(samples, list):
            continue
        for sample in samples:
            if not isinstance(sample, dict):
                continue
            expected_state = DIAGNOSTIC_KIND_STATES.get(str(sample.get("kind")))
            test_id = sample.get("test_id")
            if expected_state and test_id in case_results:
                actual_state = case_results[test_id][tier]
                if actual_state != expected_state:
                    raise OrchestratorError(
                        f"shard diagnostic {tier} {test_id} kind={sample.get('kind')!r} "
                        f"contradicts case_results state {actual_state!r}"
                    )


def merge_shard_reports(
    ids: list[str],
    chunks: list[list[str]],
    reports: list[dict[str, Any]],
) -> dict[str, Any]:
    if len(reports) != len(chunks):
        raise OrchestratorError("merge received the wrong number of shards")
    merged_cases: dict[str, Any] = {}
    merged_tiers: dict[str, dict[str, Any]] = {
        tier: {
            **{field: 0 for field in fields},
            "compiled_coverage": {field: 0 for field in COMPILED_COVERAGE_FIELDS},
            "accounting": {field: 0 for field in ACCOUNTING_FIELDS},
        }
        for tier, fields in TIER_SUMMARY_FIELDS.items()
    }
    merged_osr: dict[str, Any] = {field: 0 for field in OSR_FIELDS}
    merged_refusals: dict[str, int] = {}
    divergent: set[str] = set()
    tier0_failures: dict[str, dict[str, Any]] = {}
    diagnostic_samples: dict[str, dict[str, dict[str, Any]]] = {tier: {} for tier in TIERS}
    variant_traces: dict[str, dict[str, Any]] = {tier: {} for tier in TIERS[1:]}

    for expected_ids, report in zip(chunks, reports, strict=True):
        validate_shard_report(report, expected_ids)
        for test_id, cells in report["case_results"].items():
            if test_id in merged_cases:
                raise OrchestratorError(f"duplicate shard case {test_id}")
            merged_cases[test_id] = cells
        for tier, fields in TIER_SUMMARY_FIELDS.items():
            for field in fields:
                merged_tiers[tier][field] += report["tiers"][tier][field]
            for field in COMPILED_COVERAGE_FIELDS:
                merged_tiers[tier]["compiled_coverage"][field] += report["tiers"][tier][
                    "compiled_coverage"
                ][field]
            for field in ACCOUNTING_FIELDS:
                merged_tiers[tier]["accounting"][field] += report["tiers"][tier]["accounting"][
                    field
                ]
        osr = report["osr"]
        for field in OSR_FIELDS:
            merged_osr[field] += osr[field]
        for reason, count in osr["refusals"].items():
            merged_refusals[str(reason)] = merged_refusals.get(str(reason), 0) + int(count)
        divergent.update(str(case) for case in report["divergent_cases"])
        for row in report["tier0_failures"]:
            if isinstance(row, dict) and "id" in row:
                tier0_failures[str(row["id"])] = row
        for tier, samples in report["diagnostic_samples"].items():
            if tier not in diagnostic_samples or not isinstance(samples, list):
                continue
            for sample in samples:
                if isinstance(sample, dict) and "test_id" in sample:
                    diagnostic_samples[tier][str(sample["test_id"])] = sample
        for tier, traces in report["variant_traces"].items():
            if tier not in variant_traces or not isinstance(traces, dict):
                continue
            for case_id, rows in traces.items():
                if case_id in variant_traces[tier]:
                    raise OrchestratorError(f"duplicate variant trace for {tier} {case_id}")
                variant_traces[tier][str(case_id)] = rows

    if set(merged_cases) != set(ids):
        missing = sorted(set(ids) - set(merged_cases))[:5]
        extra = sorted(set(merged_cases) - set(ids))[:5]
        raise OrchestratorError(f"merged case set mismatch (missing={missing}, extra={extra})")
    for tier in TIERS:
        if merged_tiers[tier]["total"] != len(ids):
            raise OrchestratorError(
                f"merged tier {tier}.total {merged_tiers[tier]['total']} != {len(ids)}"
            )
    tier0_expected_failures = merged_tiers[TIERS[0]]["total"] - merged_tiers[TIERS[0]]["passed"]
    if len(tier0_failures) != tier0_expected_failures:
        raise OrchestratorError(
            f"merged tier0 failures {len(tier0_failures)} != {tier0_expected_failures}"
        )
    merged_osr["refusals"] = dict(sorted(merged_refusals.items()))
    aggregate: dict[str, Any] = {
        "case_count": len(ids),
        "case_results": {key: merged_cases[key] for key in sorted(merged_cases)},
        "diagnostic_samples": {
            tier: [diagnostic_samples[tier][key] for key in sorted(diagnostic_samples[tier])][:4096]
            for tier in TIERS
        },
        "divergent_cases": sorted(divergent),
        "osr": {key: merged_osr[key] for key in (*OSR_FIELDS, "refusals")},
        "tier0_failures": [tier0_failures[key] for key in sorted(tier0_failures)],
        "tiers": {
            tier: {
                **{field: merged_tiers[tier][field] for field in fields},
                "compiled_coverage": {
                    field: merged_tiers[tier]["compiled_coverage"][field]
                    for field in COMPILED_COVERAGE_FIELDS
                },
                "accounting": {
                    field: merged_tiers[tier]["accounting"][field] for field in ACCOUNTING_FIELDS
                },
            }
            for tier, fields in TIER_SUMMARY_FIELDS.items()
        },
        "variant_traces": {
            tier: {key: variant_traces[tier][key] for key in sorted(variant_traces[tier])}
            for tier in TIERS[1:]
            if variant_traces[tier]
        },
    }
    return aggregate


def _write_json_atomic(path: Path, document: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + ".tmp")
    temporary.write_text(
        json.dumps(document, indent=2, sort_keys=True, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )
    os.replace(temporary, path)


def _config_document(
    *,
    tests_root: Path,
    harness: Path,
    runner: Path,
    ids: list[str],
    chunks: list[list[str]],
    chunk_size: int,
    jobs: int,
) -> dict[str, Any]:
    return {
        "schema": SCHEMA,
        "tests_root_realpath": str(tests_root.resolve()),
        "tests_root_display": display_path(tests_root, REPO_ROOT),
        "harness_sha256": sha256_tree(harness),
        "runner_sha256": sha256_file(runner),
        "tests_manifest_digest": sha256_text("\n".join(ids)),
        "test_count": len(ids),
        "chunk_size": chunk_size,
        "chunk_count": len(chunks),
        "chunk_digests": [sha256_text("\n".join(chunk)) for chunk in chunks],
        "tier_args": ["--tier", "all"],
        "jobs_for_future_chunks": jobs,
    }


def _load_config(state_dir: Path) -> dict[str, Any] | None:
    config_path = state_dir / "config.json"
    if not config_path.exists():
        return None
    try:
        document = json.loads(config_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise OrchestratorError(f"cannot read state config {config_path}: {error}") from error
    if not isinstance(document, dict) or document.get("schema") != SCHEMA:
        raise OrchestratorError(f"state dir {state_dir} is not a compatible Test262 orchestration state")
    return document


def _state_compatible(existing: dict[str, Any], current: dict[str, Any]) -> list[str]:
    differences: list[str] = []
    keys = (
        "tests_root_realpath",
        "harness_sha256",
        "runner_sha256",
        "tests_manifest_digest",
        "test_count",
        "chunk_size",
        "chunk_count",
        "chunk_digests",
        "tier_args",
    )
    for key in keys:
        if existing.get(key) != current.get(key):
            differences.append(key)
    return differences


def _reset_state_dir(state_dir: Path) -> None:
    if not state_dir.exists():
        return
    existing = _load_config(state_dir)
    if existing is None:
        if any(state_dir.iterdir()):
            raise OrchestratorError(
                f"refusing to clear non-empty directory that is not Test262 state: {state_dir}"
            )
        return
    shutil.rmtree(state_dir)


def _read_proc_rss_kib(pid: int) -> int | None:
    status_path = Path(f"/proc/{pid}/status")
    try:
        for line in status_path.read_text(encoding="utf-8").splitlines():
            if line.startswith("VmRSS:"):
                parts = line.split()
                if len(parts) >= 2:
                    return int(parts[1])
    except (OSError, ValueError):
        return None
    return None


def _run_runner_checked(
    command: list[str],
    *,
    cwd: Path,
    max_rss_mib: int,
) -> tuple[int, str, str, str | None]:
    if max_rss_mib <= 0:
        completed = subprocess.run(
            command,
            cwd=cwd,
            capture_output=True,
            text=True,
            check=False,
        )
        return completed.returncode, completed.stdout, completed.stderr, None
    limit_kib = max_rss_mib * 1024
    proc = subprocess.Popen(
        command,
        cwd=cwd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    rss_reason: str | None = None
    while proc.poll() is None:
        rss_kib = _read_proc_rss_kib(proc.pid)
        if rss_kib is not None and rss_kib > limit_kib:
            rss_reason = f"runner exceeded --max-rss-mib {max_rss_mib} ({rss_kib // 1024} MiB)"
            proc.kill()
            break
        time.sleep(0.2)
    stdout, stderr = proc.communicate()
    return proc.returncode, stdout or "", stderr or "", rss_reason


def _crash_shard_report(test_id: str, reason: str) -> dict[str, Any]:
    message = reason[:500]
    tiers: dict[str, Any] = {}
    for tier in TIERS:
        summary: dict[str, Any] = {
            "passed": 0,
            "total": 1,
            "harness_errors": 1,
            "interpreted": 0,
            "failed": 0,
            "emitted": 0,
            "deoptimized": 0,
            "unavailable": 0,
            "osr": 0,
            "compiled_coverage": {
                field: (1 if field == "unreported" else 0)
                for field in COMPILED_COVERAGE_FIELDS
            },
            "accounting": {
                field: (1 if field == "not_run" else 0)
                for field in ACCOUNTING_FIELDS
            },
        }
        if tier != TIERS[0]:
            summary.update(
                emitted_passed=0, osr_passed=0, emitted_not_passed=0, osr_not_passed=0
            )
        tiers[tier] = summary
    return {
        "case_count": 1,
        "case_results": {test_id: {tier: "error" for tier in TIERS}},
        "tiers": tiers,
        "osr": {
            **{field: 0 for field in OSR_FIELDS},
            "refusals": {},
        },
        "divergent_cases": [],
        "tier0_failures": [{"id": test_id, "completion": f"harness error: {message}"}],
        "diagnostic_samples": {
            tier: [
                {
                    "test_id": test_id,
                    "kind": "harness_error",
                    "baseline": "unreported",
                    "message": message,
                }
            ]
            for tier in TIERS
        },
        "variant_traces": {},
    }


def _run_chunk_with_bisection(
    *,
    index: int,
    tag: str,
    chunk_ids: list[str],
    tests_root: Path,
    harness: Path,
    runner: Path,
    staging_root: Path,
    reports_dir: Path,
    support_ids: list[str],
    jobs: int,
    max_rss_mib: int,
    repo_root: Path,
) -> dict[str, Any]:
    shard_root = staging_root / tag
    temporary_report = reports_dir / f".{tag}.tmp.json"
    temporary_receipt = reports_dir / f".{tag}.tmp.receipt.json"
    try:
        build_staging(tests_root, shard_root, chunk_ids, support_ids)
        for stale in (temporary_report, temporary_receipt):
            if stale.exists():
                stale.unlink()
        command = [
            str(runner),
            "--tests",
            str(shard_root),
            "--harness",
            str(harness),
            "--tier",
            "all",
            "--jobs",
            str(jobs),
            "--out",
            str(temporary_report),
        ]
        rc, stdout, stderr, rss_reason = _run_runner_checked(
            command,
            cwd=repo_root,
            max_rss_mib=max_rss_mib,
        )
        if rc < 0 or rss_reason is not None:
            reason = rss_reason or f"runner terminated by signal {-rc}"
            if len(chunk_ids) == 1:
                print(
                    f"test262-all-tiers: recording {chunk_ids[0]} as harness_error ({reason})",
                    file=sys.stderr,
                    flush=True,
                )
                return _crash_shard_report(chunk_ids[0], reason)
            mid = len(chunk_ids) // 2
            left, right = chunk_ids[:mid], chunk_ids[mid:]
            print(
                f"test262-all-tiers: chunk {index + 1} ({tag}, {len(chunk_ids)} cases) "
                f"{reason}; bisecting into {len(left)} + {len(right)} with --jobs 1",
                file=sys.stderr,
                flush=True,
            )
            left_report = _run_chunk_with_bisection(
                index=index,
                tag=f"{tag}-L",
                chunk_ids=left,
                tests_root=tests_root,
                harness=harness,
                runner=runner,
                staging_root=staging_root,
                reports_dir=reports_dir,
                support_ids=support_ids,
                jobs=1,
                max_rss_mib=max_rss_mib,
                repo_root=repo_root,
            )
            right_report = _run_chunk_with_bisection(
                index=index,
                tag=f"{tag}-R",
                chunk_ids=right,
                tests_root=tests_root,
                harness=harness,
                runner=runner,
                staging_root=staging_root,
                reports_dir=reports_dir,
                support_ids=support_ids,
                jobs=1,
                max_rss_mib=max_rss_mib,
                repo_root=repo_root,
            )
            return merge_shard_reports(chunk_ids, [left, right], [left_report, right_report])
        if rc != 0:
            detail = (stderr or stdout).strip().splitlines()
            tail = detail[-1] if detail else ""
            raise OrchestratorError(
                f"test262_runner failed on chunk {index} ({len(chunk_ids)} cases) "
                f"with exit {rc}: {tail[:300]}"
            )
        if not temporary_report.is_file():
            raise OrchestratorError(f"test262_runner wrote no report for chunk {index}")
        candidate = json.loads(temporary_report.read_text(encoding="utf-8"))
        validate_shard_report(candidate, chunk_ids)
        return candidate
    finally:
        for stale in (temporary_report, temporary_receipt):
            if stale.exists():
                stale.unlink()
        if shard_root.exists():
            shutil.rmtree(shard_root, ignore_errors=True)


def run_orchestrator(
    *,
    tests_root: Path,
    harness: Path,
    runner: Path,
    out_path: Path,
    state_dir: Path,
    chunk_size: int = 512,
    jobs: int = 1,
    max_rss_mib: int = 0,
    fresh: bool = False,
    require_existing_state: bool = False,
    meta_out: Path | None = None,
    repo_root: Path = REPO_ROOT,
) -> dict[str, Any]:
    tests_root = Path(tests_root)
    harness = Path(harness)
    runner = Path(runner)
    out_path = Path(out_path)
    state_dir = Path(state_dir)
    if not harness.is_dir():
        raise OrchestratorError(f"Test262 harness dir does not exist: {harness}")
    if not runner.is_file():
        raise OrchestratorError(f"test262_runner binary does not exist: {runner}")
    if jobs < 1:
        raise OrchestratorError("--jobs must be positive")
    if max_rss_mib < 0:
        raise OrchestratorError("--max-rss-mib must be non-negative")
    ids = enumerate_test_ids(tests_root)
    chunks = partition(ids, chunk_size)
    config = _config_document(
        tests_root=tests_root,
        harness=harness,
        runner=runner,
        ids=ids,
        chunks=chunks,
        chunk_size=chunk_size,
        jobs=jobs,
    )

    if fresh:
        _reset_state_dir(state_dir)
    existing_config = _load_config(state_dir) if state_dir.exists() else None
    if require_existing_state and existing_config is None:
        raise OrchestratorError(f"--resume requested but no checkpoint exists at {state_dir}")
    if existing_config is not None:
        differences = _state_compatible(existing_config, config)
        if differences:
            raise OrchestratorError(
                "existing state dir is incompatible with this run ("
                + ", ".join(differences)
                + "); pass --fresh to discard it"
            )
    else:
        if state_dir.exists() and any(state_dir.iterdir()):
            raise OrchestratorError(
                f"state dir {state_dir} is non-empty and not a Test262 orchestration state; refusing to overwrite"
            )
        state_dir.mkdir(parents=True, exist_ok=True)
        _write_json_atomic(state_dir / "config.json", config)
        existing_config = config

    reports_dir = state_dir / "reports"
    reports_dir.mkdir(parents=True, exist_ok=True)
    staging_root = state_dir / "staging"
    support_ids = _support_relative_paths(tests_root, set(ids))

    shard_reports: list[dict[str, Any]] = []
    executed_chunks = 0
    resumed_chunks = 0

    for index, chunk_ids in enumerate(chunks):
        report_path = reports_dir / f"chunk-{index:04d}.json"
        report: dict[str, Any] | None = None
        if report_path.is_file():
            try:
                candidate = json.loads(report_path.read_text(encoding="utf-8"))
                validate_shard_report(candidate, chunk_ids)
                report = candidate
                resumed_chunks += 1
            except (OSError, json.JSONDecodeError, OrchestratorError):
                report = None
                try:
                    report_path.unlink()
                except OSError:
                    pass
        if report is None:
            report = _run_chunk_with_bisection(
                index=index,
                tag=f"chunk-{index:04d}",
                chunk_ids=chunk_ids,
                tests_root=tests_root,
                harness=harness,
                runner=runner,
                staging_root=staging_root,
                reports_dir=reports_dir,
                support_ids=support_ids,
                jobs=jobs,
                max_rss_mib=max_rss_mib,
                repo_root=repo_root,
            )
            _write_json_atomic(report_path, report)
            executed_chunks += 1
            if len(chunks) >= 10:
                print(
                    f"test262-all-tiers: chunk {index + 1}/{len(chunks)} done "
                    f"({len(chunk_ids)} cases)",
                    file=sys.stderr,
                    flush=True,
                )
        shard_reports.append(report)

    aggregate = merge_shard_reports(ids, chunks, shard_reports)
    _write_json_atomic(out_path, aggregate)

    is_full = tests_root.resolve() == (_corpora_root(repo_root) / "test262" / "test").resolve()
    meta = {
        "schema": SCHEMA,
        "tests_root": display_path(tests_root, repo_root),
        "harness": display_path(harness, repo_root),
        "tests_manifest_digest": config["tests_manifest_digest"],
        "runner_sha256": config["runner_sha256"],
        "denominator_scope": "full-corpus" if is_full else "subset",
        "is_full_corpus": is_full,
        "case_count": len(ids),
        "chunk_count": len(chunks),
        "chunk_size": chunk_size,
        "tiers": aggregate["tiers"],
        "result_sha256": sha256_file(out_path),
        "selection": "all non-staging .js tests excluding *_FIXTURE.js",
    }
    if meta_out is not None:
        _write_json_atomic(meta_out, meta)
    return {
        "aggregate": aggregate,
        "meta": meta,
        "executed_chunks": executed_chunks,
        "resumed_chunks": resumed_chunks,
    }


def main(argv: list[str] | None = None) -> int:
    repo_root = Path(__file__).resolve().parents[2]
    corpora_root = _corpora_root(repo_root)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tests-root", default=str(corpora_root / "test262" / "test"))
    parser.add_argument("--harness", default=str(corpora_root / "test262" / "harness"))
    parser.add_argument("--runner", default="target/release/test262_runner")
    parser.add_argument("--out", required=True)
    parser.add_argument("--state-dir", default="")
    parser.add_argument("--meta-out", default="")
    parser.add_argument("--chunk-size", type=int, default=512)
    parser.add_argument("--jobs", type=int, default=1)
    parser.add_argument("--max-rss-mib", type=int, default=0)
    parser.add_argument("--fresh", action="store_true")
    parser.add_argument("--resume", action="store_true")
    args = parser.parse_args(argv)
    if args.fresh and args.resume:
        print("test262-all-tiers: --fresh and --resume are mutually exclusive", file=sys.stderr)
        return 2
    out_path = Path(args.out)
    if not out_path.is_absolute():
        out_path = Path.cwd() / out_path
    state_dir = Path(args.state_dir) if args.state_dir else out_path.with_name(out_path.name + ".state")
    if not state_dir.is_absolute():
        state_dir = Path.cwd() / state_dir
    meta_out = Path(args.meta_out) if args.meta_out else None
    if meta_out is not None and not meta_out.is_absolute():
        meta_out = Path.cwd() / meta_out
    sys.path.insert(0, str(repo_root / "tools" / "evidence"))
    import receipt as receipt_v2

    try:
        git_state = receipt_v2.probe_git(repo_root)
    except receipt_v2.ReceiptError as error:
        print(f"test262-all-tiers: {error}", file=sys.stderr)
        return 1
    if git_state["dirty"]:
        print("test262-all-tiers: refusing to emit aux-engine/receipt/2 from a dirty git tree", file=sys.stderr)
        return 1
    started_at = receipt_v2.now_rfc3339_utc()
    try:
        result = run_orchestrator(
            tests_root=Path(args.tests_root),
            harness=Path(args.harness),
            runner=Path(args.runner),
            out_path=out_path,
            state_dir=state_dir,
            chunk_size=args.chunk_size,
            jobs=args.jobs,
            max_rss_mib=args.max_rss_mib,
            fresh=args.fresh,
            require_existing_state=args.resume,
            meta_out=meta_out,
        )
    except OrchestratorError as error:
        print(f"test262-all-tiers: {error}", file=sys.stderr)
        return 1
    ended_at = receipt_v2.now_rfc3339_utc()
    meta = result["meta"]
    correct = sum(int(meta["tiers"][tier]["accounting"]["correct"]) for tier in TIERS)
    wrong = sum(int(meta["tiers"][tier]["accounting"]["wrong"]) for tier in TIERS)
    not_compiled = sum(int(meta["tiers"][tier]["accounting"]["not_compiled"]) for tier in TIERS)
    errors = sum(int(meta["tiers"][tier]["harness_errors"]) for tier in TIERS)
    unrun = sum(
        int(meta["tiers"][tier]["accounting"]["not_run"])
        - int(meta["tiers"][tier]["harness_errors"])
        for tier in TIERS
    )
    total = sum(int(meta["tiers"][tier]["total"]) for tier in TIERS)
    scope = str(meta["denominator_scope"])
    selection_kind = "full" if scope == "full-corpus" else "subset"
    try:
        receipt_v2.write_receipt_for_file(
            out_path,
            gate="test262/full/all-tiers" if selection_kind == "full" else "test262/subset/all-tiers",
            repo_root=repo_root,
            binary_path=Path(args.runner),
            argv=[sys.argv[0], *(sys.argv[1:] if argv is None else argv)],
            started_at=started_at,
            ended_at=ended_at,
            corpus=receipt_v2.make_corpus(
                "test262",
                revision=_probe_corpus_revision(Path(args.tests_root)),
                digest=str(meta["tests_manifest_digest"]),
            ),
            selection=receipt_v2.make_selection(selection_kind, scope, total if selection_kind == "full" else None),
            counts=receipt_v2.make_counts(
                passed=correct,
                failed=wrong,
                error=errors,
                skip=not_compiled,
                unrun=unrun,
            ),
            process_model="subprocess-sharded",
            git_state=git_state,
        )
    except (receipt_v2.ReceiptError, OSError) as error:
        print(f"test262-all-tiers: {error}", file=sys.stderr)
        return 1
    print(
        f"test262-all-tiers: {meta['case_count']} cases, {meta['chunk_count']} chunks "
        f"({meta['denominator_scope']}), executed {result['executed_chunks']}, "
        f"resumed {result['resumed_chunks']} -> {out_path}",
        file=sys.stderr,
    )
    for tier in TIERS:
        row = meta["tiers"][tier]
        acc = row["accounting"]
        print(
            f"  {tier}: correct {acc['correct']}/{row['total']} "
            f"wrong {acc['wrong']} not_compiled {acc['not_compiled']} "
            f"not_run {acc['not_run']} native_entered {acc['native_entered']} "
            f"harness_errors {row['harness_errors']}",
            file=sys.stderr,
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
