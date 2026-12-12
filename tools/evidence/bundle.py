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
* ``reftest`` — the render reftest receipt `aux-engine-wpt-reftest/1`:

      {"schema": "aux-engine-wpt-reftest/1",
       "tests": [{"name": "...", "status": "pass|fail|skip|error",
                  "threshold": 1, "max_channel_delta": 0,
                  "artifact_hashes": {"actual": "<sha256>", "expected": "..."},
                  "artifacts": {"actual": {"path": "artifacts/a.png"}}}]}

  A per-test `artifact_hashes` map (role -> lowercase SHA-256) is the receipt;
  an optional `artifacts` map/list adds repository-relative paths so
  `--bundle-dir` can copy and re-hash the PNG/JSON artifacts themselves. The
  `reftest` suite is deliberately separate from `wpt`: a reftest measures
  rendered pixels while a DOM report measures scripted subtests, and their
  denominators are never summed.

Determinism contract — two runs at the same commit over the same bytes produce
byte-identical output:

* no timestamps, host names, absolute paths, or environment values;
* inputs are sorted by id and the roadmap uses a fixed suite order;
* object keys are sorted and the document uses a fixed indent and newline;
* `bundle_sha256` hashes the canonical (compact, key-sorted) body without the
  digest field, so any consumer can re-derive it.

Hashing contract:

* every input file is hashed in `inputs[].sha256`; `inputs_sha256` is the
  SHA-256 of the canonical input table and `artifacts_sha256` the SHA-256 of
  the canonical artifact-receipt table;
* `--out` writes a sidecar `<bundle>.manifest.json` (override with
  `--manifest PATH`) that hashes the generated bundle file itself
  (`bundle.sha256`) plus every input and referenced artifact. A file cannot
  carry its own digest, so the bundle-file digest lives beside it;
* `--bundle-dir DIR` writes `DIR/bundle.json` + `DIR/manifest.json` and copies
  every input and every referenced reftest artifact under `inputs/` and
  `artifacts/` with content hashes in the manifest.

`--check` is the determinism gate for CI: it regenerates the bundle from the
same inputs and fails when the committed file drifted. When the committed
bundle parses, the failure names the input whose `sha256`, size, path, suite,
or format drifted before falling back to the first differing line. Checking a
bundle directory additionally re-hashes every copied input and artifact and
rejects missing or extra managed files. A green `--check` therefore attests to
input bytes, artifact receipts, commit, normalization, rendering, and the
manifest all at once.

Usage (from the repository root):

    python3 tools/evidence/bundle.py \
        --input wast-final=evidence/wast-final.summary.json \
        --input html5lib-tree=evidence/html5lib-tree.json \
        --input wpt-dom=evidence/wpt-dom.json \
        --input wpt-ratchet=evidence/wpt-ratchet.json \
        --input test262=evidence/aux-test262-full.json \
        --input reftest=evidence/wpt-reftest.json \
        --out evidence/roadmap-bundle.json

    python3 tools/evidence/bundle.py ...same inputs... \
        --bundle-dir evidence/bundle-2026-12-09
    python3 tools/evidence/bundle.py ...same inputs... \
        --check evidence/bundle-2026-12-09

Exit codes: 0 on success, 1 on an input/validation failure, 2 on a usage error.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import shutil
import subprocess
import sys
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path, PurePosixPath

SCHEMA = 1
GENERATOR = "aux-engine/evidence-bundle"
# Version 3 adds the render-reftest receipts, aggregate input/artifact digests,
# and the sidecar manifest / bundle-directory mode. Existing fields are
# unchanged, so a version-2 consumer still reads a version-3 bundle.
GENERATOR_VERSION = 3
DIGEST_FIELD = "bundle_sha256"
MANIFEST_DIGEST_FIELD = "manifest_sha256"

# Roadmap milestone order: the Wasm and HTML parsers report first in the
# roadmap, then the DOM/JS surface, then rendered-pixel reftests. This order is
# part of the output contract. `reftest` is a distinct suite so no consumer can
# sum pixel-reftest counts with WPT DOM subtest counts.
SUITE_ORDER = ("wast", "html5lib", "wpt", "test262", "reftest")

# Tier 0 is the reference interpreter; the JIT tiers are equivalence evidence
# for the same case ids, so a roadmap row must pick exactly one tier.
PREFERRED_TEST262_TIER = "tier0-interpreter"

REFTEST_SCHEMA = "aux-engine-wpt-reftest/1"
REFTEST_SUITE = "reftest"
REFTEST_FORMAT = "wpt-reftest"
REFTEST_STATUSES = ("pass", "fail", "skip", "error")
RENDER_ROLES = ("actual", "expected")
PIXEL_COUNTS = tuple(f"{role}_non_background_pixels" for role in RENDER_ROLES)
SIDE_COUNTS = ("script_errors", "unsupported_svg_elements", "scripts_executed")
# Runners spell verdicts differently; normalize the common participles and
# case variants instead of rejecting an otherwise valid pixel receipt.
REFTEST_STATUS_ALIASES = {
    "pass": "pass",
    "passed": "pass",
    "fail": "fail",
    "failed": "fail",
    "skip": "skip",
    "skipped": "skip",
    "error": "error",
    "errored": "error",
}

