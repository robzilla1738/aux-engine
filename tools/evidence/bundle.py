#!/usr/bin/env python3
"""Collect conformance evidence JSONs into one deterministic roadmap bundle.

Spec: Aux Engine SPEC §24 (Testing, Differential Oracles, and Fuzzing) requires
the WPT, Test262, html5lib-tests, and Wasm spec suites to run continuously and
to publish their conformance state. The roadmap in
`docs/ROADMAP-EXECUTION-GRAPH.md` §1 ("Integrated Implementation Evidence")
records those measurements as prose. This tool turns the evidence JSONs the
runners already write into one machine-readable bundle that a milestone review
can hash and diff.

Every input is classified from its own structure (never from its file name) and
reduced to the normalized pair `passed`/`total`, so the bundle does not depend
on a runner's private vocabulary:

* ``wast`` — `wast_runner` per-file summary JSON, or the campaign `.jsonl`
  stream of `{file, matched, total, failures, unimplemented, ...}` rows.
* ``html5lib`` — `html5lib_runner` report JSON (`totalRuns`/`matched`/...).
* ``wpt`` — `wpt_dom_runner` report JSON (`totals.subtests`/`totals.pass`/...),
  or the `wpt_ratchet_outcome_json` document `corpus_smoke wpt` writes
  (`{baseline, current, excluded_directories, regressions, violations,
  passed}`, where both snapshots are per-directory `passed`/`total` scores).
* ``test262`` — `test262_runner` parity-matrix JSON; the `tier0-interpreter`
  row is the reference measurement, since summing tiers would double-count
  every case once per JIT tier. The full summary's `case_count`,
  `divergent_cases`, and `tier0_failures` rows are cross-checked against the
  tier row and recorded in `detail`.

Determinism contract — two runs at the same commit over the same bytes produce
byte-identical output:

* no timestamps, host names, absolute paths, or environment values;
* inputs are sorted by id and the roadmap uses a fixed suite order;
* object keys are sorted and the document uses a fixed indent and newline;
* `bundle_sha256` hashes the canonical (compact, key-sorted) body without the
  digest field, so any consumer can re-derive it.

`--check` is the determinism gate for CI: it regenerates the bundle from the
same inputs and fails with the first differing line when the committed file
drifted, so a green `--check` attests to input bytes, commit, normalization,
and rendering all at once.

Usage (from the repository root):

    python3 tools/evidence/bundle.py \
        --input wast-final=evidence/wast-final.summary.json \
        --input html5lib-tree=evidence/html5lib-tree.json \
        --input wpt-dom=evidence/wpt-dom.json \
        --input wpt-ratchet=evidence/wpt-ratchet.json \
        --input test262=evidence/aux-test262-full.json \
        --out evidence/roadmap-bundle.json

    python3 tools/evidence/bundle.py ... --check evidence/roadmap-bundle.json

`--check` regenerates the bundle and fails when the committed file differs,
which is what makes the determinism claim enforceable in CI. Exit codes: 0 on
success, 1 on an input/validation failure, 2 on a usage error.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path

SCHEMA = 1
GENERATOR = "aux-engine/evidence-bundle"
# Version 2 adds the WPT ratchet outcome and the full Test262 summary counters;
# the bundle schema (field set/shape) is unchanged.
GENERATOR_VERSION = 2
DIGEST_FIELD = "bundle_sha256"

# Roadmap milestone order: the Wasm and HTML parsers report first in the
# roadmap, then the DOM/JS surface. This order is part of the output contract.
SUITE_ORDER = ("wast", "html5lib", "wpt", "test262")

# Tier 0 is the reference interpreter; the JIT tiers are equivalence evidence
# for the same case ids, so a roadmap row must pick exactly one tier.
PREFERRED_TEST262_TIER = "tier0-interpreter"

ID_PATTERN = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")
COMMIT_PATTERN = re.compile(r"^[0-9a-f]{40}$")


class BundleError(Exception):
    """An actionable input, validation, or I/O failure."""


@dataclass(frozen=True, slots=True)
class InputSpec:
    """A caller-supplied evidence input: a stable id plus its repository path."""

    id: str
    path: Path


@dataclass(frozen=True, slots=True)
class Metrics:
    """Suite-normalized counts; `detail` keeps the suite's own counters."""

    suite: str
    format: str
    passed: int
    total: int
    harness_errors: int | None
    detail: dict[str, int]


# ---------------------------------------------------------------------------
# JSON decoding and structural validation
# ---------------------------------------------------------------------------


