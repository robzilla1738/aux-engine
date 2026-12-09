#!/usr/bin/env python3
"""Tests for the deterministic evidence bundle generator.

Run from the repository root:

    python3 -m unittest discover -s tools/evidence -p "test_*.py" -v

The fixtures under `tools/testing/fixtures/evidence/` are byte-shape samples of
the artifacts the conformance runs produce for `wast_runner`,
`html5lib_runner`, `wpt_dom_runner`, the `corpus_smoke wpt` ratchet outcome, and
`test262_runner`, so schema drift in those producers shows up here.
"""

from __future__ import annotations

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
            {"wast": 1, "html5lib": 1, "wpt": 2, "test262": 1},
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
        document = json.loads(out.read_text(encoding="utf-8"))
        self.assertEqual(len(document["inputs"]), 5)
        self.assertEqual(document["generator_version"], 2)
        self.assertTrue(out.read_text(encoding="utf-8").endswith("\n"))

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