ID_PATTERN = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")
COMMIT_PATTERN = re.compile(r"^[0-9a-f]{40}$")
SHA256_PATTERN = re.compile(r"^[0-9a-f]{64}$")
SUFFIX_PATTERN = re.compile(r"^\.[A-Za-z0-9._-]+$")

# The only entries `--bundle-dir` owns and may clear between runs.
MANAGED_BUNDLE_ENTRIES = frozenset({"bundle.json", "manifest.json", "inputs", "artifacts"})


class BundleError(Exception):
    """An actionable input, validation, or I/O failure."""


@dataclass(frozen=True, slots=True)
class InputSpec:
    """A caller-supplied evidence input: a stable id plus its repository path."""

    id: str
    path: Path


@dataclass(frozen=True, slots=True)
class ArtifactRef:
    """One per-test artifact receipt: a role, its digest, and an optional path."""

    test: str
    role: str
    sha256: str
    path: str | None


@dataclass(frozen=True, slots=True)
class Metrics:
    """Suite-normalized counts; `detail` keeps the suite's own counters."""

    suite: str
    format: str
    passed: int
    total: int
    harness_errors: int | None
    detail: dict[str, int]
    artifacts: tuple[ArtifactRef, ...] = ()


@dataclass(frozen=True, slots=True)
class InputRecord:
    """A resolved input receipt used to build the manifest."""

    id: str
    path: str
    suite: str
    format: str
    bytes: int
    sha256: str


@dataclass(frozen=True, slots=True)
class ArtifactRecord:
    """A resolved artifact receipt used to build the manifest."""

    test: str
    role: str
    sha256: str
    path: str | None
    bytes: int | None


@dataclass(frozen=True, slots=True)
class Collection:
    """One bundle plus the receipts the manifest needs."""

    bundle: dict[str, object]
    inputs: tuple[InputRecord, ...]
    artifacts: tuple[ArtifactRecord, ...]
    reftests: int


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


def require_sha256(value: object, where: str) -> str:
    if not isinstance(value, str) or SHA256_PATTERN.fullmatch(value) is None:
        raise BundleError(f"{where}: expected a lowercase SHA-256 hex digest")
    return value


def validate_pair(passed: int, total: int, where: str) -> None:
    if passed > total:
        raise BundleError(f"{where}: passed {passed} exceeds total {total}")


# ---------------------------------------------------------------------------
# Suite classification and normalization
# ---------------------------------------------------------------------------


def classify(document: dict[str, object]) -> str:
    """Identify the producing runner from the document's own shape."""
    for key in ("schema", "format"):
        value = document.get(key)
        if isinstance(value, str) and value.startswith("aux-engine-wpt-reftest/"):
            if value != REFTEST_SCHEMA:
                raise BundleError(
                    f"unsupported reftest schema '{value}' in field '{key}' "
                    f"(this tool accepts '{REFTEST_SCHEMA}')"
                )
            return "reftest"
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
        "wpt ratchet, test262, or reftest fields"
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


def validate_artifact_role(role: object, where: str) -> str:
    if not isinstance(role, str) or ID_PATTERN.fullmatch(role) is None:
        raise BundleError(f"{where}: artifact role must match {ID_PATTERN.pattern}")
    return role


def validate_artifact_path(value: object, where: str) -> str:
    """Require a portable repository-relative POSIX path with no traversal."""
    if not isinstance(value, str) or value == "":
        raise BundleError(f"{where}: expected a repository-relative artifact path")
    if value.startswith("/") or "\\" in value:
        raise BundleError(f"{where}: artifact path must be a relative POSIX path: '{value}'")
    parts = value.split("/")
    if any(part in ("", ".", "..") for part in parts):
        raise BundleError(f"{where}: artifact path may not contain empty, '.' or '..': '{value}'")
    return value


def reftest_delta(row: dict[str, object], where: str) -> int | None:
    """Read the measured channel delta, accepting the `delta` alias once."""
    values: list[tuple[str, int]] = []
    for key in ("max_channel_delta", "delta"):
        if key in row:
            values.append((key, require_non_negative_int(row[key], f"{where}.{key}")))
    if not values:
        return None
    if len(values) == 2 and values[0][1] != values[1][1]:
        raise BundleError(
            f"{where}: max_channel_delta {values[0][1]} and delta {values[1][1]} disagree"
        )
    return values[0][1]


def add_artifact_hash(
    hashes: dict[str, str], role: str, digest: str, where: str
) -> None:
    previous = hashes.get(role)
    if previous is not None and previous != digest:
        raise BundleError(
            f"{where}: artifact '{role}' carries two different hashes "
            f"({previous} and {digest})"
        )
    hashes[role] = digest


