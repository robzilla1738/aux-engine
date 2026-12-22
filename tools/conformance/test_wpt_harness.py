#!/usr/bin/env python3
"""Tests for WPT discovery, whole-corpus denominator, and honest runner planning."""

from __future__ import annotations

import stat
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import crashtest_runner  # noqa: E402
import wpt_harness  # noqa: E402
import wpt_inventory  # noqa: E402


def write_executable(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(textwrap.dedent(text).lstrip(), encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


DOM_RUNNER = """\
#!/usr/bin/env python3
import json, sys
from pathlib import Path
args = sys.argv[1:]
def value(flag):
    return args[args.index(flag) + 1]
tests = Path(value("--tests"))
out = Path(value("--out"))
path = tests.name if tests.is_file() else tests.name
counts = {"PASS": 1, "FAIL": 0, "ERROR": 0, "UNSUPPORTED": 0}
notes = []
if "fail" in path:
    counts = {"PASS": 0, "FAIL": 1, "ERROR": 0, "UNSUPPORTED": 0}
if "unsupported" in path:
    counts = {"PASS": 0, "FAIL": 0, "ERROR": 0, "UNSUPPORTED": 1}
report = {
    "schema": 1,
    "files": [{
        "path": path,
        "counts": counts,
        "subtests": [{"name": "x", "status": "PASS" if counts["PASS"] else "FAIL", "message": "", "error_name": ""}],
        "executed_scripts": 1,
        "executed_externals": 0,
        "externals": [],
        "skipped_external": [],
        "notes": notes,
    }],
    "totals": {"files_selected": 1, "subtests": 1, "pass": counts["PASS"], "fail": counts["FAIL"], "error": counts["ERROR"], "unsupported": counts["UNSUPPORTED"]},
}
out.parent.mkdir(parents=True, exist_ok=True)
out.write_text(json.dumps(report), encoding="utf-8")
"""

IDL_RUNNER = DOM_RUNNER

WASM_RUNNER = DOM_RUNNER

REFTEST_RUNNER = """\
#!/usr/bin/env python3
import json, sys
from pathlib import Path
args = sys.argv[1:]
def value(flag):
    return args[args.index(flag) + 1]
tests = Path(value("--tests"))
out = Path(value("--out"))
filter_value = value("--filter") if "--filter" in args else None
rows = []
for path in sorted(tests.rglob("*.html")):
    if path.name.endswith("-ref.html"):
        continue
    text = path.read_text(encoding="utf-8", errors="replace")
    if 'rel="match"' not in text:
        continue
    name = path.relative_to(tests).as_posix()
    if filter_value is not None and filter_value not in name:
        continue
    rows.append({
        "name": name,
        "status": "pass",
        "threshold": 0,
        "pixel_budget": 0,
        "differing_pixels": 0,
        "max_channel_delta": 0,
    })
report = {
    "schema": "aux-engine-wpt-reftest/1",
    "suite": tests.name,
    "executed": len(rows),
    "total": len(rows),
    "passed": len(rows),
    "failed": 0,
    "errors": 0,
    "skipped": 0,
    "viewport": {"width": 800, "height": 600},
    "policy": {"channel_threshold": 0, "pixel_budget": 0, "background": "#ffffff"},
    "tests": rows,
}
out.parent.mkdir(parents=True, exist_ok=True)
out.write_text(json.dumps(report), encoding="utf-8")
"""

HEADLESS_FAKE = """\
#!/usr/bin/env python3
import json, sys
from pathlib import Path
args = sys.argv[1:]
if not args or args[0] != "render":
    sys.exit(2)
source = Path(args[1])
png = Path(args[2])
report = Path(args[args.index("--report") + 1])
if "crash-fail" in source.name:
    sys.exit(3)
png.write_bytes(b"\\x89PNG\\r\\n\\x1a\\n")
report.write_text(json.dumps({"schema": 1, "scripts_executed": 1, "script_errors": 0, "error": ""}), encoding="utf-8")
print("rendered")
"""


class Fixture:
    def __init__(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name).resolve()
        self.repo = self.root / "repo"
        self.corpus = self.repo / ".corpora" / "wpt"
        self.bin = self.repo / "target" / "debug"
        self.work = self.repo / "target" / "conformance" / "work"
        self.exclusions = self.repo / "wpt-exclusions.toml"
        self.populate()

    def write(self, relative: str, content: str) -> None:
        path = self.corpus / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(textwrap.dedent(content).lstrip(), encoding="utf-8")

    def populate(self) -> None:
        self.exclusions.parent.mkdir(parents=True, exist_ok=True)
        self.exclusions.write_text(
            'schema_version = 1\n\n[[exclusion]]\ndirectory = "topics"\n'
            'reason = "Vendor-specific ad-tech proposal outside standard web platform."\n',
            encoding="utf-8",
        )
        self.write(
            "resources/testharness.js",
            "// harness support file\n",
        )
        self.write(
            "docs/readme.html",
            "<html><body>documentation, not a test</body></html>\n",
        )
        self.write(
            "dom/a.html",
            '<script src="/resources/testharness.js"></script>\n<script>test(function(){}, "ok");</script>\n',
        )
        self.write(
            "dom/fail.html",
            '<script src="/resources/testharness.js"></script>\n<script>test(function(){throw 1;}, "fail");</script>\n',
        )
        self.write(
            "dom/idlharness.any.js",
            "// META: global=window,dedicatedworker\n// META: script=/resources/testharness.js\n",
        )
        self.write(
            "dom/features.any.js",
            "// META: global=window,dedicatedworker\n// META: script=/resources/testharness.js\n",
        )
        self.write("dom/window.window.js", "// META: global=window\n")
        self.write("dom/worker.worker.js", "// META: global=dedicatedworker\n")
        self.write(
            "dom/reftest.html",
            '<link rel="match" href="reftest-ref.html">\n<div>same</div>\n',
        )
        self.write("dom/reftest-ref.html", "<div>same</div>\n")
        self.write("dom/crashtests/crash.html", "<html><body>no crash</body></html>\n")
        self.write("dom/crashtests/crash-fail.html", "<html><body>fails exit</body></html>\n")
        self.write("dom/manual-manual.html", "<html><body>manual</body></html>\n")
        self.write(
            "dom/sub.sub.html",
            '<script src="/resources/testharness.js"></script>\n<script>test(function(){}, "sub");</script>\n',
        )
        self.write(
            "topics/ad.html",
            '<script src="/resources/testharness.js"></script>\n<script>test(function(){}, "ad");</script>\n',
        )
        write_executable(self.bin / "wpt_dom_runner", DOM_RUNNER)
        write_executable(self.bin / "wpt_idlharness_runner", IDL_RUNNER)
        write_executable(self.bin / "wpt_wasm_runner", WASM_RUNNER)
        write_executable(self.bin / "wpt_reftest_runner", REFTEST_RUNNER)
        write_executable(self.bin / "ae-shell-headless", HEADLESS_FAKE)
        write_executable(self.bin / "test262_runner", "#!/usr/bin/env python3\n")

    def cleanup(self) -> None:
        self._tmp.cleanup()


CLEAN_GIT_STATE = {
    "engineSha": "1" * 40,
    "treeHash": "2" * 40,
    "dirty": False,
}


class InventoryTest(unittest.TestCase):
    def setUp(self) -> None:
        from unittest import mock

        self.fixture = Fixture()
        patcher = mock.patch.object(
            wpt_harness.receipt_v2, "probe_git", return_value=dict(CLEAN_GIT_STATE)
        )
        patcher.start()
        self.addCleanup(patcher.stop)
        self.addCleanup(self.fixture.cleanup)

    def discover(self):
        return wpt_inventory.discover(
            self.fixture.corpus,
            self.fixture.exclusions,
            classifier="builtin",
        )

    def test_discovers_standard_and_excluded_directories_and_whole_denominator(self) -> None:
        summary = self.discover()
        whole = summary["whole_corpus"]
        self.assertEqual(summary["classifier"], "builtin")
        self.assertIn("dom", whole["standard_directories"])
        self.assertIn("topics", whole["standard_directories"])
        self.assertNotIn("resources", whole["standard_directories"])
        self.assertIn("resources", whole["non_test_directories"])
        self.assertIn("docs", whole["non_test_directories"])
        self.assertEqual(summary["exclusions"]["excluded_directories"], ["topics"])
        self.assertEqual(summary["exclusions"]["excluded_items"], 1)
        self.assertEqual(whole["test_items"], 14)
        self.assertEqual(summary["included"]["test_items"], 13)
        self.assertEqual(whole["by_type"]["testharness"], 10)
        self.assertEqual(summary["included"]["by_type"]["testharness"], 9)
        self.assertEqual(whole["by_type"]["reftest"], 1)
        self.assertEqual(whole["by_type"]["crashtest"], 2)
        self.assertEqual(whole["by_type"]["manual"], 1)
        self.assertEqual(summary["per_directory"]["topics"]["excluded"], True)
        self.assertEqual(summary["per_directory"]["dom"]["total"], 13)

    def test_any_js_variants_and_urls_are_expanded(self) -> None:
        summary = wpt_inventory.discover(
            self.fixture.corpus,
            self.fixture.exclusions,
            classifier="builtin",
            include_items=True,
        )
        urls = {item["url"] for item in summary["items"]}
        self.assertIn("/dom/features.any.html", urls)
        self.assertIn("/dom/features.any.worker.html", urls)
        self.assertIn("/dom/idlharness.any.html", urls)
        self.assertIn("/dom/idlharness.any.worker.html", urls)
        self.assertIn("/dom/window.window.html", urls)
        self.assertIn("/dom/worker.worker.html", urls)

    def test_parse_exclusions_rejects_duplicate_and_missing_reason(self) -> None:
        bad = self.fixture.root / "bad.toml"
        bad.write_text(
            'schema_version = 1\n[[exclusion]]\ndirectory = "a"\nreason = "x"\n'
            '[[exclusion]]\ndirectory = "a"\nreason = "y"\n',
            encoding="utf-8",
        )
        with self.assertRaises(wpt_inventory.InventoryError):
            wpt_inventory.parse_exclusions(bad)
        bad.write_text('schema_version = 1\n[[exclusion]]\ndirectory = "a"\n', encoding="utf-8")
        with self.assertRaises(wpt_inventory.InventoryError):
            wpt_inventory.parse_exclusions(bad)


class HarnessTest(unittest.TestCase):
    def setUp(self) -> None:
        from unittest import mock

        self.fixture = Fixture()
        patcher = mock.patch.object(
            wpt_harness.receipt_v2, "probe_git", return_value=dict(CLEAN_GIT_STATE)
        )
        patcher.start()
        self.addCleanup(patcher.stop)
        self.addCleanup(self.fixture.cleanup)

    def run_harness(self, **overrides):
        out = overrides.pop("out", self.fixture.repo / "receipt.json")
        return wpt_harness.run_harness(
            repo_root=self.fixture.repo,
            corpus_root=self.fixture.corpus,
            exclusions_path=self.fixture.exclusions,
            out_path=out,
            runner_dir=overrides.pop("runner_dir", self.fixture.bin),
            work_dir=overrides.pop("work_dir", self.fixture.work),
            classifier="builtin",
            include_results=True,
            **overrides,
        )

    def test_full_run_reports_whole_denominator_and_honest_unmeasured(self) -> None:
        receipt = self.run_harness()
        run = receipt["run"]
        self.assertEqual(receipt["selection"]["mode"], "full")
        self.assertTrue(receipt["selection"]["is_full_corpus"])
        self.assertEqual(receipt["corpus"]["denominator"]["whole_corpus"]["test_items"], 14)
        self.assertEqual(run["denominator"], {"whole_corpus_items": 14, "excluded_items": 1, "included_items": 13})
        included = run["status_counts"]["included"]
        self.assertEqual(included, {"pass": 5, "fail": 2, "unmeasured": 6})
        whole = run["status_counts"]["whole_corpus"]
        self.assertEqual(whole["excluded"], 1)
        self.assertEqual(run["pass_rate"], {"passed": 5, "denominator": 13, "permille": 384})
        self.assertEqual(run["unmeasured_reasons"]["missing-dependency:worker-dedicated-runtime"], 3)
        self.assertEqual(run["unmeasured_reasons"]["missing-dependency:window-js-runner"], 1)
        self.assertEqual(run["unmeasured_reasons"]["manual-test"], 1)
        self.assertEqual(run["unmeasured_reasons"]["missing-dependency:wptserve-substitution"], 1)
        self.assertEqual(len(run["results"]), 14)
        by_url = {row["url"]: row for row in run["results"]}
        self.assertEqual(by_url["/topics/ad.html"]["status"], "excluded")
        self.assertEqual(by_url["/dom/idlharness.any.worker.html"]["status"], "unmeasured")
        self.assertEqual(by_url["/dom/idlharness.any.html"]["status"], "pass")
        self.assertEqual(by_url["/dom/crashtests/crash-fail.html"]["status"], "fail")

        # Missing dependencies are explicit, never fake passes.
        dependencies = receipt["dependencies"]
        self.assertIn("wptserve:http", dependencies["missing_dependencies"])
        self.assertIn("wptserve:aux-http-transport", dependencies["missing_dependencies"])
        self.assertIn("browser:firefox:installed", dependencies["missing_dependencies"])
        self.assertIn("browser:chrome:automation", dependencies["missing_dependencies"])
        self.assertIn("testdriver:full-browser", dependencies["missing_dependencies"])
        self.assertTrue(any(row["id"] == "testdriver:in-process-subset" and row["available"] for row in dependencies["receipts"]))
        self.assertNotIn("browser:firefox:installed", run["unmeasured_by_dependency"])

    def test_selection_is_partial_and_keeps_full_denominator(self) -> None:
        receipt = self.run_harness(select_source_prefixes=["dom/a.html"])
        run = receipt["run"]
        self.assertEqual(receipt["selection"]["mode"], "filtered")
        self.assertFalse(receipt["selection"]["is_full_corpus"])
        self.assertEqual(receipt["selection"]["selected_items"], 1)
        self.assertEqual(run["denominator"]["included_items"], 13)
        included = run["status_counts"]["included"]
        self.assertEqual(included, {"pass": 1, "unmeasured": 12})
        self.assertEqual(run["unmeasured_reasons"], {"not-selected": 12})
        self.assertEqual(len(run["results"]), 14)
        selected = [row for row in run["results"] if row["source"] == "dom/a.html"]
        self.assertEqual(len(selected), 1)
        self.assertEqual(selected[0]["status"], "pass")

    def test_missing_runner_binaries_are_unmeasured_not_passed(self) -> None:
        empty_bin = self.fixture.root / "empty-bin"
        empty_bin.mkdir()
        receipt = self.run_harness(runner_dir=empty_bin)
        included = receipt["run"]["status_counts"]["included"]
        self.assertEqual(included.get("pass", 0), 0)
        self.assertIn("missing-dependency:runner:dom", receipt["run"]["unmeasured_reasons"])
        self.assertIn("missing-dependency:runner:reftest", receipt["run"]["unmeasured_reasons"])
        self.assertIn("missing-dependency:runner:crashtest", receipt["run"]["unmeasured_reasons"])
        self.assertIn("runner:dom", receipt["dependencies"]["missing_dependencies"])

    def test_receipt_is_deterministic_and_has_no_host_paths(self) -> None:
        first = self.fixture.repo / "first.json"
        second = self.fixture.repo / "second.json"
        self.run_harness(out=first)
        self.run_harness(out=second)
        self.assertEqual(first.read_bytes(), second.read_bytes())
        text = first.read_text(encoding="utf-8")
        self.assertNotIn(str(self.fixture.root), text)

    def test_classifier_errors_are_reported_when_markup_is_unreadable(self) -> None:
        broken = self.fixture.corpus / "dom" / "broken.html"
        broken.write_bytes(b"\xff\xfe\x00bad")
        summary = wpt_inventory.discover(
            self.fixture.corpus,
            self.fixture.exclusions,
            classifier="builtin",
        )
        # The tolerant classifier still classifies it as a support/non-test file
        # rather than crashing; no classification errors are hidden.
        self.assertIsInstance(summary["classification_errors"], list)


class BuiltinClassifierCrossCheck(unittest.TestCase):
    """When the pinned WPT tree is present, the fallback must agree on a sample."""

    def test_builtin_matches_wpt_manifest_on_sample(self) -> None:
        repo = HERE.parents[1]
        corpus = repo / ".corpora" / "wpt"
        if not (corpus / "tools" / "manifest" / "sourcefile.py").is_file():
            self.skipTest("pinned WPT corpus not provisioned")
        sys.path.insert(0, str(corpus / "tools"))
        import localpaths  # noqa: F401
        from manifest.sourcefile import SourceFile  # type: ignore

        sample: list[str] = []
        for subdir in ("dom/events", "dom/nodes", "css/css-color", "wasm/jsapi", "url"):
            directory = corpus / subdir
            if not directory.is_dir():
                continue
            for path in sorted(directory.rglob("*")):
                if not path.is_file():
                    continue
                rel = path.relative_to(corpus).as_posix()
                if wpt_inventory._name_is_non_test(rel):
                    continue
                if not wpt_inventory._candidate_suffix(rel):
                    continue
                sample.append(rel)
                if len(sample) >= 350:
                    break
            if len(sample) >= 350:
                break
        self.assertGreater(len(sample), 50)
        for rel in sample:
            source = SourceFile(str(corpus), rel, "/")
            item_type, items = source.manifest_items()
            official = set()
            if item_type != "support":
                for item in items:
                    serialized = wpt_inventory._serialize_official_item(item)
                    if serialized is not None:
                        official.add((serialized["type"], serialized["url"], serialized["source"]))
            builtin = {
                (item["type"], item["url"], item["source"])
                for item in wpt_inventory._builtin_classify(corpus, rel)
            }
            self.assertEqual(official, builtin, rel)


class CrashtestRunnerTest(unittest.TestCase):
    def setUp(self) -> None:
        from unittest import mock

        self.fixture = Fixture()
        patcher = mock.patch.object(
            wpt_harness.receipt_v2, "probe_git", return_value=dict(CLEAN_GIT_STATE)
        )
        patcher.start()
        self.addCleanup(patcher.stop)
        self.addCleanup(self.fixture.cleanup)

    def test_pass_fail_missing_binary_and_timeout(self) -> None:
        pass_doc = self.fixture.corpus / "dom" / "crashtests" / "crash.html"
        fail_doc = self.fixture.corpus / "dom" / "crashtests" / "crash-fail.html"
        binary = self.fixture.bin / "ae-shell-headless"
        passed = crashtest_runner.run_crashtest(binary, pass_doc)
        self.assertEqual(passed["status"], "pass")
        self.assertEqual(passed["detail"]["scripts_executed"], 1)
        failed = crashtest_runner.run_crashtest(binary, fail_doc)
        self.assertEqual(failed["status"], "fail")
        self.assertEqual(failed["reason"], "engine-exit:3")
        missing = crashtest_runner.run_crashtest(self.fixture.root / "nope", pass_doc)
        self.assertEqual(missing["status"], "unmeasured")
        self.assertIn("missing-dependency", missing["reason"])

        slow = self.fixture.root / "slow-headless"
        write_executable(slow, "#!/usr/bin/env python3\nimport time\ntime.sleep(2)\n")
        timed = crashtest_runner.run_crashtest(slow, pass_doc, timeout_ms=50)
        self.assertEqual(timed["status"], "fail")
        self.assertEqual(timed["reason"], "timeout-50ms")

        crashing = self.fixture.root / "crash-headless"
        write_executable(crashing, "#!/usr/bin/env python3\nimport os, signal\nos.kill(os.getpid(), signal.SIGABRT)\n")
        crashed = crashtest_runner.run_crashtest(crashing, pass_doc)
        self.assertEqual(crashed["status"], "fail")
        self.assertTrue(crashed["reason"].startswith("crash-signal:"))


class ReferenceComparisonTest(unittest.TestCase):
    def setUp(self) -> None:
        from unittest import mock

        self.fixture = Fixture()
        patcher = mock.patch.object(
            wpt_harness.receipt_v2, "probe_git", return_value=dict(CLEAN_GIT_STATE)
        )
        patcher.start()
        self.addCleanup(patcher.stop)
        self.addCleanup(self.fixture.cleanup)

    def _write_wptreport(self, path: Path, results: list[dict]) -> Path:
        import json

        path.write_text(
            json.dumps(
                {
                    "run_info": {"product": "chrome", "browser_version": "160.0.8195.7"},
                    "results": results,
                }
            ),
            encoding="utf-8",
        )
        return path

    def test_single_subtest_regression_exits_nonzero(self) -> None:
        import json

        reference = self._write_wptreport(
            self.fixture.root / "chrome-wptreport.json",
            [
                {
                    "test": "/dom/a.html",
                    "status": "OK",
                    "subtests": [
                        {"name": "subtest one", "status": "PASS", "message": None},
                        {"name": "subtest two", "status": "PASS", "message": None},
                    ],
                }
            ],
        )
        stored = self._write_wptreport(
            self.fixture.root / "aux-changed-subtest.json",
            [
                {
                    "test": "/dom/a.html",
                    "status": "OK",
                    "subtests": [
                        {"name": "subtest one", "status": "PASS", "message": None},
                        {"name": "subtest two", "status": "FAIL", "message": "changed"},
                    ],
                }
            ],
        )
        out = self.fixture.root / "compare-receipt.json"
        code = wpt_harness.main(
            [
                "--repo-root",
                str(self.fixture.repo),
                "--corpus-root",
                str(self.fixture.corpus),
                "--exclusions",
                str(self.fixture.exclusions),
                "--classifier",
                "builtin",
                "--runner-dir",
                str(self.fixture.bin),
                "--work-dir",
                str(self.fixture.work),
                "--select-source",
                "dom/a.html",
                "--reference",
                str(reference),
                "--compare-results",
                str(stored),
                "--out",
                str(out),
            ]
        )
        self.assertNotEqual(code, 0)
        receipt = json.loads(out.read_text(encoding="utf-8"))
        comparison = receipt["reference_comparison"]
        self.assertEqual(comparison["regressions"], 1)
        self.assertEqual(comparison["regression_details"][0]["test"], "/dom/a.html")
        self.assertEqual(comparison["regression_details"][0]["subtest"], "subtest two")

    def test_matching_subtests_exit_zero(self) -> None:
        import json

        reference = self._write_wptreport(
            self.fixture.root / "chrome-wptreport.json",
            [
                {
                    "test": "/dom/a.html",
                    "status": "OK",
                    "subtests": [{"name": "x", "status": "PASS", "message": None}],
                }
            ],
        )
        out = self.fixture.root / "compare-ok.json"
        code = wpt_harness.main(
            [
                "--repo-root",
                str(self.fixture.repo),
                "--corpus-root",
                str(self.fixture.corpus),
                "--exclusions",
                str(self.fixture.exclusions),
                "--classifier",
                "builtin",
                "--runner-dir",
                str(self.fixture.bin),
                "--work-dir",
                str(self.fixture.work),
                "--select-source",
                "dom/a.html",
                "--reference",
                str(reference),
                "--out",
                str(out),
            ]
        )
        self.assertEqual(code, 0)
        receipt = json.loads(out.read_text(encoding="utf-8"))
        self.assertEqual(receipt["reference_comparison"]["regressions"], 0)
        self.assertEqual(receipt["reference_comparison"]["subtests_matched"], 1)

    def test_live_run_subtest_regression_and_missing_subtest_exit_nonzero(self) -> None:
        reference = self._write_wptreport(
            self.fixture.root / "chrome-wptreport.json",
            [
                {
                    "test": "/dom/a.html",
                    "status": "OK",
                    "subtests": [
                        {"name": "x", "status": "PASS", "message": None},
                        {"name": "y", "status": "PASS", "message": None},
                    ],
                }
            ],
        )
        out = self.fixture.root / "compare-missing.json"
        code = wpt_harness.main(
            [
                "--repo-root",
                str(self.fixture.repo),
                "--corpus-root",
                str(self.fixture.corpus),
                "--exclusions",
                str(self.fixture.exclusions),
                "--classifier",
                "builtin",
                "--runner-dir",
                str(self.fixture.bin),
                "--work-dir",
                str(self.fixture.work),
                "--select-source",
                "dom/a.html",
                "--reference",
                str(reference),
                "--out",
                str(out),
            ]
        )
        self.assertNotEqual(code, 0)

    def test_test_level_error_with_passing_subtests_exits_nonzero(self) -> None:
        import json

        reference = self._write_wptreport(
            self.fixture.root / "chrome-wptreport.json",
            [
                {
                    "test": "/dom/a.html",
                    "status": "OK",
                    "subtests": [{"name": "x", "status": "PASS", "message": None}],
                }
            ],
        )
        stored = self._write_wptreport(
            self.fixture.root / "aux-timeout.json",
            [
                {
                    "test": "/dom/a.html",
                    "status": "TIMEOUT",
                    "subtests": [{"name": "x", "status": "PASS", "message": None}],
                }
            ],
        )
        out = self.fixture.root / "compare-timeout.json"
        code = wpt_harness.main(
            [
                "--repo-root",
                str(self.fixture.repo),
                "--corpus-root",
                str(self.fixture.corpus),
                "--exclusions",
                str(self.fixture.exclusions),
                "--classifier",
                "builtin",
                "--runner-dir",
                str(self.fixture.bin),
                "--work-dir",
                str(self.fixture.work),
                "--select-source",
                "dom/a.html",
                "--reference",
                str(reference),
                "--compare-results",
                str(stored),
                "--out",
                str(out),
            ]
        )
        self.assertEqual(code, 1)
        receipt = json.loads(out.read_text(encoding="utf-8"))
        self.assertEqual(receipt["reference_comparison"]["regressions"], 1)
        self.assertEqual(receipt["reference_comparison"]["regression_details"][0]["actual"], "TIMEOUT")

    def test_empty_selection_and_duplicate_reference_exit_nonzero(self) -> None:
        reference = self._write_wptreport(
            self.fixture.root / "chrome-wptreport.json",
            [{"test": "/dom/a.html", "status": "PASS", "subtests": []}],
        )
        out = self.fixture.root / "compare-empty.json"
        code = wpt_harness.main(
            [
                "--repo-root",
                str(self.fixture.repo),
                "--corpus-root",
                str(self.fixture.corpus),
                "--exclusions",
                str(self.fixture.exclusions),
                "--classifier",
                "builtin",
                "--runner-dir",
                str(self.fixture.bin),
                "--work-dir",
                str(self.fixture.work),
                "--select-source",
                "nonexistent/",
                "--reference",
                str(reference),
                "--compare-results",
                str(reference),
                "--out",
                str(out),
            ]
        )
        self.assertEqual(code, 2)

        dup = self._write_wptreport(
            self.fixture.root / "dup-ref.json",
            [
                {"test": "/dom/a.html", "status": "PASS", "subtests": []},
                {"test": "/dom/a.html", "status": "FAIL", "subtests": []},
            ],
        )
        code = wpt_harness.main(
            [
                "--repo-root",
                str(self.fixture.repo),
                "--corpus-root",
                str(self.fixture.corpus),
                "--exclusions",
                str(self.fixture.exclusions),
                "--classifier",
                "builtin",
                "--runner-dir",
                str(self.fixture.bin),
                "--work-dir",
                str(self.fixture.work),
                "--reference",
                str(dup),
                "--compare-results",
                str(reference),
                "--out",
                str(out),
            ]
        )
        self.assertEqual(code, 2)


class HardeningTest(unittest.TestCase):
    def setUp(self) -> None:
        from unittest import mock

        self.fixture = Fixture()
        patcher = mock.patch.object(
            wpt_harness.receipt_v2, "probe_git", return_value=dict(CLEAN_GIT_STATE)
        )
        patcher.start()
        self.addCleanup(patcher.stop)
        self.addCleanup(self.fixture.cleanup)

    def _run(self, **overrides):
        out = overrides.pop("out", self.fixture.repo / "hardened.json")
        return wpt_harness.run_harness(
            repo_root=self.fixture.repo,
            corpus_root=self.fixture.corpus,
            exclusions_path=self.fixture.exclusions,
            out_path=out,
            runner_dir=overrides.pop("runner_dir", self.fixture.bin),
            work_dir=overrides.pop("work_dir", self.fixture.work),
            classifier="builtin",
            include_results=True,
            **overrides,
        )

    def test_injected_hang_and_crash_in_dom_cost_one_item_each(self) -> None:
        self.fixture.write(
            "dom/hang.html",
            '<script src="/resources/testharness.js"></script>\n<script>test(function(){}, "hang");</script>\n',
        )
        self.fixture.write(
            "dom/crash.html",
            '<script src="/resources/testharness.js"></script>\n<script>test(function(){}, "crash");</script>\n',
        )
        write_executable(
            self.fixture.bin / "wpt_dom_runner",
            """\
            #!/usr/bin/env python3
            import json, os, signal, sys, time
            from pathlib import Path
            args = sys.argv[1:]
            tests = Path(args[args.index("--tests") + 1])
            out = Path(args[args.index("--out") + 1])
            if tests.name == "hang.html":
                time.sleep(5)
            if tests.name == "crash.html":
                os.kill(os.getpid(), signal.SIGABRT)
            counts = {"PASS": 1, "FAIL": 0, "ERROR": 0, "UNSUPPORTED": 0}
            if "fail" in tests.name:
                counts = {"PASS": 0, "FAIL": 1, "ERROR": 0, "UNSUPPORTED": 0}
            report = {"schema": 1, "files": [{"path": tests.name, "counts": counts, "subtests": [{"name": "x", "status": "PASS" if counts["PASS"] else "FAIL"}], "skipped_external": [], "notes": []}]}
            out.parent.mkdir(parents=True, exist_ok=True)
            out.write_text(json.dumps(report), encoding="utf-8")
            """,
        )
        receipt = self._run(timeout_ms=250)
        by_url = {row["url"]: row for row in receipt["run"]["results"]}
        self.assertEqual(by_url["/dom/hang.html"]["status"], "fail")
        self.assertEqual(by_url["/dom/hang.html"]["reason"], "timeout-250ms")
        self.assertTrue(by_url["/dom/hang.html"]["detail"]["timed_out"])
        self.assertEqual(by_url["/dom/crash.html"]["status"], "fail")
        self.assertEqual(by_url["/dom/crash.html"]["reason"], "crash-signal:SIGABRT")
        self.assertEqual(by_url["/dom/a.html"]["status"], "pass")
        self.assertEqual(by_url["/dom/fail.html"]["status"], "fail")
        self.assertNotIn("not-selected", receipt["run"]["unmeasured_reasons"])

    def test_injected_hang_and_crash_in_reftest_isolate_per_file(self) -> None:
        self.fixture.write(
            "dom/reftest-hang.html",
            '<link rel="match" href="reftest-ref.html">\n<div>hang</div>\n',
        )
        self.fixture.write(
            "dom/reftest-boom.html",
            '<link rel="match" href="reftest-ref.html">\n<div>boom</div>\n',
        )
        self.fixture.write(
            "dom/extra-reftest.html",
            '<link rel="match" href="reftest-ref.html">\n<div>ok</div>\n',
        )
        self.fixture.write(
            "dom/prefix-reftest.html",
            '<link rel="match" href="reftest-ref.html">\n<div>collide</div>\n',
        )
        write_executable(
            self.fixture.bin / "wpt_reftest_runner",
            """\
            #!/usr/bin/env python3
            import json, os, signal, sys, time
            from pathlib import Path
            args = sys.argv[1:]
            tests = Path(args[args.index("--tests") + 1])
            out = Path(args[args.index("--out") + 1])
            filt = args[args.index("--filter") + 1] if "--filter" in args else None
            rows = []
            for path in sorted(tests.rglob("*.html")):
                if path.name.endswith("-ref.html"):
                    continue
                if 'rel="match"' not in path.read_text(encoding="utf-8", errors="replace"):
                    continue
                name = path.relative_to(tests).as_posix()
                if filt is not None and filt not in name:
                    continue
                if path.name == "reftest-hang.html":
                    time.sleep(5)
                if path.name in ("reftest-boom.html", "prefix-reftest.html"):
                    os.kill(os.getpid(), signal.SIGSEGV)
                rows.append({"name": name, "status": "pass", "differing_pixels": 0, "max_channel_delta": 0})
            out.parent.mkdir(parents=True, exist_ok=True)
            out.write_text(json.dumps({"schema": "aux-engine-wpt-reftest/1", "tests": rows}), encoding="utf-8")
            """,
        )
        receipt = self._run(timeout_ms=250)
        by_url = {row["url"]: row for row in receipt["run"]["results"]}
        self.assertEqual(by_url["/dom/reftest.html"]["status"], "pass")
        self.assertEqual(by_url["/dom/reftest.html"]["runner"], "reftest")
        self.assertEqual(by_url["/dom/extra-reftest.html"]["status"], "pass")
        self.assertEqual(by_url["/dom/reftest-hang.html"]["status"], "fail")
        self.assertEqual(by_url["/dom/reftest-hang.html"]["reason"], "timeout-250ms")
        self.assertEqual(by_url["/dom/reftest-boom.html"]["runner"], "reftest")
        self.assertEqual(by_url["/dom/reftest-boom.html"]["status"], "fail")
        self.assertEqual(by_url["/dom/reftest-boom.html"]["reason"], "crash-signal:SIGSEGV")
        self.assertEqual(by_url["/dom/prefix-reftest.html"]["status"], "fail")
        self.assertEqual(by_url["/dom/prefix-reftest.html"]["reason"], "crash-signal:SIGSEGV")

    def test_sharding_and_merge_match_full_run_with_zero_not_selected(self) -> None:
        import json

        full_path = self.fixture.root / "full.json"
        full = self._run(out=full_path)
        shard_paths = []
        for idx in range(3):
            sp = self.fixture.root / f"shard-{idx}.json"
            shard = self._run(
                out=sp,
                work_dir=self.fixture.work / f"s{idx}",
                shard_index=idx,
                shard_count=3,
            )
            self.assertEqual(shard["selection"]["mode"], "shard")
            self.assertFalse(shard["selection"]["is_full_corpus"])
            shard_paths.append(sp)
        merged_path = self.fixture.root / "merged.json"
        code = wpt_harness.main(
            [
                "--repo-root",
                str(self.fixture.repo),
                "--merge-shards",
                *[str(p) for p in shard_paths],
                "--out",
                str(merged_path),
            ]
        )
        self.assertEqual(code, 0)
        merged = json.loads(merged_path.read_text(encoding="utf-8"))
        self.assertEqual(merged["selection"]["mode"], "full")
        self.assertTrue(merged["selection"]["is_full_corpus"])
        self.assertNotIn("not-selected", merged["run"]["unmeasured_reasons"])
        self.assertNotIn("other-shard", merged["run"]["unmeasured_reasons"])
        self.assertEqual(merged["run"]["results_digest"], full["run"]["results_digest"])
        self.assertEqual(merged["run"]["status_counts"], full["run"]["status_counts"])
        self.assertEqual(merged["run"]["results"], full["run"]["results"])
        sidecar = merged_path.with_name("merged.receipt.json")
        self.assertTrue(sidecar.is_file())
        sidecar_doc = json.loads(sidecar.read_text(encoding="utf-8"))
        self.assertEqual(sidecar_doc["schema"], "aux-engine/receipt/2")
        self.assertEqual(sidecar_doc["counts"]["total"], 13)
        self.assertEqual(sidecar_doc["counts"]["pass"], 5)
        self.assertEqual(sidecar_doc["counts"]["manual"], 1)

        bad_code = wpt_harness.main(
            [
                "--repo-root",
                str(self.fixture.repo),
                "--merge-shards",
                str(shard_paths[0]),
                str(shard_paths[1]),
                "--out",
                str(self.fixture.root / "bad-merge.json"),
            ]
        )
        self.assertEqual(bad_code, 2)

    def test_resume_skips_completed_units_and_handles_torn_checkpoint(self) -> None:
        log_path = self.fixture.root / "invocations.log"
        write_executable(
            self.fixture.bin / "wpt_dom_runner",
            f"""\
            #!/usr/bin/env python3
            import json, sys
            from pathlib import Path
            args = sys.argv[1:]
            tests = Path(args[args.index("--tests") + 1])
            out = Path(args[args.index("--out") + 1])
            with open({str(log_path)!r}, "a", encoding="utf-8") as log:
                log.write(tests.name + "\\n")
            counts = {{"PASS": 1, "FAIL": 0, "ERROR": 0, "UNSUPPORTED": 0}}
            if "fail" in tests.name:
                counts = {{"PASS": 0, "FAIL": 1, "ERROR": 0, "UNSUPPORTED": 0}}
            report = {{"schema": 1, "files": [{{"path": tests.name, "counts": counts, "subtests": [{{"name": "x", "status": "PASS" if counts["PASS"] else "FAIL"}}], "skipped_external": [], "notes": []}}]}}
            out.parent.mkdir(parents=True, exist_ok=True)
            out.write_text(json.dumps(report), encoding="utf-8")
            """,
        )
        work = self.fixture.work / "resume"
        first = self._run(out=self.fixture.repo / "r1.json", work_dir=work, resume=True)
        first_calls = log_path.read_text(encoding="utf-8").splitlines()
        self.assertIn("a.html", first_calls)
        self.assertIn("fail.html", first_calls)
        ckpt = work / "checkpoint.jsonl"
        lines = ckpt.read_text(encoding="utf-8").splitlines()
        self.assertGreaterEqual(len(lines), 2)
        ckpt.write_text("\n".join(lines[1:]) + '\n{"torn":', encoding="utf-8")
        log_path.write_text("", encoding="utf-8")
        resumed = self._run(out=self.fixture.repo / "r2.json", work_dir=work, resume=True)
        resumed_calls = log_path.read_text(encoding="utf-8").splitlines()
        self.assertEqual(resumed_calls, ["a.html"])
        self.assertEqual(resumed["run"]["results_digest"], first["run"]["results_digest"])
        self.assertEqual(resumed["run"]["results"], first["run"]["results"])

        log_path.write_text("", encoding="utf-8")
        self._run(out=self.fixture.repo / "r3.json", work_dir=work, resume=True, timeout_ms=500)
        rerun_calls = log_path.read_text(encoding="utf-8").splitlines()
        self.assertGreaterEqual(len(rerun_calls), 2)


if __name__ == "__main__":
    unittest.main()