def decode_json(text: str, where: str) -> dict[str, object]:
    """Decode one JSON document, requiring an object at the top level."""
    try:
        document = json.loads(text)
    except json.JSONDecodeError as error:
        raise BundleError(f"{where}: invalid JSON: {error.msg} (line {error.lineno})") from error
    return require_object(document, where)


def require_object(value: object, where: str) -> dict[str, object]:
    if not isinstance(value, dict):
        raise BundleError(f"{where}: expected a JSON object")
    return value


def require_list(value: object, where: str) -> list[object]:
    if not isinstance(value, list):
        raise BundleError(f"{where}: expected a JSON array")
    return value


def require_non_negative_int(value: object, where: str) -> int:
    # `bool` is an `int` subclass in Python; counting it as a number would let
    # a `true` masquerade as `1` in a conformance report.
    if isinstance(value, bool) or not isinstance(value, int):
        raise BundleError(f"{where}: expected a non-negative integer")
    if value < 0:
        raise BundleError(f"{where}: expected a non-negative integer, got {value}")
    return value


def require_list_field(document: dict[str, object], key: str, where: str) -> list[object]:
    if key not in document:
        raise BundleError(f"{where}: missing required field '{key}'")
    return require_list(document[key], f"{where}.{key}")


def require_count(document: dict[str, object], key: str, where: str) -> int:
    if key not in document:
        raise BundleError(f"{where}: missing required field '{key}'")
    return require_non_negative_int(document[key], f"{where}.{key}")


def require_bool(document: dict[str, object], key: str, where: str) -> bool:
    # `bool` is a subclass of `int`, so accept only a real JSON boolean here and
    # never let a `1`/`0` stand in for a claimed pass.
    if key not in document:
        raise BundleError(f"{where}: missing required field '{key}'")
    value = document[key]
    if not isinstance(value, bool):
        raise BundleError(f"{where}.{key}: expected a boolean")
    return value


def require_string(document: dict[str, object], key: str, where: str) -> str:
    if key not in document:
        raise BundleError(f"{where}: missing required field '{key}'")
    value = document[key]
    if not isinstance(value, str):
        raise BundleError(f"{where}.{key}: expected a string")
    return value


def require_object_field(document: dict[str, object], key: str, where: str) -> dict[str, object]:
    if key not in document:
        raise BundleError(f"{where}: missing required field '{key}'")
    return require_object(document[key], f"{where}.{key}")


def validate_pair(passed: int, total: int, where: str) -> None:
    if passed > total:
        raise BundleError(f"{where}: passed {passed} exceeds total {total}")


# ---------------------------------------------------------------------------
# Suite classification and normalization
# ---------------------------------------------------------------------------


def classify(document: dict[str, object]) -> str:
    """Identify the producing runner from the document's own shape."""
    if "tiers" in document and isinstance(document["tiers"], dict):
        return "test262"
    if is_ratchet_outcome(document):
        return "wpt-ratchet"
    totals = document.get("totals")
    if isinstance(totals, dict) and "subtests" in totals:
        return "wpt"
    if "totalRuns" in document and "matched" in document:
        return "html5lib"
    if "matched" in document and "total" in document and "failures" in document:
        return "wast"
    raise BundleError(
        "unrecognized evidence schema: expected wast, html5lib, wpt report, "
        "wpt ratchet, or test262 fields"
    )


def is_ratchet_outcome(document: dict[str, object]) -> bool:
    """True for the `wpt_ratchet_outcome_json` document `corpus_smoke wpt` writes."""
    snapshots = (document.get("baseline"), document.get("current"))
    scored = all(
        isinstance(snapshot, dict) and isinstance(snapshot.get("directories"), dict)
        for snapshot in snapshots
    )
    # `passed` is deliberately not part of the shape test: a document missing it
    # is still a ratchet outcome and must fail with a named missing field, not
    # "unrecognized schema".
    return scored and "regressions" in document and "violations" in document


def wast_summary_metrics(document: dict[str, object], where: str) -> Metrics:
    passed = require_count(document, "matched", where)
    total = require_count(document, "total", where)
    validate_pair(passed, total, where)
    return Metrics(
        suite="wast",
        format="summary",
        passed=passed,
        total=total,
        harness_errors=None,
        detail={
            "failures": require_count(document, "failures", where),
            "files": require_count(document, "files", where),
            "unimplemented": require_count(document, "unimplemented", where),
        },
    )