def add_artifact_path(paths: dict[str, str], role: str, path: str, where: str) -> None:
    previous = paths.get(role)
    if previous is not None and previous != path:
        raise BundleError(
            f"{where}: artifact '{role}' carries two different paths "
            f"('{previous}' and '{path}')"
        )
    paths[role] = path


def reftest_artifact_entries(value: object, where: str) -> list[tuple[str, object]]:
    if isinstance(value, dict):
        return [(str(role), entry) for role, entry in value.items()]
    if isinstance(value, list):
        entries: list[tuple[str, object]] = []
        for index, item in enumerate(value):
            row_where = f"{where}[{index}]"
            entry = require_object(item, row_where)
            key = "role" if "role" in entry else "name"
            entries.append((require_string(entry, key, row_where), entry))
        return entries
    raise BundleError(f"{where}: expected an object or an array of artifact entries")


def absorb_artifact_entry(
    entry: object,
    role: str,
    hashes: dict[str, str],
    paths: dict[str, str],
    where: str,
) -> None:
    """Accept a bare digest or a `{sha256, path}` object for one artifact."""
    if isinstance(entry, str):
        add_artifact_hash(hashes, role, require_sha256(entry, f"{where}.{role}"), where)
        return
    artifact = require_object(entry, f"{where}.{role}")
    if "sha256" not in artifact and "path" not in artifact:
        raise BundleError(f"{where}.{role}: expected a sha256 digest or a path")
    if "sha256" in artifact:
        add_artifact_hash(
            hashes,
            role,
            require_sha256(artifact["sha256"], f"{where}.{role}.sha256"),
            where,
        )
    if "path" in artifact:
        add_artifact_path(
            paths,
            role,
            validate_artifact_path(artifact["path"], f"{where}.{role}.path"),
            where,
        )


def reftest_artifact_refs(
    row: dict[str, object], where: str
) -> list[tuple[str, str, str | None]]:
    """Return (role, sha256, optional path) receipts for one reftest row."""
    hashes: dict[str, str] = {}
    paths: dict[str, str] = {}
    for key in ("artifact_hashes", "artifacts"):
        if key not in row:
            continue
        if key == "artifact_hashes":
            entries = list(
                require_object(row[key], f"{where}.artifact_hashes").items()
            )
        else:
            entries = reftest_artifact_entries(row[key], f"{where}.artifacts")
        for role, entry in entries:
            role = validate_artifact_role(role, f"{where}.{key}")
            absorb_artifact_entry(entry, role, hashes, paths, f"{where}.{key}")
    for role in sorted(paths):
        if role not in hashes:
            raise BundleError(
                f"{where}.artifacts.{role}: a copied artifact needs a sha256 receipt"
            )
    return [(role, hashes[role], paths.get(role)) for role in sorted(hashes)]


def reftest_viewport(document: dict[str, object], where: str) -> tuple[int, int]:
    viewport = require_object_field(document, "viewport", where)
    width = require_count(viewport, "width", where)
    height = require_count(viewport, "height", where)
    if not width or not height:
        raise BundleError(f"{where}: empty viewport")
    return width, height


def reftest_side_counts(
    row: dict[str, object], where: str, status: str, rendered: set[str],
    viewport: tuple[int, int], *, required: bool,
) -> dict[str, int]:
    """Validate measured sides, including partial renders on error rows.

    Older receipts may lack either diagnostic group. A measured comparison
    always needs pixel counts from both sides, even for an exact match.
    """
    width, height = viewport
    comparison = status in ("pass", "fail")
    measured = any(field in row for field in PIXEL_COUNTS)
    counts = {}
    for role, count_key in zip(RENDER_ROLES, PIXEL_COUNTS, strict=True):
        fields = [f"{role}_{metric}" for metric in SIDE_COUNTS]
        diagnostics = any(field in row for field in fields)
        size_key = f"{role}_size"
        if not (comparison or role in rendered or size_key in row or diagnostics or count_key in row):
            continue
        if diagnostics or required:
            for field in fields:
                counts[field] = require_count(row, field, where)
        if not (measured or required or size_key in row):
            continue
        size = require_string(row, size_key, where)
        match = re.fullmatch(r"([0-9]+)x([0-9]+)", size)
        if not match or int(match[1]) < width or int(match[2]) < height:
            raise BundleError(f"{where}: canvas does not cover viewport")
        if measured or required:
            count = require_count(row, count_key, where)
            if count > int(match[1]) * int(match[2]):
                raise BundleError(f"{where}: {role} non-background count exceeds canvas")
            counts[count_key] = count
    if measured and comparison and row["actual_size"] == row["expected_size"]:
        actual, expected = (counts[field] for field in PIXEL_COUNTS)
        pixels = require_count(row, "differing_pixels", where)
        if not abs(actual - expected) <= pixels <= actual + expected:
            raise BundleError(f"{where}: differing pixels contradict non-background counts")
    return counts


