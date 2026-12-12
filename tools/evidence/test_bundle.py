#!/usr/bin/env python3
"""Tests for the deterministic evidence bundle generator.

Run from the repository root:

    python3 -m unittest discover -s tools/evidence -p "test_*.py" -v

The fixtures under `tools/testing/fixtures/evidence/` are byte-shape samples of
the artifacts the conformance runs produce for `wast_runner`,
`html5lib_runner`, `wpt_dom_runner`, the `corpus_smoke wpt` ratchet outcome, and
`test262_runner`, so schema drift in those producers shows up here. The render
reftest receipt (`aux-engine-wpt-reftest/1`) is built in a temporary repository
because its artifact files must live beside the receipt.
"""

from __future__ import annotations

import copy
import hashlib
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import bundle

REPO = Path(__file__).resolve().parents[2]
FIXTURES = REPO / "tools" / "testing" / "fixtures" / "evidence"
TOOL = Path(__file__).resolve().with_name("bundle.py")
COMMIT = "0123456789abcdef0123456789abcdef01234567"


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class FixtureTest(unittest.TestCase):
    """Each runner shape reduces to the same normalized passed/total pair."""

    def metrics(self, name: str) -> bundle.Metrics:
        return bundle.load_metrics(FIXTURES / name)

    def test_wast_summary_normalizes(self) -> None:
        metrics = self.metrics("wast-summary.json")
        self.assertEqual(metrics.suite, "wast")
        self.assertEqual(metrics.format, "summary")
        self.assertEqual((metrics.passed, metrics.total), (300, 300))
        self.assertIsNone(metrics.harness_errors)
        self.assertEqual(
            metrics.detail, {"failures": 0, "files": 2, "unimplemented": 0}
        )

    def test_wast_stream_aggregates_rows(self) -> None:
        metrics = self.metrics("wast.jsonl")
        self.assertEqual(metrics.suite, "wast")
        self.assertEqual(metrics.format, "jsonl")
        self.assertEqual((metrics.passed, metrics.total), (772, 795))
        self.assertEqual(
            metrics.detail, {"failures": 1, "files": 3, "unimplemented": 22}
        )

    def test_html5lib_report_normalizes(self) -> None:
        metrics = self.metrics("html5lib-tree.json")
        self.assertEqual(metrics.suite, "html5lib")
        self.assertEqual((metrics.passed, metrics.total), (4, 5))
        self.assertEqual(metrics.harness_errors, 0)
        self.assertEqual(
            metrics.detail,
            {
                "diagnostics_ignored": 2,
                "error_mismatches": 1,
                "files": 2,
                "token_mismatches": 0,
            },
        )

    def test_wpt_report_normalizes(self) -> None:
        metrics = self.metrics("wpt-dom.json")
        self.assertEqual(metrics.suite, "wpt")
        self.assertEqual((metrics.passed, metrics.total), (7, 10))
        self.assertEqual(metrics.harness_errors, 1)
        self.assertEqual(
            metrics.detail,
            {"fail": 2, "files_selected": 3, "missing_apis": 1, "unsupported": 0},
        )

    def test_wpt_ratchet_normalizes_current_snapshot(self) -> None:
        metrics = self.metrics("wpt-ratchet.json")
        self.assertEqual(metrics.suite, "wpt")
        self.assertEqual(metrics.format, "ratchet")
        # `current` is the measurement: dom 1980/3960 + html 12/20.
        self.assertEqual((metrics.passed, metrics.total), (1992, 3980))
        self.assertEqual(metrics.harness_errors, 0)
        self.assertEqual(
            metrics.detail,
            {
                "baseline_directories": 2,
                "baseline_passed": 1980,
                "baseline_total": 3960,
                "directories": 2,
                "excluded_directories": 1,
                "ratchet_passed": 1,
                "regressions": 0,
                "violations": 0,
            },
        )

    def test_test262_report_uses_reference_tier(self) -> None:
        metrics = self.metrics("test262-number.json")
        self.assertEqual(metrics.suite, "test262")
        self.assertEqual((metrics.passed, metrics.total), (3, 4))
        self.assertEqual(metrics.harness_errors, 0)
        # The full summary's corpus size, divergence, and tier-0 failure list
        # are recorded so a partial run cannot look like the whole corpus.
        self.assertEqual(
            metrics.detail,
            {"cases": 4, "divergent_cases": 0, "tier0_failures": 1, "tiers": 4},
        )


class TempRepoTest(unittest.TestCase):
    """Base for tests that need a throwaway repository root."""

    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.repo = Path(directory.name).resolve()

    def copy_fixture(self, name: str, dest: str | None = None) -> Path:
        target = self.repo / (dest if dest is not None else name)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes((FIXTURES / name).read_bytes())
        return target

    def write_json(self, name: str, document: object) -> Path:
        target = self.repo / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(json.dumps(document), encoding="utf-8")
        return target

    def read_document(self, name: str) -> dict[str, object]:
        document = json.loads((FIXTURES / name).read_text(encoding="utf-8"))
        if not isinstance(document, dict):
            raise AssertionError(f"{name} is not a JSON object")
        return document