def wast_stream_metrics(rows: Sequence[dict[str, object]], where: str) -> Metrics:
    """Aggregate a campaign `.jsonl` stream of per-file WAST runs."""
    matched = 0
    total = 0
    failures = 0
    unimplemented = 0
    for index, row in enumerate(rows, 1):
        row_where = f"{where}:{index}"
        row_matched = require_count(row, "matched", row_where)
        row_total = require_count(row, "total", row_where)
        validate_pair(row_matched, row_total, row_where)
        matched += row_matched
        total += row_total
        failures += require_count(row, "failures", row_where)
        unimplemented += require_count(row, "unimplemented", row_where)
    return Metrics(
        suite="wast",
        format="jsonl",
        passed=matched,
        total=total,
        harness_errors=None,
        detail={"failures": failures, "files": len(rows), "unimplemented": unimplemented},
    )


def html5lib_metrics(document: dict[str, object], where: str) -> Metrics:
    passed = require_count(document, "matched", where)
    total = require_count(document, "totalRuns", where)
    validate_pair(passed, total, where)
    files = require_list_field(document, "files", where)
    return Metrics(
        suite="html5lib",
        format="report",
        passed=passed,
        total=total,
        harness_errors=require_count(document, "harnessErrors", where),
        detail={
            "diagnostics_ignored": require_count(document, "diagnosticsIgnored", where),
            "error_mismatches": require_count(document, "errorMismatches", where),
            "files": len(files),
            "token_mismatches": require_count(document, "tokenMismatches", where),
        },
    )


def wpt_metrics(document: dict[str, object], where: str) -> Metrics:
    totals = require_object_field(document, "totals", where)
    totals_where = f"{where}.totals"
    passed = require_count(totals, "pass", totals_where)
    total = require_count(totals, "subtests", totals_where)
    validate_pair(passed, total, totals_where)
    missing_apis = require_list_field(document, "missing_apis", where)
    return Metrics(
        suite="wpt",
        format="report",
        passed=passed,
        total=total,
        harness_errors=require_count(totals, "error", totals_where),
        detail={
            "fail": require_count(totals, "fail", totals_where),
            "files_selected": require_count(totals, "files_selected", totals_where),
            "missing_apis": len(missing_apis),
            "unsupported": require_count(totals, "unsupported", totals_where),
        },
    )


def snapshot_counts(snapshot: dict[str, object], where: str) -> tuple[int, int, int]:
    """Sum one ratchet snapshot's per-directory scores; return (passed, total, dirs)."""
    directories = require_object_field(snapshot, "directories", where)
    passed = 0
    total = 0
    for name in sorted(directories):
        row_where = f"{where}.directories.{name}"
        row = require_object(directories[name], row_where)
        row_passed = require_count(row, "passed", row_where)
        row_total = require_count(row, "total", row_where)
        validate_pair(row_passed, row_total, row_where)
        passed += row_passed
        total += row_total
    return passed, total, len(directories)


def ratchet_regression_count(document: dict[str, object], where: str) -> int:
    """Validate blocking regressions: each row must be a strict pass-count drop."""
    rows = require_list_field(document, "regressions", where)
    for index, value in enumerate(rows):
        row_where = f"{where}.regressions[{index}]"
        row = require_object(value, row_where)
        directory = require_string(row, "directory", row_where)
        baseline_passed = require_count(row, "baseline_passed", row_where)
        current_passed = require_count(row, "current_passed", row_where)
        if current_passed >= baseline_passed:
            raise BundleError(
                f"{row_where}: regression in '{directory}' has current {current_passed} "
                f">= baseline {baseline_passed}; a regression must be a strict drop"
            )
    return len(rows)


def ratchet_violation_count(document: dict[str, object], where: str) -> int:
    """Validate structural violations: every row carries kind/subject/detail strings."""
    rows = require_list_field(document, "violations", where)
    for index, value in enumerate(rows):
        row_where = f"{where}.violations[{index}]"
        row = require_object(value, row_where)
        for key in ("kind", "subject", "detail"):
            require_string(row, key, row_where)
    return len(rows)