def reftest_metrics(
    document: dict[str, object], where: str, *, require_side_counts: bool = False,
) -> Metrics:
    """Normalize a render reftest receipt: pixel statuses, never WPT subtests."""
    rows = require_list_field(document, "tests", where)
    if not rows:
        raise BundleError(f"{where}.tests: no test rows")
    viewport = reftest_viewport(document, where) if "viewport" in document or require_side_counts else (1, 1)
    counts = {status: 0 for status in REFTEST_STATUSES}
    diagnostics: dict[str, int] = {}
    measured_passes = 0
    both_blank_passes = 0
    artifacts: list[ArtifactRef] = []
    seen_names: set[str] = set()
    max_delta = 0
    threshold_violations = 0
    for index, value in enumerate(rows):
        row_where = f"{where}.tests[{index}]"
        row = require_object(value, row_where)
        name = require_string(row, "name", row_where)
        if name == "":
            raise BundleError(f"{row_where}.name: expected a non-empty test name")
        if name in seen_names:
            raise BundleError(f"{row_where}.name: duplicate test name '{name}'")
        seen_names.add(name)
        claimed_status = require_string(row, "status", row_where)
        status = REFTEST_STATUS_ALIASES.get(claimed_status.lower())
        if status is None:
            raise BundleError(
                f"{row_where}.status: expected one of {', '.join(REFTEST_STATUSES)}, "
                f"got '{claimed_status}'"
            )
        # A rendered comparison needs a declared tolerance. Skipped and
        # errored rows have no pixel comparison, so they may omit it.
        if status in ("pass", "fail"):
            threshold = require_count(row, "threshold", row_where)
        elif "threshold" in row:
            threshold = require_count(row, "threshold", row_where)
        else:
            threshold = 0
        delta = reftest_delta(row, row_where)
        refs = reftest_artifact_refs(row, row_where)
        if status in ("pass", "fail") and not refs:
            raise BundleError(
                f"{row_where}.artifact_hashes: status '{status}' requires at least "
                "one artifact hash receipt"
            )
        if status == "pass" and delta is not None and delta > threshold:
            raise BundleError(
                f"{row_where}: status 'pass' contradicts max_channel_delta {delta} "
                f"> threshold {threshold}"
            )
        if delta is not None:
            max_delta = max(max_delta, delta)
            if delta > threshold:
                threshold_violations += 1
        side_counts = reftest_side_counts(
            row, row_where, status, {role for role, _, _ in refs},
            viewport, required=require_side_counts,
        )
        for field, count in side_counts.items():
            diagnostics[field] = diagnostics.get(field, 0) + count
        if status == "pass" and all(field in side_counts for field in PIXEL_COUNTS):
            measured_passes += 1
            if not any(side_counts[field] for field in PIXEL_COUNTS):
                both_blank_passes += 1
        counts[status] += 1
        for role, digest, path in refs:
            artifacts.append(
                ArtifactRef(test=name, role=role, sha256=digest, path=path)
            )
    for key, expected in (
        ("passed", counts["pass"]),
        ("failed", counts["fail"]),
        ("errors", counts["error"]),
        ("skipped", counts["skip"]),
    ):
        if key in document:
            claimed = require_count(document, key, where)
            if claimed != expected:
                raise BundleError(
                    f"{where}.{key}: claims {claimed} rows but the tests array has "
                    f"{expected}"
                )
    if "total" in document:
        claimed = require_count(document, "total", where)
        if claimed != len(rows):
            raise BundleError(
                f"{where}.total: claims {claimed} tests but the tests array has "
                f"{len(rows)} rows"
            )
    if any(field in diagnostics for field in PIXEL_COUNTS):
        diagnostics.update(
            measured_passes=measured_passes,
            unmeasured_passes=counts["pass"] - measured_passes,
            both_blank_passes=both_blank_passes,
        )
    executed = counts["pass"] + counts["fail"] + counts["error"]
    artifacts.sort(key=lambda ref: (ref.test, ref.role, ref.sha256, ref.path or ""))
    return Metrics(
        suite=REFTEST_SUITE,
        format=REFTEST_FORMAT,
        passed=counts["pass"],
        total=executed,
        harness_errors=counts["error"],
        detail={
            "artifacts": len(artifacts),
            "errors": counts["error"],
            "failed": counts["fail"],
            "max_channel_delta": max_delta,
            "skipped": counts["skip"],
            "tests": len(rows),
            "threshold_violations": threshold_violations,
            **diagnostics,
        },
        artifacts=tuple(artifacts),
    )


def normalize(document: dict[str, object], where: str) -> Metrics:
    suite = classify(document)
    if suite == "reftest":
        return reftest_metrics(document, where)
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


