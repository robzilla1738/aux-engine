#!/usr/bin/env python3
"""Tests for deterministic failure-ranking input built from existing receipts."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import failure_ranking  # noqa: E402


def write_json(path: Path, document: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(document, indent=2), encoding="utf-8")


class RankingTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.repo = Path(self._tmp.name).resolve()
        evidence = self.repo / "evidence"
        write_json(
            evidence / "compat-lab" / "moonshot02-rc2-100-2026-12-17.json",
            {
                "schema": "aux-engine/compat-lab-report@1",
                "runLabel": "fixture",
                "engineSha": "a" * 40,
                "chromeVersion": "160.0.8195.7",
                "metrics": {"totalSites": 3},
                "rootCauseClusters": [
                    {"bucket": "healthy-or-minor-diff", "count": 1, "priorityCount": 0, "ownerHint": "render-eng"},
                    {"bucket": "svg-unsupported-elements", "count": 1, "priorityCount": 1, "ownerHint": "render-eng"},
                    {"bucket": "bot-challenge-or-auth-wall", "count": 1, "priorityCount": 0, "ownerHint": "external-gate"},
                ],
                "sites": [
                    {"id": "healthy", "priority": False, "primaryRootCauseBucket": "healthy-or-minor-diff"},
                    {"id": "svg-site", "priority": True, "primaryRootCauseBucket": "svg-unsupported-elements"},
                    {"id": "blocked-site", "priority": False, "primaryRootCauseBucket": "bot-challenge-or-auth-wall"},
                ],
            },
        )
        write_json(
            evidence / "wpt-dom-ranges-full.json",
            {
                "totals": {
                    "subtests": 100,
                    "pass": 10,
                    "fail": 80,
                    "error": 2,
                    "unsupported": 8,
                    "files_selected": 3,
                },
                "missing_apis": [{"name": "Range.isPointInRange", "occurrences": 4}],
            },
        )
        write_json(
            evidence / "wpt-dom-ranges-toplevel-testharness.json",
            {
                "totals": {
                    "subtests": 100,
                    "pass": 12,
                    "fail": 80,
                    "error": 2,
                    "unsupported": 6,
                }
            },
        )
        write_json(
            evidence / "wpt-dom-lists-full.json",
            {"totals": {"subtests": 10, "pass": 10, "fail": 0, "error": 0, "unsupported": 0}},
        )
        write_json(
            evidence / "moonshot04" / "idl-4-after-selection.json",
            {
                "totals": {
                    "subtests": 50,
                    "pass": 40,
                    "fail": 8,
                    "error": 0,
                    "unsupported": 2,
                    "files_selected": 2,
                },
                "missing_interfaces": ["Foo"],
            },
        )
        write_json(
            evidence / "moonshot04" / "idl-4-after-html-dom.json",
            {
                "totals": {
                    "subtests": 20,
                    "pass": 20,
                    "fail": 0,
                    "error": 0,
                    "unsupported": 0,
                }
            },
        )
        write_json(
            evidence / "wpt-html-dom-reflection-forms.json",
            {
                "totals": {
                    "subtests": 40,
                    "pass": 10,
                    "fail": 30,
                    "error": 0,
                    "unsupported": 0,
                    "files_selected": 1,
                }
            },
        )
        write_json(
            evidence / "reftests" / "css-color.json",
            {"suite": "css-color", "total": 5, "passed": 4, "failed": 0, "errors": 0, "skipped": 1},
        )
        write_json(
            evidence / "test262-full-2026-12-19-tier2.json",
            {
                "case_count": 4,
                "tiers": {
                    "tier2-fast-optimizing-jit": {
                        "passed": 2,
                        "total": 4,
                        "harness_errors": 0,
                    }
                },
                "case_results": {
                    "a.js": {"tier2-fast-optimizing-jit": "emitted"},
                    "b.js": {"tier2-fast-optimizing-jit": "emitted"},
                    "c.js": {"tier2-fast-optimizing-jit": "failed"},
                    "d.js": {"tier2-fast-optimizing-jit": "unavailable"},
                },
            },
        )

    def test_ranking_combines_tests_and_sites_and_prefers_full_wpt_receipt(self) -> None:
        ranking = failure_ranking.build_ranking(self.repo)
        rows = {row["id"]: row for row in ranking["rows"]}
        self.assertEqual(len(ranking["inputs"]), 8)
        self.assertEqual(rows["wpt-dom:ranges"]["tests_blocked"], 90)
        self.assertEqual(rows["wpt-dom:ranges"]["tests_failing"], 82)
        self.assertEqual(rows["wpt-dom:ranges"]["tests_unsupported"], 8)
        self.assertEqual(rows["wpt-dom:ranges"]["evidence"], ["evidence/wpt-dom-ranges-full.json"])
        self.assertNotIn("wpt-dom:lists", rows)
        self.assertEqual(rows["wpt-idlharness:dom-idlharness-14-files"]["tests_blocked"], 10)
        self.assertNotIn("wpt-idlharness:html-dom-idlharness", rows)
        self.assertEqual(rows["wpt-html-reflection:forms"]["tests_blocked"], 30)
        self.assertEqual(rows["wpt-reftest:css-color"]["tests_blocked"], 1)
        self.assertEqual(rows["test262:test262-full-2026-12-19-tier2"]["tests_blocked"], 2)
        self.assertEqual(rows["test262:test262-full-2026-12-19-tier2"]["tests_failing"], 1)
        self.assertEqual(rows["compat-lab:svg-unsupported-elements"]["sites_blocked"], 1)
        self.assertEqual(rows["compat-lab:svg-unsupported-elements"]["priority_sites_blocked"], 1)
        self.assertEqual(rows["compat-lab:svg-unsupported-elements"]["detail"]["blocked_site_ids"], ["svg-site"])
        self.assertNotIn("compat-lab:healthy-or-minor-diff", rows)
        # Primary sort prioritizes blocked sites first.
        self.assertEqual(ranking["rows"][0]["id"], "compat-lab:bot-challenge-or-auth-wall")
        self.assertEqual(ranking["rows"][1]["id"], "compat-lab:svg-unsupported-elements")
        # Component ranks are present and independent.
        tests_sorted = sorted(ranking["rows"], key=lambda row: row["rank_by_tests"])
        self.assertEqual(tests_sorted[0]["id"], "wpt-dom:ranges")
        sites_sorted = sorted(ranking["rows"], key=lambda row: row["rank_by_sites"])
        self.assertIn(sites_sorted[0]["id"], {"compat-lab:bot-challenge-or-auth-wall", "compat-lab:svg-unsupported-elements"})
        for row in ranking["rows"]:
            self.assertIn("rank", row)
            self.assertIn("rank_by_tests", row)
            self.assertIn("rank_by_sites", row)

    def test_output_is_deterministic_and_has_no_host_paths(self) -> None:
        first = failure_ranking.build_ranking(self.repo)
        second = failure_ranking.build_ranking(self.repo)
        first_text = json.dumps(first, indent=2, sort_keys=True) + "\n"
        second_text = json.dumps(second, indent=2, sort_keys=True) + "\n"
        self.assertEqual(first_text, second_text)
        self.assertNotIn(str(self.repo), first_text)
        for item in first["inputs"]:
            self.assertEqual(len(item["sha256"]), 64)
        self.assertEqual(len(first["inputs_sha256"]), 64)

    def test_cli_writes_ranking(self) -> None:
        out = self.repo / "rank.json"
        status = failure_ranking.main(["--repo-root", str(self.repo), "--out", str(out)])
        self.assertEqual(status, 0)
        document = json.loads(out.read_text(encoding="utf-8"))
        self.assertEqual(document["schema"], failure_ranking.SCHEMA)

    def _wpt_full_suite_doc(self, **overrides: object) -> dict[str, object]:
        doc: dict[str, object] = {
            "schema": "aux-engine/conformance/wpt-full-suite/1",
            "run": {
                "denominator": {
                    "whole_corpus_items": 21,
                    "excluded_items": 2,
                    "included_items": 19,
                },
                "by_directory": {
                    "css": {
                        "excluded": False,
                        "total": 10,
                        "statuses": {
                            "pass": 2,
                            "fail": 3,
                            "timeout": 1,
                            "crash": 1,
                            "unmeasured": 3,
                        },
                        "unmeasured_reasons": {"missing-dependency:window-js-runner": 3},
                    },
                    "dom": {
                        "excluded": False,
                        "total": 5,
                        "statuses": {"pass": 5},
                        "unmeasured_reasons": {},
                    },
                    "fetch": {
                        "excluded": False,
                        "total": 4,
                        "statuses": {"unmeasured": 4},
                        "unmeasured_reasons": {"missing-dependency:https-server": 4},
                    },
                    "tools": {
                        "excluded": True,
                        "total": 2,
                        "statuses": {"excluded": 2},
                        "unmeasured_reasons": {},
                    },
                },
            },
        }
        doc.update(overrides)
        return doc

    def test_wpt_full_suite_ranks_directories_and_never_hides_unmeasured(self) -> None:
        report_path = self.repo / "evidence" / "wpt-full-suite-2026-12-22.json"
        write_json(report_path, self._wpt_full_suite_doc())
        write_json(
            self.repo / "evidence" / "wpt-full-suite-2026-12-22.receipt.json",
            {"schema": "aux-engine/receipt/2"},
        )
        ranking = failure_ranking.build_ranking(self.repo)
        rows = {row["id"]: row for row in ranking["rows"]}
        self.assertEqual(rows["wpt-full-suite:css"]["tests_total"], 10)
        self.assertEqual(rows["wpt-full-suite:css"]["tests_passed"], 2)
        self.assertEqual(rows["wpt-full-suite:css"]["tests_blocked"], 8)
        self.assertEqual(rows["wpt-full-suite:css"]["tests_failing"], 5)
        self.assertEqual(rows["wpt-full-suite:css"]["tests_unsupported"], 3)
        self.assertEqual(rows["wpt-full-suite:fetch"]["tests_blocked"], 4)
        self.assertEqual(rows["wpt-full-suite:fetch"]["tests_unsupported"], 4)
        self.assertNotIn("wpt-full-suite:dom", rows)
        self.assertNotIn("wpt-full-suite:tools", rows)
        self.assertLess(
            rows["wpt-full-suite:css"]["rank_by_tests"],
            rows["wpt-full-suite:fetch"]["rank_by_tests"],
        )
        input_paths = {item["path"] for item in ranking["inputs"]}
        self.assertIn("evidence/wpt-full-suite-2026-12-22.json", input_paths)
        self.assertNotIn("evidence/wpt-full-suite-2026-12-22.receipt.json", input_paths)

    def test_wpt_full_suite_negative_controls_reject_inconsistent_counts(self) -> None:
        report_path = self.repo / "evidence" / "wpt-full-suite-bad.json"

        bad_sum = self._wpt_full_suite_doc()
        bad_sum["run"]["by_directory"]["css"]["total"] = 99  # type: ignore[index]
        write_json(report_path, bad_sum)
        with self.assertRaises(failure_ranking.RankingError):
            failure_ranking.build_ranking(self.repo, wpt_report=report_path)

        bad_schema = self._wpt_full_suite_doc(schema="aux-engine/wrong/1")
        write_json(report_path, bad_schema)
        with self.assertRaises(failure_ranking.RankingError):
            failure_ranking.build_ranking(self.repo, wpt_report=report_path)

        bad_neg = self._wpt_full_suite_doc()
        bad_neg["run"]["by_directory"]["fetch"]["statuses"]["unmeasured"] = -1  # type: ignore[index]
        write_json(report_path, bad_neg)
        with self.assertRaises(failure_ranking.RankingError):
            failure_ranking.build_ranking(self.repo, wpt_report=report_path)

        bad_denom = self._wpt_full_suite_doc()
        bad_denom["run"]["denominator"]["included_items"] = 18  # type: ignore[index]
        write_json(report_path, bad_denom)
        with self.assertRaises(failure_ranking.RankingError):
            failure_ranking.build_ranking(self.repo, wpt_report=report_path)

        missing = self.repo / "evidence" / "does-not-exist.json"
        status = failure_ranking.main(
            ["--repo-root", str(self.repo), "--wpt-report", str(missing), "--out", str(self.repo / "out.json")]
        )
        self.assertEqual(status, 2)


if __name__ == "__main__":
    unittest.main()