def wpt_ratchet_metrics(document: dict[str, object], where: str) -> Metrics:
    """Normalize a WPT ratchet outcome: `current` is the measurement, `baseline` the mark."""
    baseline = require_object_field(document, "baseline", where)
    current = require_object_field(document, "current", where)
    baseline_passed, baseline_total, baseline_directories = snapshot_counts(
        baseline, f"{where}.baseline"
    )
    passed, total, directories = snapshot_counts(current, f"{where}.current")
    excluded = require_list_field(document, "excluded_directories", where)
    for index, entry in enumerate(excluded):
        if not isinstance(entry, str):
            raise BundleError(f"{where}.excluded_directories[{index}]: expected a string")
    regressions = ratchet_regression_count(document, where)
    violations = ratchet_violation_count(document, where)
    claimed = require_bool(document, "passed", where)
    ratchet_passed = regressions == 0 and violations == 0
    if claimed != ratchet_passed:
        raise BundleError(
            f"{where}.passed: ratchet claims passed={str(claimed).lower()} "
            f"with {regressions} regressions and {violations} violations"
        )
    return Metrics(
        suite="wpt",
        format="ratchet",
        passed=passed,
        total=total,
        harness_errors=violations,
        detail={
            "baseline_directories": baseline_directories,
            "baseline_passed": baseline_passed,
            "baseline_total": baseline_total,
            "directories": directories,
            "excluded_directories": len(excluded),
            "ratchet_passed": int(ratchet_passed),
            "regressions": regressions,
            "violations": violations,
        },
    )


def test262_metrics(document: dict[str, object], where: str) -> Metrics:
    tiers = require_object_field(document, "tiers", where)
    if not tiers:
        raise BundleError(f"{where}.tiers: no tier rows")
    labels = sorted(str(label) for label in tiers)
    tier = PREFERRED_TEST262_TIER if PREFERRED_TEST262_TIER in tiers else labels[0]
    row = require_object(tiers[tier], f"{where}.tiers.{tier}")
    passed = require_count(row, "passed", f"{where}.tiers.{tier}")
    total = require_count(row, "total", f"{where}.tiers.{tier}")
    validate_pair(passed, total, f"{where}.tiers.{tier}")
    detail = {"tiers": len(tiers)}
    # The full parity-matrix summary also records corpus size, cross-tier
    # divergence, and the actionable tier-0 failure list. Each is optional (a
    # tiers-only report stays valid) but cross-checked when present, so a
    # truncated report cannot shrink the roadmap silently.
    if "case_count" in document:
        cases = require_count(document, "case_count", where)
        if cases != total:
            raise BundleError(
                f"{where}.case_count: {cases} cases recorded but tier '{tier}' "
                f"reports {total} executions"
            )
        detail["cases"] = cases
    if "divergent_cases" in document:
        detail["divergent_cases"] = len(
            require_list_field(document, "divergent_cases", where)
        )
    if "tier0_failures" in document:
        failures = len(require_list_field(document, "tier0_failures", where))
        tier0 = tiers.get(PREFERRED_TEST262_TIER)
        if isinstance(tier0, dict):
            tier0_where = f"{where}.tiers.{PREFERRED_TEST262_TIER}"
            expected = require_count(tier0, "total", tier0_where) - require_count(
                tier0, "passed", tier0_where
            )
            if failures != expected:
                raise BundleError(
                    f"{where}.tier0_failures: {failures} rows recorded but "
                    f"{PREFERRED_TEST262_TIER} reports {expected} non-passing cells"
                )
        detail["tier0_failures"] = failures
    return Metrics(
        suite="test262",
        format="report",
        passed=passed,
        total=total,
        harness_errors=require_count(row, "harness_errors", f"{where}.tiers.{tier}"),
        detail=detail,
    )


def normalize(document: dict[str, object], where: str) -> Metrics:
    suite = classify(document)
    if suite == "test262":
        return test262_metrics(document, where)
    if suite == "wpt-ratchet":
        return wpt_ratchet_metrics(document, where)
    if suite == "wpt":
        return wpt_metrics(document, where)
    if suite == "html5lib":
        return html5lib_metrics(document, where)
    return wast_summary_metrics(document, where)


# ---------------------------------------------------------------------------
# Reading evidence inputs
# ---------------------------------------------------------------------------


def read_jsonl_rows(text: str, where: str) -> list[dict[str, object]]:
    rows: list[dict[str, object]] = []
    for line_number, line in enumerate(text.splitlines(), 1):
        if line.strip() == "":
            continue
        row_where = f"{where}:{line_number}"
        try:
            decoded = json.loads(line)
        except json.JSONDecodeError as error:
            raise BundleError(f"{row_where}: invalid JSON: {error.msg}") from error
        rows.append(require_object(decoded, row_where))
    if not rows:
        raise BundleError(f"{where}: stream contains no rows")
    return rows