def resolve_artifacts(
    repo: Path,
    input_path: Path,
    metrics: Metrics,
) -> list[ArtifactRecord]:
    """Resolve, hash, and contain every artifact a reftest row references."""
    records: list[ArtifactRecord] = []
    for ref in metrics.artifacts:
        if ref.path is None:
            records.append(
                ArtifactRecord(
                    test=ref.test,
                    role=ref.role,
                    sha256=ref.sha256,
                    path=None,
                    bytes=None,
                )
            )
            continue
        # Accept paths relative to the receipt (the natural layout) and paths
        # relative to the repository root (what a runner printing cwd-relative
        # paths emits). The receipt-relative candidate wins when both exist.
        candidates = (
            (input_path.parent / PurePosixPath(ref.path)).resolve(),
            (repo / PurePosixPath(ref.path)).resolve(),
        )
        source = next((candidate for candidate in candidates if candidate.is_file()), None)
        if source is None:
            raise BundleError(
                f"{input_path}: artifact '{ref.role}' for test '{ref.test}' does "
                f"not exist or is not a file: {ref.path}"
            )
        if not source.is_relative_to(repo):
            raise BundleError(
                f"{input_path}: artifact '{ref.role}' for test '{ref.test}' escapes "
                f"the repository root: {ref.path}"
            )
        raw = evidence_bytes(source)
        actual = sha256_hex(raw)
        if actual != ref.sha256:
            raise BundleError(
                f"{input_path}: artifact '{ref.role}' for test '{ref.test}' has "
                f"sha256 {actual} but the receipt declares {ref.sha256}"
            )
        records.append(
            ArtifactRecord(
                test=ref.test,
                role=ref.role,
                sha256=ref.sha256,
                path=source.relative_to(repo).as_posix(),
                bytes=len(raw),
            )
        )
    return records


def collect_evidence(repo: Path, commit: str, specs: Sequence[InputSpec]) -> Collection:
    """Build the bundle and the receipts the manifest needs."""
    check_specs(specs)
    ordered = sorted(specs, key=lambda spec: spec.id)
    inputs: list[dict[str, object]] = []
    input_records: list[InputRecord] = []
    roadmap: list[dict[str, object]] = []
    artifact_records: list[ArtifactRecord] = []
    per_suite = {suite: 0 for suite in SUITE_ORDER}
    reftests = 0
    for spec in ordered:
        path = spec.path
        if not path.is_file():
            raise BundleError(f"{path}: evidence input does not exist or is not a file")
        raw = evidence_bytes(path)
        metrics = metrics_from_bytes(path, raw)
        relative = repository_path(path, repo)
        digest = sha256_hex(raw)
        inputs.append(
            {
                "bytes": len(raw),
                "id": spec.id,
                "path": relative,
                "format": metrics.format,
                "sha256": digest,
                "suite": metrics.suite,
            }
        )
        input_records.append(
            InputRecord(
                id=spec.id,
                path=relative,
                suite=metrics.suite,
                format=metrics.format,
                bytes=len(raw),
                sha256=digest,
            )
        )
        per_suite[metrics.suite] += 1
        if metrics.suite == REFTEST_SUITE:
            reftests += 1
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
        artifact_records.extend(resolve_artifacts(repo, path, metrics))
    artifact_records.sort(
        key=lambda record: (
            record.test,
            record.role,
            record.sha256,
            record.path or "",
        )
    )
    suite_rank = {suite: index for index, suite in enumerate(SUITE_ORDER)}
    roadmap.sort(key=lambda row: (suite_rank[str(row["suite"])], str(row["id"])))
    artifact_rows = [
        {
            "path": record.path,
            "role": record.role,
            "sha256": record.sha256,
            "test": record.test,
        }
        for record in artifact_records
    ]
    body: dict[str, object] = {
        "commit": commit,
        "commit_short": commit[:12],
        "generator": GENERATOR,
        "generator_version": GENERATOR_VERSION,
        "inputs": inputs,
        "inputs_sha256": sha256_hex(canonical_bytes(inputs)),
        "artifacts_sha256": sha256_hex(canonical_bytes(artifact_rows)),
        "roadmap": roadmap,
        "schema": SCHEMA,
        "summary": {
            "artifacts": len(artifact_records),
            "inputs": len(inputs),
            "reftests": reftests,
            "suites": {suite: per_suite[suite] for suite in SUITE_ORDER},
        },
    }
    bundle = {**body, DIGEST_FIELD: sha256_hex(canonical_bytes(body))}
    return Collection(
        bundle=bundle,
        inputs=tuple(input_records),
        artifacts=tuple(artifact_records),
        reftests=reftests,
    )


def build_bundle(repo: Path, commit: str, specs: Sequence[InputSpec]) -> dict[str, object]:
    """Build the finalized bundle (including its own digest) for `specs`."""
    return collect_evidence(repo, commit, specs).bundle


def render_bundle(bundle: dict[str, object]) -> str:
    return json.dumps(bundle, indent=2, sort_keys=True, ensure_ascii=False) + "\n"


# ---------------------------------------------------------------------------
# Manifest construction
# ---------------------------------------------------------------------------


def safe_suffix(path: str) -> str:
    """Preserve a portable file suffix, or drop anything surprising."""
    suffix = PurePosixPath(path).suffix
    return suffix if SUFFIX_PATTERN.fullmatch(suffix) else ""


def input_copy_path(record: InputRecord) -> str:
    # The id is unique, so the copy name is collision-free even when two input
    # paths share a suffix; the manifest records the original path and digest.
    return f"inputs/{record.id}"