class ValidationTest(TempRepoTest):
    def test_unknown_schema_is_rejected_by_content_not_name(self) -> None:
        path = self.copy_fixture("unsupported.json", "renamed-wast.json")
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("unrecognized evidence schema", str(raised.exception))

    def test_missing_required_count_is_rejected(self) -> None:
        document = self.read_document("html5lib-tree.json")
        del document["harnessErrors"]
        path = self.write_json("broken.json", document)
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("missing required field 'harnessErrors'", str(raised.exception))

    def test_passed_above_total_is_rejected(self) -> None:
        document = self.read_document("wpt-dom.json")
        totals = document["totals"]
        assert isinstance(totals, dict)
        totals["pass"] = 11
        path = self.write_json("over.json", document)
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("passed 11 exceeds total 10", str(raised.exception))

    def test_boolean_counter_is_rejected(self) -> None:
        document = self.read_document("wast-summary.json")
        document["matched"] = True
        path = self.write_json("boolean.json", document)
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("expected a non-negative integer", str(raised.exception))

    def test_negative_counter_is_rejected(self) -> None:
        document = self.read_document("wast-summary.json")
        document["failures"] = -1
        path = self.write_json("negative.json", document)
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("expected a non-negative integer, got -1", str(raised.exception))

    def test_non_utf8_evidence_is_rejected(self) -> None:
        path = self.repo / "latin1.json"
        path.write_bytes(b'{"matched": "\xff"}')
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("not UTF-8", str(raised.exception))

    def test_invalid_json_names_the_line(self) -> None:
        path = self.repo / "broken.json"
        path.write_text('{\n  "matched":\n}\n', encoding="utf-8")
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("invalid JSON", str(raised.exception))
        self.assertIn("line 3", str(raised.exception))

    def test_empty_stream_is_rejected(self) -> None:
        path = self.repo / "empty.jsonl"
        path.write_text("\n\n", encoding="utf-8")
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("no rows", str(raised.exception))

    def test_stream_row_error_names_row_index(self) -> None:
        path = self.repo / "rows.jsonl"
        path.write_text(
            '{"matched": 1, "total": 1, "failures": 0, "unimplemented": 0}\n'
            '{"matched": 2, "total": 1, "failures": 0, "unimplemented": 0}\n',
            encoding="utf-8",
        )
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn(":2", str(raised.exception))
        self.assertIn("passed 2 exceeds total 1", str(raised.exception))

    def test_test262_without_tiers_is_rejected(self) -> None:
        path = self.write_json("notiers.json", {"tiers": {}})
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("no tier rows", str(raised.exception))

    def test_test262_prefers_reference_tier_over_lexical_first(self) -> None:
        document = {
            "tiers": {
                "aaa-synthetic": {"harness_errors": 0, "passed": 0, "total": 9},
                "tier0-interpreter": {"harness_errors": 2, "passed": 8, "total": 9},
            }
        }
        path = self.write_json("tiers.json", document)
        metrics = bundle.load_metrics(path)
        self.assertEqual((metrics.passed, metrics.total), (8, 9))
        self.assertEqual(metrics.harness_errors, 2)

    def test_test262_falls_back_to_first_tier_label(self) -> None:
        document = {
            "tiers": {
                "tier2-fast-optimizing-jit": {"harness_errors": 0, "passed": 5, "total": 6},
                "tier1-baseline-jit": {"harness_errors": 1, "passed": 4, "total": 6},
            }
        }
        path = self.write_json("fallback.json", document)
        metrics = bundle.load_metrics(path)
        self.assertEqual((metrics.passed, metrics.total), (4, 6))

    def test_test262_case_count_must_match_tier_executions(self) -> None:
        document = self.read_document("test262-number.json")
        document["case_count"] = 3
        path = self.write_json("short.json", document)
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("case_count", str(raised.exception))
        self.assertIn("3 cases recorded", str(raised.exception))

    def test_test262_tier0_failures_must_match_nonpassing_cells(self) -> None:
        document = self.read_document("test262-number.json")
        document["tier0_failures"] = []
        path = self.write_json("truncated.json", document)
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("tier0_failures", str(raised.exception))
        self.assertIn("non-passing cells", str(raised.exception))

    def test_ratchet_claim_must_match_its_regressions(self) -> None:
        document = self.read_document("wpt-ratchet.json")
        document["regressions"] = [
            {"directory": "dom", "baseline_passed": 1980, "current_passed": 1970}
        ]
        path = self.write_json("ratchet-claim.json", document)
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("ratchet claims passed=true", str(raised.exception))

    def test_ratchet_regression_must_be_a_strict_drop(self) -> None:
        document = self.read_document("wpt-ratchet.json")
        document["regressions"] = [
            {"directory": "dom", "baseline_passed": 1980, "current_passed": 1980}
        ]
        document["passed"] = False
        path = self.write_json("ratchet-flat.json", document)
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("must be a strict drop", str(raised.exception))

    def test_ratchet_violation_becomes_a_harness_error(self) -> None:
        document = self.read_document("wpt-ratchet.json")
        document["violations"] = [
            {
                "kind": "denominator-shrink",
                "subject": "dom",
                "detail": "total denominator shrank from 3960 to 3900",
            }
        ]
        document["passed"] = False
        path = self.write_json("ratchet-violation.json", document)
        metrics = bundle.load_metrics(path)
        self.assertEqual(metrics.harness_errors, 1)
        self.assertEqual(metrics.detail["violations"], 1)
        self.assertEqual(metrics.detail["ratchet_passed"], 0)

    def test_ratchet_snapshot_passed_above_total_is_rejected(self) -> None:
        document = self.read_document("wpt-ratchet.json")
        current = document["current"]
        assert isinstance(current, dict)
        directories = current["directories"]
        assert isinstance(directories, dict)
        dom = directories["dom"]
        assert isinstance(dom, dict)
        dom["passed"] = 4000
        path = self.write_json("ratchet-over.json", document)
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("passed 4000 exceeds total 3960", str(raised.exception))

    def test_ratchet_passed_flag_must_be_a_boolean(self) -> None:
        document = self.read_document("wpt-ratchet.json")
        document["passed"] = 1
        path = self.write_json("ratchet-int.json", document)
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("expected a boolean", str(raised.exception))

    def test_ratchet_missing_passed_names_the_field(self) -> None:
        document = self.read_document("wpt-ratchet.json")
        del document["passed"]
        path = self.write_json("ratchet-nopassed.json", document)
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("missing required field 'passed'", str(raised.exception))

    def test_ratchet_violation_row_needs_its_strings(self) -> None:
        document = self.read_document("wpt-ratchet.json")
        document["violations"] = [{"kind": "revision-mismatch"}]
        document["passed"] = False
        path = self.write_json("ratchet-row.json", document)
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("missing required field 'subject'", str(raised.exception))