def load_metrics(path: Path) -> Metrics:
    """Read one evidence file and reduce it to suite-normalized counts."""
    return metrics_from_bytes(path, evidence_bytes(path))


def metrics_from_bytes(path: Path, raw: bytes) -> Metrics:
    where = str(path)
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as error:
        raise BundleError(f"{where}: evidence file is not UTF-8") from error
    if path.suffix == ".jsonl":
        return wast_stream_metrics(read_jsonl_rows(text, where), where)
    return normalize(decode_json(text, where), where)


def evidence_bytes(path: Path) -> bytes:
    """Read the exact bytes whose digest the bundle records."""
    try:
        return path.read_bytes()
    except OSError as error:
        raise BundleError(
            f"{path}: cannot read evidence file: {error.strerror or error}"
        ) from error


def repository_path(path: Path, repo: Path) -> str:
    """Render a repository-relative POSIX path; refuse paths outside the repo."""
    if not path.is_relative_to(repo):
        raise BundleError(
            f"evidence input must live inside the repository root {repo}: {path}"
        )
    return path.relative_to(repo).as_posix()


# ---------------------------------------------------------------------------
# Bundle construction
# ---------------------------------------------------------------------------


def coverage_permille(passed: int, total: int) -> int:
    """Integer per-mille coverage: exact, portable across platforms."""
    return 0 if total == 0 else passed * 1000 // total


def status_of(passed: int, total: int) -> str:
    if total == 0:
        return "empty"
    if passed == total:
        return "complete"
    return "none" if passed == 0 else "partial"


def canonical_bytes(value: object) -> bytes:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode(
        "utf-8"
    )


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def build_bundle(repo: Path, commit: str, specs: Sequence[InputSpec]) -> dict[str, object]:
    """Build the finalized bundle (including its own digest) for `specs`."""
    check_specs(specs)
    ordered = sorted(specs, key=lambda spec: spec.id)
    inputs: list[dict[str, object]] = []
    roadmap: list[dict[str, object]] = []
    per_suite = {suite: 0 for suite in SUITE_ORDER}
    for spec in ordered:
        path = spec.path
        if not path.is_file():
            raise BundleError(f"{path}: evidence input does not exist or is not a file")
        raw = evidence_bytes(path)
        metrics = metrics_from_bytes(path, raw)
        relative = repository_path(path, repo)
        inputs.append(
            {
                "bytes": len(raw),
                "id": spec.id,
                "path": relative,
                "format": metrics.format,
                "sha256": sha256_hex(raw),
                "suite": metrics.suite,
            }
        )
        per_suite[metrics.suite] += 1
        roadmap.append(
            {
                "coverage_permille": coverage_permille(metrics.passed, metrics.total),
                "detail": metrics.detail,
                "format": metrics.format,
                "harness_errors": metrics.harness_errors,
                "id": spec.id,
                "passed": metrics.passed,
                "path": relative,
                "remaining": metrics.total - metrics.passed,
                "status": status_of(metrics.passed, metrics.total),
                "suite": metrics.suite,
                "total": metrics.total,
            }
        )
    suite_rank = {suite: index for index, suite in enumerate(SUITE_ORDER)}
    roadmap.sort(key=lambda row: (suite_rank[str(row["suite"])], str(row["id"])))
    body: dict[str, object] = {
        "commit": commit,
        "commit_short": commit[:12],
        "generator": GENERATOR,
        "generator_version": GENERATOR_VERSION,
        "inputs": inputs,
        "roadmap": roadmap,
        "schema": SCHEMA,
        "summary": {
            "inputs": len(inputs),
            "suites": {suite: per_suite[suite] for suite in SUITE_ORDER},
        },
    }
    return {**body, DIGEST_FIELD: sha256_hex(canonical_bytes(body))}


def render_bundle(bundle: dict[str, object]) -> str:
    return json.dumps(bundle, indent=2, sort_keys=True, ensure_ascii=False) + "\n"


# ---------------------------------------------------------------------------
# Command line
# ---------------------------------------------------------------------------


def parse_input_pair(value: str, base: Path) -> InputSpec:
    id_text, separator, path_text = value.partition("=")
    if separator == "" or id_text == "" or path_text == "":
        raise BundleError(f"--input expects ID=PATH, got '{value}'")
    if ID_PATTERN.fullmatch(id_text) is None:
        raise BundleError(f"--input id '{id_text}' must match {ID_PATTERN.pattern}")
    path = Path(path_text).expanduser()
    if not path.is_absolute():
        path = base / path
    return InputSpec(id=id_text, path=path.resolve())