def artifact_copy_path(record: ArtifactRecord) -> str:
    return f"artifacts/{record.sha256}{safe_suffix(record.path or '')}"


def build_manifest(
    collection: Collection,
    bundle_name: str,
    bundle_bytes: bytes,
    *,
    copies: bool,
) -> dict[str, object]:
    """Build the sidecar receipt that hashes the bundle file and its sources."""
    inputs: list[dict[str, object]] = []
    for record in collection.inputs:
        row: dict[str, object] = {
            "bytes": record.bytes,
            "format": record.format,
            "id": record.id,
            "path": record.path,
            "sha256": record.sha256,
            "suite": record.suite,
        }
        if copies:
            row["copy"] = input_copy_path(record)
        inputs.append(row)
    artifacts: list[dict[str, object]] = []
    for artifact in collection.artifacts:
        row = {
            "bytes": artifact.bytes,
            "copy": artifact_copy_path(artifact) if copies and artifact.path else None,
            "path": artifact.path,
            "role": artifact.role,
            "sha256": artifact.sha256,
            "test": artifact.test,
        }
        artifacts.append(row)
    artifact_copies = {
        str(row["copy"]) for row in artifacts if row.get("copy") is not None
    }
    body: dict[str, object] = {
        "artifacts": artifacts,
        "bundle": {
            "bytes": len(bundle_bytes),
            "path": bundle_name,
            "sha256": sha256_hex(bundle_bytes),
        },
        "commit": collection.bundle["commit"],
        "commit_short": collection.bundle["commit_short"],
        "generator": GENERATOR,
        "generator_version": GENERATOR_VERSION,
        "inputs": inputs,
        "schema": SCHEMA,
        "summary": {
            "artifact_files": len(artifact_copies),
            "artifacts": len(artifacts),
            "inputs": len(inputs),
            "reftests": collection.reftests,
        },
    }
    return {**body, MANIFEST_DIGEST_FIELD: sha256_hex(canonical_bytes(body))}


def render_manifest(manifest: dict[str, object]) -> str:
    return json.dumps(manifest, indent=2, sort_keys=True, ensure_ascii=False) + "\n"


def manifest_path_for_bundle(path: Path) -> Path:
    """The default sidecar name used beside `--out PATH`."""
    return path.with_suffix(".manifest.json")


# ---------------------------------------------------------------------------
# Bundle / manifest writing and checking
# ---------------------------------------------------------------------------


def write_bytes(path: Path, raw: bytes) -> None:
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(raw)
    except OSError as error:
        raise BundleError(f"{path}: cannot write: {error.strerror or error}") from error


def parse_optional_object(text: str) -> dict[str, object] | None:
    try:
        document = json.loads(text)
    except json.JSONDecodeError:
        return None
    return document if isinstance(document, dict) else None


def input_drift_messages(
    existing: dict[str, object] | None, expected: dict[str, object]
) -> list[str]:
    """Name the inputs whose receipt differs from the regenerated bundle."""
    if existing is None:
        return []
    messages: list[str] = []
    old_commit = existing.get("commit")
    new_commit = expected.get("commit")
    if old_commit != new_commit:
        messages.append(f"commit drifted: {old_commit} -> {new_commit}")
    old_rows = existing.get("inputs")
    new_rows = expected.get("inputs")
    if not isinstance(old_rows, list) or not isinstance(new_rows, list):
        return messages
    old = {
        str(row["id"]): row
        for row in old_rows
        if isinstance(row, dict) and "id" in row
    }
    new = {
        str(row["id"]): row
        for row in new_rows
        if isinstance(row, dict) and "id" in row
    }
    for input_id in sorted(set(old) | set(new)):
        if input_id not in old:
            messages.append(f"input '{input_id}' was not part of the committed bundle")
            continue
        if input_id not in new:
            messages.append(f"input '{input_id}' is no longer provided")
            continue
        before = old[input_id]
        after = new[input_id]
        for key in ("sha256", "bytes", "path", "suite", "format"):
            if before.get(key) == after.get(key):
                continue
            if key == "sha256":
                messages.append(
                    f"input '{input_id}' drifted: sha256 {before.get(key)} -> "
                    f"{after.get(key)} ({after.get('path')})"
                )
            else:
                messages.append(
                    f"input '{input_id}' drifted: {key} {before.get(key)!r} -> "
                    f"{after.get(key)!r}"
                )
            break
    old_digest = existing.get("inputs_sha256")
    new_digest = expected.get("inputs_sha256")
    if not messages and old_digest != new_digest:
        messages.append(f"inputs_sha256 drifted: {old_digest} -> {new_digest}")
    return messages


def compare_bundle_text(
    path: Path, existing: str, expected: str, expected_document: dict[str, object]
) -> None:
    if existing == expected:
        return
    drift = input_drift_messages(parse_optional_object(existing), expected_document)
    details = [*drift, first_difference(existing, expected)]
    raise BundleError(f"bundle differs from {path}: {'; '.join(details)}")