class BundleTest(TempRepoTest):
    def specs(self) -> list[bundle.InputSpec]:
        names = (
            "wast-summary.json",
            "html5lib-tree.json",
            "wpt-dom.json",
            "wpt-ratchet.json",
            "test262-number.json",
        )
        specs = []
        for name in names:
            path = self.copy_fixture(name, f"evidence/{name}")
            specs.append(bundle.InputSpec(id=Path(name).stem, path=path))
        return specs

    def test_bundle_is_byte_deterministic(self) -> None:
        specs = self.specs()
        first = bundle.render_bundle(bundle.build_bundle(self.repo, COMMIT, specs))
        second = bundle.render_bundle(bundle.build_bundle(self.repo, COMMIT, specs))
        self.assertEqual(first, second)

    def test_input_order_does_not_change_bytes(self) -> None:
        specs = self.specs()
        forward = bundle.render_bundle(bundle.build_bundle(self.repo, COMMIT, specs))
        reversed_bundle = bundle.render_bundle(
            bundle.build_bundle(self.repo, COMMIT, list(reversed(specs)))
        )
        self.assertEqual(forward, reversed_bundle)

    def test_digest_covers_canonical_body(self) -> None:
        built = bundle.build_bundle(self.repo, COMMIT, self.specs())
        digest = built[bundle.DIGEST_FIELD]
        assert isinstance(digest, str)
        body = {key: value for key, value in built.items() if key != bundle.DIGEST_FIELD}
        self.assertEqual(digest, hashlib.sha256(bundle.canonical_bytes(body)).hexdigest())
        self.assertRegex(digest, r"^[0-9a-f]{64}$")

    def test_commit_is_recorded_with_short_form(self) -> None:
        built = bundle.build_bundle(self.repo, COMMIT, self.specs())
        self.assertEqual(built["commit"], COMMIT)
        self.assertEqual(built["commit_short"], COMMIT[:12])
        self.assertEqual(built["schema"], bundle.SCHEMA)
        self.assertEqual(built["generator"], bundle.GENERATOR)

    def test_roadmap_uses_fixed_suite_order(self) -> None:
        built = bundle.build_bundle(self.repo, COMMIT, self.specs())
        roadmap = built["roadmap"]
        assert isinstance(roadmap, list)
        self.assertEqual(
            [row["suite"] for row in roadmap],
            ["wast", "html5lib", "wpt", "wpt", "test262"],
        )
        self.assertEqual(
            [row["format"] for row in roadmap],
            ["summary", "report", "report", "ratchet", "report"],
        )
        summary = built["summary"]
        assert isinstance(summary, dict)
        self.assertEqual(summary["inputs"], 5)
        self.assertEqual(
            summary["suites"],
            {"wast": 1, "html5lib": 1, "wpt": 2, "test262": 1, "reftest": 0},
        )

    def test_ratchet_row_is_a_separate_wpt_provenance_row(self) -> None:
        built = bundle.build_bundle(self.repo, COMMIT, self.specs())
        roadmap = built["roadmap"]
        assert isinstance(roadmap, list)
        rows = {str(row["id"]): row for row in roadmap}
        # The DOM report and the ratchet outcome are different measurements of
        # the same suite: listed side by side, never summed.
        self.assertEqual(rows["wpt-dom"]["format"], "report")
        self.assertEqual(rows["wpt-ratchet"]["format"], "ratchet")
        self.assertEqual(rows["wpt-ratchet"]["suite"], "wpt")
        self.assertEqual(rows["wpt-ratchet"]["passed"], 1992)
        self.assertEqual(rows["wpt-ratchet"]["total"], 3980)
        self.assertEqual(rows["wpt-ratchet"]["remaining"], 1988)
        self.assertEqual(rows["wpt-ratchet"]["status"], "partial")
        self.assertEqual(rows["wpt-ratchet"]["coverage_permille"], 500)
        self.assertEqual(rows["wpt-ratchet"]["detail"]["ratchet_passed"], 1)

    def test_test262_full_summary_detail_is_recorded(self) -> None:
        built = bundle.build_bundle(self.repo, COMMIT, self.specs())
        roadmap = built["roadmap"]
        assert isinstance(roadmap, list)
        rows = {str(row["id"]): row for row in roadmap}
        self.assertEqual(
            rows["test262-number"]["detail"],
            {"cases": 4, "divergent_cases": 0, "tier0_failures": 1, "tiers": 4},
        )

    def test_roadmap_row_carries_normalized_counts(self) -> None:
        built = bundle.build_bundle(self.repo, COMMIT, self.specs())
        roadmap = built["roadmap"]
        assert isinstance(roadmap, list)
        rows = {str(row["id"]): row for row in roadmap}
        self.assertEqual(rows["wast-summary"]["passed"], 300)
        self.assertEqual(rows["wast-summary"]["remaining"], 0)
        self.assertEqual(rows["wast-summary"]["status"], "complete")
        self.assertEqual(rows["wast-summary"]["coverage_permille"], 1000)
        self.assertEqual(rows["wpt-dom"]["passed"], 7)
        self.assertEqual(rows["wpt-dom"]["total"], 10)
        self.assertEqual(rows["wpt-dom"]["remaining"], 3)
        self.assertEqual(rows["wpt-dom"]["status"], "partial")
        self.assertEqual(rows["wpt-dom"]["coverage_permille"], 700)
        self.assertEqual(rows["wpt-dom"]["harness_errors"], 1)
        self.assertIsNone(rows["wast-summary"]["harness_errors"])

    def test_rows_from_one_suite_sort_by_id(self) -> None:
        summary = self.copy_fixture("wast-summary.json", "evidence/a.json")
        stream = self.copy_fixture("wast.jsonl", "evidence/z.jsonl")
        built = bundle.build_bundle(
            self.repo,
            COMMIT,
            [
                bundle.InputSpec(id="z-stream", path=stream),
                bundle.InputSpec(id="a-summary", path=summary),
            ],
        )
        roadmap = built["roadmap"]
        assert isinstance(roadmap, list)
        self.assertEqual([row["id"] for row in roadmap], ["a-summary", "z-stream"])
        # A summary and a stream are separate provenance rows, never summed.
        self.assertEqual([row["format"] for row in roadmap], ["summary", "jsonl"])

    def test_records_sha256_and_size_of_every_input(self) -> None:
        specs = self.specs()
        built = bundle.build_bundle(self.repo, COMMIT, specs)
        inputs = built["inputs"]
        assert isinstance(inputs, list)
        self.assertEqual([row["id"] for row in inputs], sorted(row.id for row in specs))
        for row, spec in zip(inputs, sorted(specs, key=lambda spec: spec.id), strict=True):
            raw = spec.path.read_bytes()
            self.assertEqual(row["sha256"], hashlib.sha256(raw).hexdigest())
            self.assertEqual(row["bytes"], len(raw))
            self.assertEqual(row["path"], f"evidence/{spec.path.name}")

    def test_no_host_paths_or_timestamps_leak(self) -> None:
        rendered = bundle.render_bundle(bundle.build_bundle(self.repo, COMMIT, self.specs()))
        self.assertNotIn(str(self.repo), rendered)
        self.assertNotIn(str(REPO), rendered)
        self.assertNotIn("generated_at", rendered)
        self.assertNotIn("timestamp", rendered)

    def test_outside_repository_input_is_rejected(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        path = Path(directory.name) / "wast-summary.json"
        path.write_bytes((FIXTURES / "wast-summary.json").read_bytes())
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.build_bundle(
                self.repo, COMMIT, [bundle.InputSpec(id="wast", path=path)]
            )
        self.assertIn("must live inside the repository root", str(raised.exception))

    def test_missing_input_is_rejected(self) -> None:
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.build_bundle(
                self.repo,
                COMMIT,
                [bundle.InputSpec(id="ghost", path=self.repo / "ghost.json")],
            )
        self.assertIn("does not exist", str(raised.exception))

    def test_duplicate_ids_are_rejected(self) -> None:
        path = self.copy_fixture("wast-summary.json", "evidence/one.json")
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.build_bundle(
                self.repo,
                COMMIT,
                [
                    bundle.InputSpec(id="wast", path=path),
                    bundle.InputSpec(id="wast", path=path),
                ],
            )
        self.assertIn("duplicate --input id 'wast'", str(raised.exception))

    def test_duplicate_paths_are_rejected(self) -> None:
        path = self.copy_fixture("wast-summary.json", "evidence/one.json")
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.build_bundle(
                self.repo,
                COMMIT,
                [
                    bundle.InputSpec(id="one", path=path),
                    bundle.InputSpec(id="two", path=path),
                ],
            )
        self.assertIn("duplicate --input path", str(raised.exception))


class RefTestTest(TempRepoTest):
    """The render reftest receipt is a separate suite with hash receipts."""

    PASS_ACTUAL = b"pass-actual-pixels"
    PASS_EXPECTED = b"pass-expected-pixels"

    def artifact_files(self) -> dict[str, bytes]:
        return {
            "artifacts/pass-actual.png": self.PASS_ACTUAL,
            "artifacts/pass-expected.png": self.PASS_EXPECTED,
        }

    def rows(self) -> list[dict[str, object]]:
        return [
            {
                "name": "css/text/pass.html",
                "status": "pass",
                "threshold": 1,
                "max_channel_delta": 0,
                "artifact_hashes": {
                    "actual": sha(self.PASS_ACTUAL),
                    "expected": sha(self.PASS_EXPECTED),
                },
                "artifacts": {
                    "actual": {"path": "artifacts/pass-actual.png"},
                    "expected": {"path": "artifacts/pass-expected.png"},
                },
            },
            {
                "name": "css/text/fail.html",
                "status": "fail",
                "threshold": 0,
                "max_channel_delta": 2,
                "artifact_hashes": {
                    "actual": sha(b"fail-actual-pixels"),
                    "expected": sha(b"fail-expected-pixels"),
                    "diff": sha(b"fail-diff-pixels"),
                },
            },
            {"name": "css/text/skip.html", "status": "skip", "threshold": 0},
            {
                "name": "css/text/error.html",
                "status": "error",
                "threshold": 0,
                "artifact_hashes": {"log": sha(b"error-log")},
            },
        ]

    def document(self) -> dict[str, object]:
        return {"schema": bundle.REFTEST_SCHEMA, "tests": self.rows()}

    def write_reftest(self, name: str, document: dict[str, object]) -> Path:
        path = self.write_json(name, document)
        for relative, raw in self.artifact_files().items():
            target = path.parent / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(raw)
        return path

    def test_reftest_normalizes_statuses(self) -> None:
        path = self.write_reftest("evidence/wpt-reftest.json", self.document())
        metrics = bundle.load_metrics(path)
        self.assertEqual(metrics.suite, "reftest")
        self.assertEqual(metrics.format, "wpt-reftest")
        self.assertEqual((metrics.passed, metrics.total), (1, 3))
        self.assertEqual(metrics.harness_errors, 1)
        self.assertEqual(
            metrics.detail,
            {
                "artifacts": 6,
                "errors": 1,
                "failed": 1,
                "max_channel_delta": 2,
                "skipped": 1,
                "tests": 4,
                "threshold_violations": 1,
            },
        )

    @staticmethod
    def measured_pass(name: str, pixels: int) -> dict[str, object]:
        digest = sha(name.encode())
        return {
            "name": name, "status": "pass", "threshold": 0,
            "max_channel_delta": 0, "differing_pixels": 0,
            "artifact_hashes": {"actual": digest, "expected": digest},
            "actual_size": "4x3", "expected_size": "4x3",
            "actual_non_background_pixels": pixels, "expected_non_background_pixels": pixels,
            "actual_scripts_executed": 2, "expected_scripts_executed": 1,
            "actual_script_errors": 1, "expected_script_errors": 0,
            "actual_unsupported_svg_elements": 3, "expected_unsupported_svg_elements": 2,
        }

    def test_bundle_distinguishes_blank_visible_and_unmeasured_passes(self) -> None:
        document = self.document()
        document["tests"].extend([
            self.measured_pass("visible.html", 12), self.measured_pass("blank.html", 0),
        ])
        path = self.write_reftest("evidence/mixed.json", document)
        built = bundle.build_bundle(self.repo, COMMIT, [bundle.InputSpec(id="mixed", path=path)])
        row = built["roadmap"][0]
        self.assertEqual(row["passed"], 3)
        detail = row["detail"]
        self.assertEqual(detail["measured_passes"], 2)
        self.assertEqual(detail["unmeasured_passes"], 1)
        self.assertEqual(detail["both_blank_passes"], 1)
        self.assertEqual(detail["actual_non_background_pixels"], 12)
        self.assertEqual(detail["expected_non_background_pixels"], 12)
        self.assertEqual(detail["actual_scripts_executed"], 4)
        self.assertEqual(detail["expected_scripts_executed"], 2)
        self.assertEqual(detail["actual_script_errors"], 2)
        self.assertEqual(detail["expected_script_errors"], 0)
        self.assertEqual(detail["actual_unsupported_svg_elements"], 6)
        self.assertEqual(detail["expected_unsupported_svg_elements"], 4)

    def test_one_sided_render_error_records_only_available_evidence(self) -> None:
        document = self.document()
        document["tests"][-1].update(
            expected_size="4x3", expected_non_background_pixels=5,
            expected_scripts_executed=3, expected_script_errors=1, expected_unsupported_svg_elements=2,
        )
        detail = bundle.reftest_metrics(document, "partial").detail
        self.assertNotIn("actual_non_background_pixels", detail)
        self.assertNotIn("actual_script_errors", detail)
        self.assertEqual(detail["expected_non_background_pixels"], 5)
        self.assertEqual(detail["expected_script_errors"], 1)
        self.assertEqual(detail["measured_passes"], 0)
        self.assertEqual(detail["unmeasured_passes"], 1)
        self.assertEqual(detail["both_blank_passes"], 0)

    def test_script_diagnostics_do_not_imply_a_pixel_measurement(self) -> None:
        document = self.document()
        document["tests"][0].update(
            actual_size="4x3", actual_scripts_executed=1, actual_script_errors=0,
            actual_unsupported_svg_elements=0,
        )
        detail = bundle.reftest_metrics(document, "legacy").detail
        self.assertEqual(detail["actual_scripts_executed"], 1)
        self.assertNotIn("measured_passes", detail)
        self.assertNotIn("both_blank_passes", detail)
        self.assertNotIn("actual_non_background_pixels", detail)

    def test_invalid_reftest_diagnostics_are_rejected_during_bundling(self) -> None:
        for field, value in (
            ("actual_non_background_pixels", False), ("expected_non_background_pixels", -1),
            ("actual_non_background_pixels", 13), ("actual_non_background_pixels", 2),
            ("actual_script_errors", True), ("expected_scripts_executed", -2),
            ("actual_unsupported_svg_elements", "0"), ("actual_size", "4x0"),
        ):
            row = self.measured_pass("case.html", 1)
            row[field] = value
            with self.subTest(field=field, value=value), self.assertRaises(bundle.BundleError):
                bundle.reftest_metrics({"tests": [row]}, "invalid")
        for field in ("actual_non_background_pixels", "expected_script_errors"):
            row = self.measured_pass("case.html", 1)
            del row[field]
            with self.subTest(field=field), self.assertRaises(bundle.BundleError):
                bundle.reftest_metrics({"tests": [row]}, "incomplete")

    def test_reftest_records_artifact_receipts(self) -> None:
        path = self.write_reftest("evidence/wpt-reftest.json", self.document())
        metrics = bundle.load_metrics(path)
        receipts = {(ref.test, ref.role): ref for ref in metrics.artifacts}
        self.assertEqual(len(receipts), 6)
        actual = receipts[("css/text/pass.html", "actual")]
        self.assertEqual(actual.sha256, sha(self.PASS_ACTUAL))
        self.assertEqual(actual.path, "artifacts/pass-actual.png")
        self.assertIsNone(receipts[("css/text/fail.html", "actual")].path)

    def test_reftest_accepts_digest_objects_and_list_entries(self) -> None:
        document = self.document()
        document["tests"][1]["artifact_hashes"]["actual"] = {
            "sha256": sha(b"fail-actual-pixels"),
            "path": "artifacts/fail-actual.png",
        }
        document["tests"][1]["artifacts"] = [
            {
                "role": "expected",
                "sha256": sha(b"fail-expected-pixels"),
                "path": "artifacts/fail-expected.png",
            }
        ]
        path = self.write_json("evidence/wpt-reftest.json", document)
        metrics = bundle.load_metrics(path)
        receipts = {(ref.test, ref.role): ref for ref in metrics.artifacts}
        self.assertEqual(
            receipts[("css/text/fail.html", "actual")].path,
            "artifacts/fail-actual.png",
        )
        self.assertEqual(
            receipts[("css/text/fail.html", "expected")].path,
            "artifacts/fail-expected.png",
        )

    def test_reftest_contradictions_are_rejected(self) -> None:
        def mutate(change) -> dict[str, object]:
            document = self.document()
            change(document)
            return document

        def set_item(document: dict[str, object], key: str, value: object) -> None:
            document[key] = value

        cases: list[tuple[str, dict[str, object], str]] = []

        document = mutate(lambda doc: doc["tests"][0].update({"max_channel_delta": 2}))
        cases.append(("pass-over-threshold", document, "contradicts max_channel_delta"))

        document = mutate(lambda doc: doc["tests"].append(copy.deepcopy(doc["tests"][2])))
        cases.append(("duplicate-name", document, "duplicate test name"))

        document = mutate(lambda doc: doc["tests"][0].update({"status": "flaky"}))
        cases.append(("unknown-status", document, "expected one of"))

        def drop_receipts(document: dict[str, object]) -> None:
            document["tests"][0].pop("artifact_hashes")
            document["tests"][0].pop("artifacts")

        cases.append(
            ("missing-receipt", mutate(drop_receipts), "requires at least one artifact hash")
        )

        document = mutate(
            lambda doc: doc["tests"][0]["artifact_hashes"].update({"actual": "ABC"})
        )
        cases.append(("bad-digest", document, "expected a lowercase SHA-256"))

        cases.append(
            ("passed-claim", mutate(lambda doc: set_item(doc, "passed", 2)), "claims 2 rows")
        )
        cases.append(
            ("total-claim", mutate(lambda doc: set_item(doc, "total", 3)), "claims 3 tests")
        )
        cases.append(
            (
                "negative-threshold",
                mutate(lambda doc: doc["tests"][0].update({"threshold": -1})),
                "non-negative integer",
            )
        )
        cases.append(
            (
                "traversal-path",
                mutate(
                    lambda doc: doc["tests"][0]["artifacts"]["actual"].update(
                        {"path": "../pass.png"}
                    )
                ),
                "may not contain",
            )
        )
        cases.append(
            (
                "bad-role",
                mutate(
                    lambda doc: doc["tests"][0]["artifact_hashes"].update(
                        {"bad role": sha(b"x")}
                    )
                ),
                "artifact role must match",
            )
        )
        cases.append(
            (
                "conflicting-digest",
                mutate(
                    lambda doc: doc["tests"][0]["artifacts"]["actual"].update(
                        {"sha256": sha(b"other")}
                    )
                ),
                "two different hashes",
            )
        )
        cases.append(
            (
                "unsupported-version",
                mutate(lambda doc: set_item(doc, "schema", "aux-engine-wpt-reftest/2")),
                "unsupported reftest schema",
            )
        )

        for name, document, message in cases:
            with self.subTest(case=name):
                path = self.write_json(f"{name}.json", document)
                with self.assertRaises(bundle.BundleError) as raised:
                    bundle.load_metrics(path)
                self.assertIn(message, str(raised.exception))

    def test_reftest_status_spellings_are_normalized(self) -> None:
        document = self.document()
        for row, status in zip(
            document["tests"], ("PASS", "Failed", "SKIPPED", "ERROR"), strict=True
        ):
            row["status"] = status
        path = self.write_reftest("evidence/spellings.json", document)
        metrics = bundle.load_metrics(path)
        self.assertEqual((metrics.passed, metrics.total), (1, 3))
        self.assertEqual(metrics.harness_errors, 1)

    def test_reftest_keeps_explicit_counters_honest(self) -> None:
        document = self.document()
        document.update({"passed": 1, "failed": 1, "errors": 1, "skipped": 1, "total": 4})
        path = self.write_reftest("evidence/wpt-reftest.json", document)
        metrics = bundle.load_metrics(path)
        self.assertEqual((metrics.passed, metrics.total), (1, 3))

    def test_reftest_threshold_is_required_only_for_rendered_rows(self) -> None:
        document = self.document()
        for index in (2, 3):
            document["tests"][index].pop("threshold")
        path = self.write_json("evidence/relaxed.json", document)
        metrics = bundle.load_metrics(path)
        self.assertEqual((metrics.passed, metrics.total), (1, 3))
        document = self.document()
        document["tests"][0].pop("threshold")
        path = self.write_json("evidence/no-threshold.json", document)
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.load_metrics(path)
        self.assertIn("missing required field 'threshold'", str(raised.exception))

    def test_reftest_artifact_file_must_match_receipt(self) -> None:
        path = self.write_reftest("evidence/wpt-reftest.json", self.document())
        (path.parent / "artifacts" / "pass-actual.png").write_bytes(b"tampered-pixels")
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.build_bundle(
                self.repo, COMMIT, [bundle.InputSpec(id="reftest", path=path)]
            )
        self.assertIn("receipt declares", str(raised.exception))

    def test_reftest_artifact_must_exist(self) -> None:
        path = self.write_json("evidence/wpt-reftest.json", self.document())
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.build_bundle(
                self.repo, COMMIT, [bundle.InputSpec(id="reftest", path=path)]
            )
        self.assertIn("does not exist or is not a file", str(raised.exception))

    def test_reftest_artifact_path_may_be_repository_relative(self) -> None:
        document = self.document()
        document["tests"][0]["artifacts"]["actual"] = {
            "path": "evidence/artifacts/pass-actual.png"
        }
        path = self.write_reftest("evidence/wpt-reftest.json", document)
        collection = bundle.collect_evidence(
            self.repo, COMMIT, [bundle.InputSpec(id="reftest", path=path)]
        )
        actual = next(
            record
            for record in collection.artifacts
            if record.test == "css/text/pass.html" and record.role == "actual"
        )
        self.assertEqual(actual.path, "evidence/artifacts/pass-actual.png")

    def test_reftest_artifact_symlink_escape_is_rejected(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        outside = Path(directory.name) / "outside.png"
        outside.write_bytes(b"outside-pixels")
        document = self.document()
        document["tests"][0]["artifacts"]["actual"] = {
            "path": "artifacts/link.png",
            "sha256": sha(b"outside-pixels"),
        }
        document["tests"][0]["artifact_hashes"]["actual"] = sha(b"outside-pixels")
        path = self.write_json("evidence/wpt-reftest.json", document)
        link = path.parent / "artifacts" / "link.png"
        link.parent.mkdir(parents=True, exist_ok=True)
        link.symlink_to(outside)
        with self.assertRaises(bundle.BundleError) as raised:
            bundle.build_bundle(
                self.repo, COMMIT, [bundle.InputSpec(id="reftest", path=path)]
            )
        self.assertIn("escapes the repository root", str(raised.exception))

    def test_reftest_row_is_never_summed_with_dom_rows(self) -> None:
        wpt = self.copy_fixture("wpt-dom.json", "evidence/wpt-dom.json")
        reftest = self.write_reftest("evidence/wpt-reftest.json", self.document())
        built = bundle.build_bundle(
            self.repo,
            COMMIT,
            [
                bundle.InputSpec(id="wpt-dom", path=wpt),
                bundle.InputSpec(id="reftest", path=reftest),
            ],
        )
        roadmap = built["roadmap"]
        assert isinstance(roadmap, list)
        self.assertEqual([row["id"] for row in roadmap], ["wpt-dom", "reftest"])
        rows = {str(row["id"]): row for row in roadmap}
        self.assertEqual((rows["wpt-dom"]["passed"], rows["wpt-dom"]["total"]), (7, 10))
        self.assertEqual((rows["reftest"]["passed"], rows["reftest"]["total"]), (1, 3))
        self.assertEqual(rows["reftest"]["suite"], "reftest")
        self.assertEqual(rows["reftest"]["format"], "wpt-reftest")
        summary = built["summary"]
        assert isinstance(summary, dict)
        self.assertEqual(summary["reftests"], 1)
        self.assertEqual(summary["artifacts"], 6)
        self.assertEqual(
            summary["suites"],
            {"wast": 0, "html5lib": 0, "wpt": 1, "test262": 0, "reftest": 1},
        )

    def test_reftest_receipts_enter_the_artifact_digest(self) -> None:
        first = self.write_reftest("evidence/wpt-reftest.json", self.document())
        built = bundle.build_bundle(
            self.repo, COMMIT, [bundle.InputSpec(id="reftest", path=first)]
        )
        digest = built["artifacts_sha256"]
        self.assertRegex(digest, r"^[0-9a-f]{64}$")
        collection = bundle.collect_evidence(
            self.repo, COMMIT, [bundle.InputSpec(id="reftest", path=first)]
        )
        rows = [
            {
                "path": record.path,
                "role": record.role,
                "sha256": record.sha256,
                "test": record.test,
            }
            for record in collection.artifacts
        ]
        self.assertEqual(digest, sha(bundle.canonical_bytes(rows)))


class ManifestTest(TempRepoTest):
    """The sidecar manifest hashes the bundle file and every source."""

    def specs(self) -> list[bundle.InputSpec]:
        names = (
            "wast-summary.json",
            "html5lib-tree.json",
            "wpt-dom.json",
            "wpt-ratchet.json",
            "test262-number.json",
        )
        return [
            bundle.InputSpec(
                id=Path(name).stem,
                path=self.copy_fixture(name, f"evidence/{name}"),
            )
            for name in names
        ]

    def test_inputs_digest_is_rederivable(self) -> None:
        built = bundle.build_bundle(self.repo, COMMIT, self.specs())
        rows = built["inputs"]
        assert isinstance(rows, list)
        self.assertEqual(built["inputs_sha256"], sha(bundle.canonical_bytes(rows)))
        self.assertEqual(
            built["artifacts_sha256"], sha(bundle.canonical_bytes([]))
        )

    def test_manifest_hashes_bundle_and_every_input(self) -> None:
        collection = bundle.collect_evidence(self.repo, COMMIT, self.specs())
        rendered = bundle.render_bundle(collection.bundle)
        raw = rendered.encode("utf-8")
        manifest = bundle.build_manifest(
            collection, "bundle.json", raw, copies=True
        )
        self.assertEqual(manifest["bundle"]["sha256"], sha(raw))
        self.assertEqual(manifest["bundle"]["bytes"], len(raw))
        self.assertEqual(manifest["bundle"]["path"], "bundle.json")
        for row, record in zip(
            manifest["inputs"], collection.inputs, strict=True
        ):
            self.assertEqual(row["sha256"], record.sha256)
            self.assertEqual(row["copy"], f"inputs/{record.id}")
        body = {
            key: value
            for key, value in manifest.items()
            if key != bundle.MANIFEST_DIGEST_FIELD
        }
        self.assertEqual(
            manifest[bundle.MANIFEST_DIGEST_FIELD],
            sha(bundle.canonical_bytes(body)),
        )

    def test_manifest_does_not_depend_on_input_order(self) -> None:
        forward = bundle.collect_evidence(self.repo, COMMIT, self.specs())
        backward = bundle.collect_evidence(
            self.repo, COMMIT, list(reversed(self.specs()))
        )
        first = bundle.render_manifest(
            bundle.build_manifest(forward, "bundle.json", b"body", copies=True)
        )
        second = bundle.render_manifest(
            bundle.build_manifest(backward, "bundle.json", b"body", copies=True)
        )
        self.assertEqual(first, second)

    def test_manifest_without_copies_hashes_the_out_file(self) -> None:
        collection = bundle.collect_evidence(self.repo, COMMIT, self.specs())
        raw = bundle.render_bundle(collection.bundle).encode("utf-8")
        manifest = bundle.build_manifest(
            collection, "roadmap-bundle.json", raw, copies=False
        )
        self.assertEqual(manifest["bundle"]["sha256"], sha(raw))
        for row in manifest["inputs"]:
            self.assertNotIn("copy", row)


class CountingTest(unittest.TestCase):
    def test_coverage_permille_floors(self) -> None:
        self.assertEqual(bundle.coverage_permille(1, 3), 333)
        self.assertEqual(bundle.coverage_permille(2, 3), 666)
        self.assertEqual(bundle.coverage_permille(0, 0), 0)
        self.assertEqual(bundle.coverage_permille(7, 7), 1000)

    def test_status_classes(self) -> None:
        self.assertEqual(bundle.status_of(0, 0), "empty")
        self.assertEqual(bundle.status_of(5, 5), "complete")
        self.assertEqual(bundle.status_of(0, 5), "none")
        self.assertEqual(bundle.status_of(4, 5), "partial")


class CommandLineTest(TempRepoTest):
    def run_tool(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(TOOL), "--repo", str(self.repo), "--commit", COMMIT, *args],
            check=False,
            capture_output=True,
            text=True,
        )

    def write_inputs(self) -> None:
        for name in (
            "wast-summary.json",
            "html5lib-tree.json",
            "wpt-dom.json",
            "wpt-ratchet.json",
            "test262-number.json",
        ):
            self.copy_fixture(name, f"evidence/{name}")

    def full_args(self) -> list[str]:
        return [
            "--input",
            "wast=evidence/wast-summary.json",
            "--input",
            "html5lib=evidence/html5lib-tree.json",
            "--input",
            "wpt-dom=evidence/wpt-dom.json",
            "--input",
            "wpt-ratchet=evidence/wpt-ratchet.json",
            "--input",
            "test262=evidence/test262-number.json",
        ]

    def test_writes_bundle_and_check_accepts_it(self) -> None:
        self.write_inputs()
        out = self.repo / "evidence/roadmap-bundle.json"
        args = self.full_args()
        written = self.run_tool(*args, "--out", str(out))
        self.assertEqual(written.returncode, 0, written.stderr)
        self.assertIn("bundle_sha256", written.stdout)
        self.assertIn("5 inputs", written.stdout)
        self.assertTrue(out.is_file())
        sidecar = out.with_suffix(".manifest.json")
        self.assertTrue(sidecar.is_file())
        document = json.loads(out.read_text(encoding="utf-8"))
        self.assertEqual(len(document["inputs"]), 5)
        self.assertEqual(document["generator_version"], 3)
        self.assertTrue(out.read_text(encoding="utf-8").endswith("\n"))
        manifest = json.loads(sidecar.read_text(encoding="utf-8"))
        self.assertEqual(manifest["bundle"]["sha256"], sha(out.read_bytes()))

        checked = self.run_tool(*args, "--check", str(out))
        self.assertEqual(checked.returncode, 0, checked.stderr)
        self.assertIn("up to date", checked.stdout)

    def test_repeated_runs_write_identical_bytes(self) -> None:
        self.write_inputs()
        first = self.repo / "evidence/first.json"
        second = self.repo / "evidence/second.json"
        args = self.full_args()
        self.assertEqual(self.run_tool(*args, "--out", str(first)).returncode, 0)
        self.assertEqual(self.run_tool(*args, "--out", str(second)).returncode, 0)
        self.assertEqual(first.read_bytes(), second.read_bytes())

    def test_check_detects_input_drift(self) -> None:
        self.write_inputs()
        out = self.repo / "evidence/roadmap-bundle.json"
        args = self.full_args()
        self.assertEqual(self.run_tool(*args, "--out", str(out)).returncode, 0)
        # A ratchet that now blocks is different evidence at the same commit.
        ratchet = self.repo / "evidence/wpt-ratchet.json"
        document = json.loads(ratchet.read_text(encoding="utf-8"))
        document["passed"] = False
        document["violations"] = [
            {
                "kind": "revision-mismatch",
                "subject": "run_info.revision",
                "detail": "baseline revision 'a' differs from current revision 'b'",
            }
        ]
        ratchet.write_text(json.dumps(document), encoding="utf-8")
        checked = self.run_tool(*args, "--check", str(out))
        self.assertEqual(checked.returncode, 1)
        self.assertIn("bundle differs", checked.stderr)

    def write_reftest(self) -> Path:
        actual = b"cli-pass-actual"
        expected = b"cli-pass-expected"
        log = b'{"failure":"pixel mismatch"}'
        document = {
            "schema": bundle.REFTEST_SCHEMA,
            "tests": [
                {
                    "name": "css/text/cli-pass.html",
                    "status": "pass",
                    "threshold": 1,
                    "max_channel_delta": 0,
                    "artifact_hashes": {"actual": sha(actual), "expected": sha(expected)},
                    "artifacts": {
                        "actual": {"path": "artifacts/pass-actual.png"},
                        "expected": {"path": "artifacts/pass-expected.png"},
                    },
                },
                {
                    "name": "css/text/cli-fail.html",
                    "status": "fail",
                    "threshold": 0,
                    "max_channel_delta": 3,
                    "artifact_hashes": {
                        "actual": sha(b"cli-fail-actual"),
                        "expected": sha(b"cli-fail-expected"),
                        "log": sha(log),
                    },
                    "artifacts": {"log": {"path": "artifacts/fail-log.json"}},
                },
            ],
        }
        path = self.write_json("evidence/wpt-reftest.json", document)
        for relative, raw in (
            ("artifacts/pass-actual.png", actual),
            ("artifacts/pass-expected.png", expected),
            ("artifacts/fail-log.json", log),
        ):
            target = path.parent / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(raw)
        return path

    def bundle_args(self) -> list[str]:
        return [*self.full_args(), "--input", "reftest=evidence/wpt-reftest.json"]

    def tree(self, root: Path) -> dict[str, bytes]:
        return {
            path.relative_to(root).as_posix(): path.read_bytes()
            for path in sorted(root.rglob("*"))
            if path.is_file()
        }

    def test_bundle_dir_writes_byte_identical_receipts(self) -> None:
        self.write_inputs()
        self.write_reftest()
        directory = self.repo / "bundle"
        args = self.bundle_args()
        written = self.run_tool(*args, "--bundle-dir", str(directory))
        self.assertEqual(written.returncode, 0, written.stderr)
        bundle_path = directory / "bundle.json"
        manifest_path = directory / "manifest.json"
        self.assertTrue(bundle_path.is_file())
        self.assertTrue(manifest_path.is_file())
        document = json.loads(bundle_path.read_text(encoding="utf-8"))
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        self.assertEqual(document["generator_version"], 3)
        self.assertEqual(manifest["bundle"]["sha256"], sha(bundle_path.read_bytes()))
        self.assertEqual(manifest["bundle"]["bytes"], len(bundle_path.read_bytes()))
        self.assertEqual(manifest["summary"]["artifact_files"], 3)
        for row in manifest["inputs"]:
            copy = directory / row["copy"]
            self.assertTrue(copy.is_file(), row)
            self.assertEqual(sha(copy.read_bytes()), row["sha256"])
        for row in manifest["artifacts"]:
            if row["copy"] is None:
                continue
            copy = directory / row["copy"]
            self.assertTrue(copy.is_file(), row)
            self.assertEqual(sha(copy.read_bytes()), row["sha256"])
        first = self.tree(directory)
        again = self.run_tool(*args, "--bundle-dir", str(directory))
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertEqual(self.tree(directory), first)
        checked = self.run_tool(*args, "--check", str(directory))
        self.assertEqual(checked.returncode, 0, checked.stderr)
        self.assertIn("up to date", checked.stdout)

    def test_check_directory_detects_tampered_copies(self) -> None:
        self.write_inputs()
        self.write_reftest()
        directory = self.repo / "bundle"
        args = self.bundle_args()
        self.assertEqual(
            self.run_tool(*args, "--bundle-dir", str(directory)).returncode, 0
        )
        manifest = json.loads((directory / "manifest.json").read_text(encoding="utf-8"))
        artifact = next(row for row in manifest["artifacts"] if row["copy"] is not None)
        target = directory / artifact["copy"]
        target.write_bytes(b"x" * target.stat().st_size)
        checked = self.run_tool(*args, "--check", str(directory))
        self.assertEqual(checked.returncode, 1)
        self.assertIn("copied sha256", checked.stderr)

        self.assertEqual(
            self.run_tool(*args, "--bundle-dir", str(directory)).returncode, 0
        )
        (directory / "artifacts" / "stale.bin").write_bytes(b"stale")
        checked = self.run_tool(*args, "--check", str(directory))
        self.assertEqual(checked.returncode, 1)
        self.assertIn("unmanaged copied files", checked.stderr)

        self.assertEqual(
            self.run_tool(*args, "--bundle-dir", str(directory)).returncode, 0
        )
        (directory / "manifest.json").unlink()
        checked = self.run_tool(*args, "--check", str(directory))
        self.assertEqual(checked.returncode, 1)
        self.assertIn("cannot read manifest", checked.stderr)

    def test_bundle_dir_clears_stale_managed_files(self) -> None:
        self.write_inputs()
        self.write_reftest()
        directory = self.repo / "bundle"
        args = self.bundle_args()
        self.assertEqual(
            self.run_tool(*args, "--bundle-dir", str(directory)).returncode, 0
        )
        stale = directory / "inputs" / "stale.json"
        stale.write_bytes(b"{}")
        self.assertEqual(
            self.run_tool(*args, "--bundle-dir", str(directory)).returncode, 0
        )
        self.assertFalse(stale.exists())
        checked = self.run_tool(*args, "--check", str(directory))
        self.assertEqual(checked.returncode, 0, checked.stderr)

    def test_bundle_dir_refuses_unmanaged_entries(self) -> None:
        self.write_inputs()
        directory = self.repo / "bundle"
        directory.mkdir()
        (directory / "notes.txt").write_text("keep me", encoding="utf-8")
        written = self.run_tool(
            *self.full_args(), "--bundle-dir", str(directory)
        )
        self.assertEqual(written.returncode, 1)
        self.assertIn("unmanaged entries", written.stderr)
        self.assertTrue((directory / "notes.txt").is_file())

    def test_check_names_the_drifted_input(self) -> None:
        self.write_inputs()
        out = self.repo / "evidence/roadmap-bundle.json"
        args = self.full_args()
        self.assertEqual(self.run_tool(*args, "--out", str(out)).returncode, 0)
        ratchet = self.repo / "evidence/wpt-ratchet.json"
        document = json.loads(ratchet.read_text(encoding="utf-8"))
        document["current"]["directories"]["dom"]["passed"] = 1975
        ratchet.write_text(json.dumps(document), encoding="utf-8")
        checked = self.run_tool(*args, "--check", str(out))
        self.assertEqual(checked.returncode, 1)
        self.assertIn("bundle differs", checked.stderr)
        self.assertIn("input 'wpt-ratchet' drifted", checked.stderr)

    def test_check_verifies_the_default_sidecar_manifest(self) -> None:
        self.write_inputs()
        out = self.repo / "evidence/roadmap-bundle.json"
        args = self.full_args()
        self.assertEqual(self.run_tool(*args, "--out", str(out)).returncode, 0)
        sidecar = out.with_suffix(".manifest.json")
        self.assertTrue(sidecar.is_file())
        checked = self.run_tool(*args, "--check", str(out))
        self.assertEqual(checked.returncode, 0, checked.stderr)
        sidecar.write_text(
            sidecar.read_text(encoding="utf-8") + "\n", encoding="utf-8"
        )
        checked = self.run_tool(*args, "--check", str(out))
        self.assertEqual(checked.returncode, 1)
        self.assertIn("manifest differs", checked.stderr)

    def test_out_manifest_hashes_the_generated_file(self) -> None:
        self.write_inputs()
        out = self.repo / "evidence/roadmap-bundle.json"
        manifest_path = self.repo / "evidence/roadmap-bundle.manifest.json"
        args = self.full_args()
        written = self.run_tool(
            *args, "--out", str(out), "--manifest", str(manifest_path)
        )
        self.assertEqual(written.returncode, 0, written.stderr)
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        self.assertEqual(manifest["bundle"]["sha256"], sha(out.read_bytes()))
        self.assertEqual(manifest["bundle"]["path"], out.name)
        checked = self.run_tool(
            *args,
            "--check",
            str(out),
            "--manifest",
            str(manifest_path),
        )
        self.assertEqual(checked.returncode, 0, checked.stderr)
        manifest_path.write_text(
            manifest_path.read_text(encoding="utf-8") + "\n", encoding="utf-8"
        )
        checked = self.run_tool(
            *args,
            "--check",
            str(out),
            "--manifest",
            str(manifest_path),
        )
        self.assertEqual(checked.returncode, 1)
        self.assertIn("manifest differs", checked.stderr)

    def test_manifest_with_bundle_dir_is_a_usage_error(self) -> None:
        self.write_inputs()
        completed = self.run_tool(
            *self.full_args(),
            "--bundle-dir",
            str(self.repo / "bundle"),
            "--manifest",
            str(self.repo / "manifest.json"),
        )
        self.assertEqual(completed.returncode, 2)

    def test_check_reports_drift(self) -> None:
        self.write_inputs()
        out = self.repo / "evidence/roadmap-bundle.json"
        args = ["--input", "wast=evidence/wast-summary.json"]
        self.assertEqual(self.run_tool(*args, "--out", str(out)).returncode, 0)
        tampered = json.loads(out.read_text(encoding="utf-8"))
        tampered["commit"] = "f" * 40
        out.write_text(json.dumps(tampered, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        checked = self.run_tool(*args, "--check", str(out))
        self.assertEqual(checked.returncode, 1)
        self.assertIn("bundle differs", checked.stderr)
        self.assertIn("line", checked.stderr)

    def test_check_missing_bundle_fails(self) -> None:
        self.write_inputs()
        checked = self.run_tool(
            "--input",
            "wast=evidence/wast-summary.json",
            "--check",
            str(self.repo / "evidence/absent.json"),
        )
        self.assertEqual(checked.returncode, 1)
        self.assertIn("cannot read bundle", checked.stderr)

    def test_usage_errors_exit_two(self) -> None:
        # argparse owns the mutually-exclusive destination requirement: exit 2.
        missing_destination = self.run_tool(
            "--input", "wast=evidence/wast-summary.json"
        )
        self.assertEqual(missing_destination.returncode, 2)

    def test_bad_input_exit_one(self) -> None:
        self.write_inputs()
        cases = [
            # `ID=PATH` is required; a bare token is a usage-shape failure.
            ["--input", "wast-noid"],
            # A well-formed pair pointing at an absent file is an input failure.
            ["--input", "wast=evidence/missing.json"],
        ]
        for args in cases:
            with self.subTest(args=args):
                completed = self.run_tool(*args, "--out", str(self.repo / "out.json"))
                self.assertEqual(completed.returncode, 1, completed.stderr)
                self.assertIn("evidence-bundle:", completed.stderr)

    def test_bad_commit_is_rejected(self) -> None:
        self.write_inputs()
        completed = subprocess.run(
            [
                sys.executable,
                str(TOOL),
                "--repo",
                str(self.repo),
                "--commit",
                "deadbeef",
                "--input",
                "wast=evidence/wast-summary.json",
                "--out",
                str(self.repo / "out.json"),
            ],
            check=False,
            capture_output=True,
            text=True,
        )
        self.assertEqual(completed.returncode, 1)
        self.assertIn("40-character lowercase hex SHA", completed.stderr)


if __name__ == "__main__":
    unittest.main()