def resolve_repo(explicit: str | None) -> Path:
    if explicit is not None:
        repo = Path(explicit).expanduser().resolve()
        if not repo.is_dir():
            raise BundleError(f"--repo {repo}: not a directory")
        return repo
    resolved = run_git(Path.cwd(), "rev-parse", "--show-toplevel")
    if resolved == "":
        raise BundleError("not inside a git repository; pass --repo")
    return Path(resolved).resolve()


def run_git(repo: Path, *args: str) -> str:
    try:
        completed = subprocess.run(
            ["git", "-C", str(repo), *args],
            check=False,
            capture_output=True,
            text=True,
        )
    except OSError as error:
        raise BundleError(f"cannot run git: {error.strerror or error}") from error
    if completed.returncode != 0:
        detail = completed.stderr.strip() or f"exit {completed.returncode}"
        raise BundleError(f"git {' '.join(args)} failed: {detail}")
    return completed.stdout.strip()


def resolve_commit(repo: Path, explicit: str | None) -> str:
    commit = explicit if explicit is not None else run_git(repo, "rev-parse", "HEAD")
    if COMMIT_PATTERN.fullmatch(commit) is None:
        raise BundleError(f"commit must be a full 40-character lowercase hex SHA, got '{commit}'")
    return commit


def check_specs(specs: Sequence[InputSpec]) -> None:
    seen_ids: set[str] = set()
    seen_paths: set[Path] = set()
    for spec in specs:
        if spec.id in seen_ids:
            raise BundleError(f"duplicate --input id '{spec.id}'")
        seen_ids.add(spec.id)
        if spec.path in seen_paths:
            raise BundleError(f"duplicate --input path {spec.path}")
        seen_paths.add(spec.path)


def first_difference(expected: str, actual: str) -> str:
    expected_lines = expected.splitlines()
    actual_lines = actual.splitlines()
    for index in range(max(len(expected_lines), len(actual_lines))):
        want = expected_lines[index] if index < len(expected_lines) else "<end of file>"
        got = actual_lines[index] if index < len(actual_lines) else "<end of file>"
        if want != got:
            return f"line {index + 1}: expected {want!r}, regenerated {got!r}"
    return "content differs only in trailing newlines"


def parse_args(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        prog="evidence-bundle",
        description="Collect conformance evidence JSONs into one deterministic roadmap bundle.",
    )
    parser.add_argument(
        "--input",
        action="append",
        default=[],
        metavar="ID=PATH",
        help="evidence file to include (repeatable; ID is stable across runs)",
    )
    parser.add_argument("--repo", default=None, help="repository root (default: git toplevel)")
    parser.add_argument("--commit", default=None, help="commit SHA to record (default: git HEAD)")
    destination = parser.add_mutually_exclusive_group(required=True)
    destination.add_argument("--out", default=None, help="write the bundle JSON here")
    destination.add_argument(
        "--check",
        default=None,
        help="regenerate and compare byte-for-byte with this bundle instead of writing",
    )
    return parser.parse_args(argv)


def run(args: argparse.Namespace) -> int:
    if not args.input:
        raise BundleError("at least one --input ID=PATH is required")
    repo = resolve_repo(args.repo)
    specs = [parse_input_pair(value, base=repo) for value in args.input]
    commit = resolve_commit(repo, args.commit)
    bundle = build_bundle(repo, commit, specs)
    rendered = render_bundle(bundle)
    if args.check is not None:
        check_path = Path(args.check).expanduser().resolve()
        try:
            existing = check_path.read_text(encoding="utf-8")
        except OSError as error:
            raise BundleError(
                f"{check_path}: cannot read bundle: {error.strerror or error}"
            ) from error
        if existing != rendered:
            raise BundleError(
                f"bundle differs from {check_path}: {first_difference(existing, rendered)}"
            )
        print(f"evidence-bundle: {check_path} is up to date")
        return 0
    out = Path(args.out).expanduser().resolve()
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(rendered, encoding="utf-8")
    print(
        f"evidence-bundle: {len(specs)} inputs, "
        f"commit {commit[:12]}, {DIGEST_FIELD} {bundle[DIGEST_FIELD]} -> {out}"
    )
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    try:
        return run(args)
    except BundleError as error:
        print(f"evidence-bundle: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