def verify_manifest(path: Path, expected_manifest: dict[str, object]) -> None:
    try:
        existing = path.read_text(encoding="utf-8")
    except OSError as error:
        raise BundleError(
            f"{path}: cannot read manifest: {error.strerror or error}"
        ) from error
    expected = render_manifest(expected_manifest)
    if existing != expected:
        raise BundleError(f"manifest differs from {path}: {first_difference(existing, expected)}")


def managed_files(directory: Path) -> set[str]:
    found: set[str] = set()
    for name in ("inputs", "artifacts"):
        root = directory / name
        if not root.is_dir():
            continue
        for path in sorted(root.rglob("*")):
            if path.is_file():
                found.add(path.relative_to(directory).as_posix())
    return found


def verify_copied_files(directory: Path, manifest: dict[str, object]) -> None:
    """Re-hash every copied input/artifact and reject missing or extra files."""
    expected: dict[str, tuple[str, int]] = {}
    for row in require_list(manifest.get("inputs"), "manifest.inputs"):
        entry = require_object(row, "manifest.inputs")
        copy = entry.get("copy")
        if isinstance(copy, str):
            expected[copy] = (
                require_sha256(entry.get("sha256"), f"manifest.inputs.{copy}.sha256"),
                require_non_negative_int(entry.get("bytes"), f"manifest.inputs.{copy}.bytes"),
            )
    for row in require_list(manifest.get("artifacts"), "manifest.artifacts"):
        entry = require_object(row, "manifest.artifacts")
        copy = entry.get("copy")
        if not isinstance(copy, str):
            continue
        size = entry.get("bytes")
        if not isinstance(size, int) or isinstance(size, bool):
            raise BundleError(f"manifest.artifacts.{copy}.bytes: expected an integer")
        expected[copy] = (
            require_sha256(entry.get("sha256"), f"manifest.artifacts.{copy}.sha256"),
            size,
        )
    actual = managed_files(directory)
    missing = sorted(set(expected) - actual)
    extra = sorted(actual - set(expected))
    if missing:
        raise BundleError(f"{directory}: missing copied files: {', '.join(missing)}")
    if extra:
        raise BundleError(f"{directory}: unmanaged copied files: {', '.join(extra)}")
    for relative in sorted(expected):
        sha256, size = expected[relative]
        raw = evidence_bytes(directory / relative)
        if len(raw) != size:
            raise BundleError(
                f"{directory / relative}: copied size {len(raw)} != manifest {size}"
            )
        actual_digest = sha256_hex(raw)
        if actual_digest != sha256:
            raise BundleError(
                f"{directory / relative}: copied sha256 {actual_digest} != manifest {sha256}"
            )


def prepare_bundle_directory(repo: Path, directory: Path) -> None:
    """Create or validate the managed output directory without touching extras."""
    if directory == repo:
        raise BundleError("--bundle-dir must not be the repository root")
    try:
        if directory.exists():
            if not directory.is_dir():
                raise BundleError(f"--bundle-dir {directory}: not a directory")
            extras = sorted(
                entry.name
                for entry in directory.iterdir()
                if entry.name not in MANAGED_BUNDLE_ENTRIES
            )
            if extras:
                raise BundleError(
                    f"--bundle-dir {directory}: refusing to clear unmanaged entries: "
                    f"{', '.join(extras)}"
                )
        else:
            directory.mkdir(parents=True, exist_ok=True)
    except OSError as error:
        raise BundleError(
            f"--bundle-dir {directory}: cannot create directory: "
            f"{error.strerror or error}"
        ) from error


def clear_managed_entries(directory: Path) -> None:
    for name in ("inputs", "artifacts"):
        target = directory / name
        if target.is_symlink() or target.is_file():
            target.unlink()
        elif target.is_dir():
            shutil.rmtree(target)
    for name in ("bundle.json", "manifest.json"):
        target = directory / name
        if target.is_symlink() or target.is_file():
            target.unlink()


def write_bundle_directory(
    repo: Path, directory: Path, collection: Collection, rendered: str
) -> dict[str, object]:
    prepare_bundle_directory(repo, directory)
    clear_managed_entries(directory)
    for record in collection.inputs:
        source = repo / record.path
        raw = evidence_bytes(source)
        if sha256_hex(raw) != record.sha256:
            raise BundleError(f"{source}: input changed while writing the bundle directory")
        write_bytes(directory / input_copy_path(record), raw)
    written_artifacts: set[str] = set()
    for artifact in collection.artifacts:
        if artifact.path is None:
            continue
        copy = artifact_copy_path(artifact)
        if copy in written_artifacts:
            continue
        source = repo / artifact.path
        raw = evidence_bytes(source)
        if sha256_hex(raw) != artifact.sha256:
            raise BundleError(
                f"{source}: artifact changed while writing the bundle directory"
            )
        write_bytes(directory / copy, raw)
        written_artifacts.add(copy)
    bundle_bytes = rendered.encode("utf-8")
    write_bytes(directory / "bundle.json", bundle_bytes)
    manifest = build_manifest(
        collection, "bundle.json", bundle_bytes, copies=True
    )
    write_bytes(
        directory / "manifest.json",
        render_manifest(manifest).encode("utf-8"),
    )
    return manifest


def check_bundle_directory(
    directory: Path, collection: Collection, rendered: str
) -> None:
    bundle_path = directory / "bundle.json"
    try:
        existing_bundle = bundle_path.read_text(encoding="utf-8")
    except OSError as error:
        raise BundleError(
            f"{bundle_path}: cannot read bundle: {error.strerror or error}"
        ) from error
    compare_bundle_text(bundle_path, existing_bundle, rendered, collection.bundle)
    bundle_bytes = rendered.encode("utf-8")
    expected_manifest = build_manifest(
        collection, "bundle.json", bundle_bytes, copies=True
    )
    verify_manifest(directory / "manifest.json", expected_manifest)
    verify_copied_files(directory, expected_manifest)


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
    parser.add_argument(
        "--manifest",
        default=None,
        help=(
            "override the sidecar manifest path (default: <out>.manifest.json; "
            "with --check, verify this manifest instead of the default sidecar)"
        ),
    )
    destination = parser.add_mutually_exclusive_group(required=True)
    destination.add_argument("--out", default=None, help="write the bundle JSON here")
    destination.add_argument(
        "--check",
        default=None,
        help=(
            "regenerate and compare byte-for-byte with this bundle (or bundle "
            "directory) instead of writing"
        ),
    )
    destination.add_argument(
        "--bundle-dir",
        default=None,
        help="write bundle.json + manifest.json and copy inputs/artifacts here",
    )
    args = parser.parse_args(argv)
    if args.manifest is not None and args.bundle_dir is not None:
        parser.error("--manifest cannot be combined with --bundle-dir (manifest.json is fixed)")
    return args


def run(args: argparse.Namespace) -> int:
    if not args.input:
        raise BundleError("at least one --input ID=PATH is required")
    repo = resolve_repo(args.repo)
    specs = [parse_input_pair(value, base=repo) for value in args.input]
    commit = resolve_commit(repo, args.commit)
    collection = collect_evidence(repo, commit, specs)
    rendered = render_bundle(collection.bundle)
    bundle_digest = str(collection.bundle[DIGEST_FIELD])
    file_digest = sha256_hex(rendered.encode("utf-8"))
    if args.check is not None:
        check_path = Path(args.check).expanduser().resolve()
        if check_path.is_dir():
            if args.manifest is not None:
                raise BundleError(
                    "--manifest cannot be combined with a bundle-directory --check; "
                    "the directory manifest is fixed at manifest.json"
                )
            check_bundle_directory(check_path, collection, rendered)
            print(f"evidence-bundle: {check_path} is up to date")
            return 0
        try:
            existing = check_path.read_text(encoding="utf-8")
        except OSError as error:
            raise BundleError(
                f"{check_path}: cannot read bundle: {error.strerror or error}"
            ) from error
        compare_bundle_text(check_path, existing, rendered, collection.bundle)
        if args.manifest is not None:
            manifest_path = Path(args.manifest).expanduser().resolve()
            verify_manifest(
                manifest_path,
                build_manifest(
                    collection,
                    check_path.name,
                    rendered.encode("utf-8"),
                    copies=False,
                ),
            )
        else:
            sidecar = manifest_path_for_bundle(check_path)
            if sidecar.is_file():
                verify_manifest(
                    sidecar,
                    build_manifest(
                        collection,
                        check_path.name,
                        rendered.encode("utf-8"),
                        copies=False,
                    ),
                )
        print(f"evidence-bundle: {check_path} is up to date")
        return 0
    if args.bundle_dir is not None:
        directory = Path(args.bundle_dir).expanduser().resolve()
        manifest = write_bundle_directory(repo, directory, collection, rendered)
        print(
            f"evidence-bundle: {len(specs)} inputs, commit {commit[:12]}, "
            f"{DIGEST_FIELD} {bundle_digest}, file_sha256 {file_digest}, "
            f"artifacts {len(collection.artifacts)}, "
            f"manifest {MANIFEST_DIGEST_FIELD} {manifest[MANIFEST_DIGEST_FIELD]} "
            f"-> {directory / 'bundle.json'}"
        )
        return 0
    out = Path(args.out).expanduser().resolve()
    write_bytes(out, rendered.encode("utf-8"))
    manifest_path = (
        Path(args.manifest).expanduser().resolve()
        if args.manifest is not None
        else manifest_path_for_bundle(out)
    )
    manifest = build_manifest(
        collection, out.name, rendered.encode("utf-8"), copies=False
    )
    write_bytes(manifest_path, render_manifest(manifest).encode("utf-8"))
    manifest_note = f", manifest {manifest_path}"
    print(
        f"evidence-bundle: {len(specs)} inputs, "
        f"commit {commit[:12]}, {DIGEST_FIELD} {bundle_digest}, "
        f"file_sha256 {file_digest}, artifacts {len(collection.artifacts)} -> {out}"
        f"{manifest_note}"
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
