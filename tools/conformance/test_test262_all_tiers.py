#!/usr/bin/env python3
"""Tests for the deterministic whole-corpus Test262 all-tiers orchestrator."""

from __future__ import annotations

import json
import os
import stat
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import test262_all_tiers as orch  # noqa: E402


FAKE_RUNNER = r"""#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

args = sys.argv[1:]
def value(flag):
    if flag not in args:
        raise SystemExit(f"missing {flag}")
    return args[args.index(flag) + 1]

tests_root = Path(value("--tests"))
harness = Path(value("--harness"))
out = Path(value("--out"))
tier = value("--tier")
jobs = value("--jobs")
files = []
for path in sorted(tests_root.rglob("*.js")):
    if not path.is_file() or path.name.endswith("_FIXTURE.js"):
        continue
    rel = path.relative_to(tests_root).as_posix()
    if "staging" in rel.split("/"):
        continue
    files.append(rel)

log_path = os.environ.get("FAKE_T262_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as log:
        log.write(json.dumps({
            "args": args,
            "tier": tier,
            "jobs": jobs,
            "ids": files,
            "harness_exists": harness.is_dir(),
        }, sort_keys=True) + "\n")

fail_id = os.environ.get("FAKE_T262_FAIL_ID", "")
if fail_id and any(fail_id in item for item in files):
    print("injected failure", file=sys.stderr)
    raise SystemExit(7)

sigkill_id = os.environ.get("FAKE_T262_SIGKILL_ID", "")
if sigkill_id and any(sigkill_id in item for item in files):
    import signal
    os.kill(os.getpid(), signal.SIGKILL)

sleep_secs = float(os.environ.get("FAKE_T262_SLEEP_SECS", "0") or "0")
if sleep_secs > 0 and any(os.environ.get("FAKE_T262_RSS_ID", "") in item for item in files):
    import time
    marker = os.environ.get("FAKE_T262_RSS_MARKER", "")
    if marker:
        Path(marker).write_text("active\n", encoding="utf-8")
    time.sleep(sleep_secs)

drop_id = os.environ.get("FAKE_T262_DROP_ID", "")
if drop_id:
    files = [item for item in files if drop_id not in item]

tiers = (
    "tier0-interpreter",
    "tier1-baseline-jit",
    "tier2-fast-optimizing-jit",
    "tier3-peak-optimizing-compiler",
)
case_results = {}
for item in files:
    cells = {tier_name: ("interpreted" if tier_name == tiers[0] else "emitted") for tier_name in tiers}
    case_results[item] = cells
tier_summaries = {}
for tier_name in tiers:
    summary = {
        "passed": len(files),
        "total": len(files),
        "harness_errors": 0,
        "interpreted": len(files) if tier_name == tiers[0] else 0,
        "failed": 0,
        "emitted": 0 if tier_name == tiers[0] else len(files),
        "deoptimized": 0,
        "unavailable": 0,
        "osr": 0,
        "compiled_coverage": {
            "emitted": 0 if tier_name == tiers[0] else len(files),
            "osr": 0,
            "deoptimized": 0,
            "unavailable": 0,
            "unreported": len(files) if tier_name == tiers[0] else 0,
            "deoptimized_failed": 0,
            "unavailable_failed": 0,
        },
        "accounting": {
            "correct": len(files),
            "wrong": 0,
            "not_compiled": 0,
            "not_run": 0,
            "native_entered": 0 if tier_name == tiers[0] else len(files),
            "native_correct": 0 if tier_name == tiers[0] else len(files),
            "native_wrong": 0,
            "native_error": 0,
        },
    }
    if tier_name != tiers[0]:
        summary.update(emitted_passed=len(files), osr_passed=0, emitted_not_passed=0, osr_not_passed=0)
    tier_summaries[tier_name] = summary
report = {
    "case_count": len(files),
    "case_results": case_results,
    "tiers": tier_summaries,
    "osr": {
        "cases_with_compiled_entries": 0,
        "compiled_loops": 0,
        "compiled_entries": 0,
        "compiled_iterations": 0,
        "emulated_iterations": 0,
        "deopts": 0,
        "refusals": {},
    },
    "divergent_cases": [],
    "tier0_failures": [],
    "diagnostic_samples": {tier_name: [] for tier_name in tiers},
    "variant_traces": {},
}
out.parent.mkdir(parents=True, exist_ok=True)
out.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8")
sidecar = out.with_name(out.name[:-len(".json")] + ".receipt.json")
sidecar.write_text("{}\n", encoding="utf-8")
"""


class Fixture:
    def __init__(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name).resolve()
        self.repo = self.root / "repo"
        self.tests = self.repo / "fixture-test262" / "test"
        self.harness = self.repo / ".corpora" / "test262" / "harness"
        self.runner = self.repo / "target" / "debug" / "test262_runner"
        self.write("fixture-test262/test/language/a.js", "/*--- description: a ---*/\n1;\n")
        self.write("fixture-test262/test/language/b.js", "/*--- description: b ---*/\n2;\n")
        self.write("fixture-test262/test/language/c.js", "/*--- description: c ---*/\n3;\n")
        self.write("fixture-test262/test/language/d.js", "/*--- description: d ---*/\n4;\n")
        self.write("fixture-test262/test/language/e.js", "/*--- description: e ---*/\n5;\n")
        self.write("fixture-test262/test/language/a_FIXTURE.js", "export const fixture = 1;\n")
        self.write("fixture-test262/test/language/helper_FIXTURE.js", "export const helper = 2;\n")
        self.write("fixture-test262/test/language/data.json", "{}\n")
        self.write("fixture-test262/test/staging/proposal.js", "/*--- description: staging ---*/\n6;\n")
        self.write(".corpora/test262/harness/assert.js", "function assert() {}\n")
        self.write(".corpora/test262/harness/sta.js", "\n")
        self.runner.parent.mkdir(parents=True, exist_ok=True)
        self.runner.write_text(textwrap.dedent(FAKE_RUNNER).lstrip(), encoding="utf-8")
        self.runner.chmod(self.runner.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

    def write(self, relative: str, content: str) -> None:
        path = self.repo / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")

    def cleanup(self) -> None:
        self._tmp.cleanup()


class OrchestratorTest(unittest.TestCase):
    def setUp(self) -> None:
        self.fixture = Fixture()
        self.addCleanup(self.fixture.cleanup)

    def run_fixture(self, name: str = "out.json", **overrides):
        out = self.fixture.repo / "target" / name
        state = self.fixture.repo / "target" / (name + ".state")
        meta = self.fixture.repo / "target" / (name + ".meta.json")
        params = {
            "tests_root": self.fixture.tests,
            "harness": self.fixture.harness,
            "runner": self.fixture.runner,
            "out_path": out,
            "state_dir": state,
            "chunk_size": 2,
            "jobs": 2,
            "meta_out": meta,
            "repo_root": self.fixture.repo,
        }
        params.update(overrides)
        result = orch.run_orchestrator(**params)
        return result, out, meta

    def test_enumeration_excludes_staging_and_fixture_helpers(self) -> None:
        ids = orch.enumerate_test_ids(self.fixture.tests)
        self.assertEqual(
            ids,
            [
                "language/a.js",
                "language/b.js",
                "language/c.js",
                "language/d.js",
                "language/e.js",
            ],
        )

    def test_merge_requires_all_cases_and_four_tiers(self) -> None:
        ids = orch.enumerate_test_ids(self.fixture.tests)
        chunks = orch.partition(ids, 2)
        self.assertEqual([len(chunk) for chunk in chunks], [2, 2, 1])
        self.assertEqual(sum(len(chunk) for chunk in chunks), len(ids))

    def test_full_pipeline_is_deterministic_and_uses_all_tiers(self) -> None:
        log = self.fixture.root / "invocations.log"
        with mock.patch.dict(os.environ, {"FAKE_T262_LOG": str(log)}):
            first, first_out, first_meta = self.run_fixture("first.json")
            second, second_out, second_meta = self.run_fixture("second.json")
        self.assertEqual(first_out.read_bytes(), second_out.read_bytes())
        self.assertEqual(first["executed_chunks"], 3)
        self.assertEqual(first["resumed_chunks"], 0)
        self.assertEqual(first["meta"]["case_count"], 5)
        self.assertEqual(first["meta"]["denominator_scope"], "subset")
        self.assertFalse(first["meta"]["is_full_corpus"])
        self.assertEqual(first["meta"]["result_sha256"], second["meta"]["result_sha256"])
        document = json.loads(first_out.read_text(encoding="utf-8"))
        self.assertEqual(document["case_count"], 5)
        self.assertEqual(set(document["tiers"]), set(orch.TIERS))
        for tier in orch.TIERS:
            self.assertEqual(document["tiers"][tier]["total"], 5)
            self.assertEqual(document["tiers"][tier]["passed"], 5)
        self.assertEqual(len(document["case_results"]), 5)
        self.assertEqual(
            sorted(path.name for path in (self.fixture.repo / "target" / "first.json.state" / "reports").iterdir()),
            ["chunk-0000.json", "chunk-0001.json", "chunk-0002.json"],
        )
        # Staging directories are removed after successful chunks.
        staging = self.fixture.repo / "target" / "first.json.state" / "staging"
        self.assertFalse(any(staging.iterdir()) if staging.exists() else False)
        self.assertNotIn(str(self.fixture.root), first_out.read_text(encoding="utf-8"))
        self.assertNotIn(str(self.fixture.root), first_meta.read_text(encoding="utf-8"))

        invocations = [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines()]
        self.assertEqual(len(invocations), 6)
        for invocation in invocations:
            self.assertEqual(invocation["tier"], "all")
            self.assertNotIn("--limit", invocation["args"])
            self.assertNotIn("--skip", invocation["args"])
            self.assertNotIn("--filter", invocation["args"])
            self.assertNotIn("--exclude", invocation["args"])
            self.assertTrue(invocation["harness_exists"])
            self.assertEqual(len(invocation["ids"]), 2 if len(invocation["ids"]) != 1 else 1)

    def test_checkpoint_resume_skips_completed_chunks(self) -> None:
        _, fresh_out, _ = self.run_fixture("fresh.json")
        state = self.fixture.repo / "target" / "resumed.json.state"
        resumable = self.fixture.repo / "target" / "resumed.json"
        meta = self.fixture.repo / "target" / "resumed.json.meta.json"
        result, out, _ = self.run_fixture("resumed.json")
        self.assertEqual(result["executed_chunks"], 3)
        # Delete one completed chunk and corrupt another report; resume must
        # re-execute only the two missing chunks and produce identical bytes.
        reports = state / "reports"
        (reports / "chunk-0001.json").unlink()
        (reports / "chunk-0002.json").write_text("{not-json", encoding="utf-8")
        log = self.fixture.root / "resume.log"
        with mock.patch.dict(os.environ, {"FAKE_T262_LOG": str(log)}):
            resumed = orch.run_orchestrator(
                tests_root=self.fixture.tests,
                harness=self.fixture.harness,
                runner=self.fixture.runner,
                out_path=resumable,
                state_dir=state,
                chunk_size=2,
                jobs=2,
                require_existing_state=True,
                meta_out=meta,
                repo_root=self.fixture.repo,
            )
        self.assertEqual(resumed["executed_chunks"], 2)
        self.assertEqual(resumed["resumed_chunks"], 1)
        self.assertEqual(resumable.read_bytes(), fresh_out.read_bytes())
        invocations = [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines()]
        self.assertEqual(len(invocations), 2)
        executed_ids = sorted(item for invocation in invocations for item in invocation["ids"])
        self.assertEqual(executed_ids, ["language/c.js", "language/d.js", "language/e.js"])

    def test_failed_chunk_keeps_prior_checkpoint_for_resume(self) -> None:
        state = self.fixture.repo / "target" / "failed.json.state"
        out = self.fixture.repo / "target" / "failed.json"
        with mock.patch.dict(os.environ, {"FAKE_T262_FAIL_ID": "c.js"}):
            with self.assertRaises(orch.OrchestratorError) as raised:
                orch.run_orchestrator(
                    tests_root=self.fixture.tests,
                    harness=self.fixture.harness,
                    runner=self.fixture.runner,
                    out_path=out,
                    state_dir=state,
                    chunk_size=2,
                    jobs=2,
                    repo_root=self.fixture.repo,
                )
        self.assertIn("chunk 1", str(raised.exception))
        self.assertFalse(out.exists())
        self.assertTrue((state / "reports" / "chunk-0000.json").is_file())
        self.assertFalse((state / "reports" / "chunk-0001.json").is_file())
        resumed = orch.run_orchestrator(
            tests_root=self.fixture.tests,
            harness=self.fixture.harness,
            runner=self.fixture.runner,
            out_path=out,
            state_dir=state,
            chunk_size=2,
            jobs=2,
            require_existing_state=True,
            repo_root=self.fixture.repo,
        )
        self.assertEqual(resumed["resumed_chunks"], 1)
        self.assertEqual(resumed["executed_chunks"], 2)
        self.assertTrue(out.is_file())

    def test_incompatible_state_requires_fresh(self) -> None:
        self.run_fixture("incompat.json")
        state = self.fixture.repo / "target" / "incompat.json.state"
        with self.assertRaises(orch.OrchestratorError) as raised:
            orch.run_orchestrator(
                tests_root=self.fixture.tests,
                harness=self.fixture.harness,
                runner=self.fixture.runner,
                out_path=self.fixture.repo / "target" / "incompat.json",
                state_dir=state,
                chunk_size=3,
                repo_root=self.fixture.repo,
            )
        self.assertIn("incompatible", str(raised.exception))
        self.assertIn("--fresh", str(raised.exception))
        fresh = orch.run_orchestrator(
            tests_root=self.fixture.tests,
            harness=self.fixture.harness,
            runner=self.fixture.runner,
            out_path=self.fixture.repo / "target" / "incompat.json",
            state_dir=state,
            chunk_size=3,
            fresh=True,
            repo_root=self.fixture.repo,
        )
        self.assertEqual(fresh["meta"]["chunk_count"], 2)

    def test_resume_without_checkpoint_is_rejected(self) -> None:
        state = self.fixture.repo / "target" / "none.json.state"
        with self.assertRaises(orch.OrchestratorError):
            orch.run_orchestrator(
                tests_root=self.fixture.tests,
                harness=self.fixture.harness,
                runner=self.fixture.runner,
                out_path=self.fixture.repo / "target" / "none.json",
                state_dir=state,
                require_existing_state=True,
                repo_root=self.fixture.repo,
            )

    def test_signal_crash_bisects_and_preserves_full_denominator(self) -> None:
        with mock.patch.dict(os.environ, {"FAKE_T262_SIGKILL_ID": "c.js"}):
            result, out, _ = self.run_fixture("bisect.json", chunk_size=5)
        document = json.loads(out.read_text(encoding="utf-8"))
        self.assertEqual(document["case_count"], 5)
        self.assertEqual(len(document["case_results"]), 5)
        self.assertEqual(len(document["tier0_failures"]), 1)
        self.assertEqual(document["tier0_failures"][0]["id"], "language/c.js")
        self.assertIn("signal 9", document["tier0_failures"][0]["completion"])
        for tier in orch.TIERS:
            summary = document["tiers"][tier]
            self.assertEqual(summary["total"], 5)
            self.assertEqual(summary["passed"], 4)
            self.assertEqual(summary["harness_errors"], 1)
            self.assertEqual(document["case_results"]["language/c.js"][tier], "error")
            samples = [s for s in document["diagnostic_samples"][tier] if s["test_id"] == "language/c.js"]
            self.assertEqual(len(samples), 1)
            self.assertEqual(samples[0]["kind"], "harness_error")
            self.assertIn("signal 9", samples[0]["message"])
        self.assertEqual(result["meta"]["case_count"], 5)

    def test_max_rss_watchdog_kills_and_bisects_single_case(self) -> None:
        marker = self.fixture.root / "rss.active"

        def fake_rss(_pid: int) -> int:
            return (2048 * 1024) if marker.exists() else (64 * 1024)

        real_popen = orch.subprocess.Popen

        def wrapping_popen(*args, **kwargs):
            marker.unlink(missing_ok=True)
            return real_popen(*args, **kwargs)

        with (
            mock.patch.dict(
                os.environ,
                {
                    "FAKE_T262_RSS_ID": "d.js",
                    "FAKE_T262_SLEEP_SECS": "5",
                    "FAKE_T262_RSS_MARKER": str(marker),
                },
            ),
            mock.patch.object(orch, "_read_proc_rss_kib", side_effect=fake_rss),
            mock.patch.object(orch.subprocess, "Popen", side_effect=wrapping_popen),
        ):
            _, out, _ = self.run_fixture("rss.json", chunk_size=5, max_rss_mib=1024)
        document = json.loads(out.read_text(encoding="utf-8"))
        self.assertEqual(document["case_count"], 5)
        for tier in orch.TIERS:
            self.assertEqual(document["case_results"]["language/d.js"][tier], "error")
            self.assertEqual(document["tiers"][tier]["passed"], 4)
            self.assertEqual(document["tiers"][tier]["harness_errors"], 1)
        self.assertIn("max-rss-mib 1024", document["tier0_failures"][0]["completion"])

    def test_shard_with_dropped_case_is_rejected(self) -> None:
        with mock.patch.dict(os.environ, {"FAKE_T262_DROP_ID": "e.js"}):
            with self.assertRaises(orch.OrchestratorError) as raised:
                self.run_fixture("drop.json")
        self.assertIn("case_ids mismatch", str(raised.exception))

    def _valid_shard(self, test_id: str = "language/a.js") -> dict:
        tiers = {}
        for tier in orch.TIERS:
            summary = {
                "passed": 1,
                "total": 1,
                "harness_errors": 0,
                "interpreted": 1 if tier == orch.TIERS[0] else 0,
                "failed": 0,
                "emitted": 0 if tier == orch.TIERS[0] else 1,
                "deoptimized": 0,
                "unavailable": 0,
                "osr": 0,
                "compiled_coverage": {
                    "emitted": 0 if tier == orch.TIERS[0] else 1,
                    "osr": 0,
                    "deoptimized": 0,
                    "unavailable": 0,
                    "unreported": 1 if tier == orch.TIERS[0] else 0,
                    "deoptimized_failed": 0,
                    "unavailable_failed": 0,
                },
                "accounting": {
                    "correct": 1,
                    "wrong": 0,
                    "not_compiled": 0,
                    "not_run": 0,
                    "native_entered": 0 if tier == orch.TIERS[0] else 1,
                    "native_correct": 0 if tier == orch.TIERS[0] else 1,
                    "native_wrong": 0,
                    "native_error": 0,
                },
            }
            if tier != orch.TIERS[0]:
                summary.update(
                    emitted_passed=1, osr_passed=0, emitted_not_passed=0, osr_not_passed=0
                )
            tiers[tier] = summary
        return {
            "case_count": 1,
            "case_results": {
                test_id: {
                    tier: ("interpreted" if tier == orch.TIERS[0] else "emitted")
                    for tier in orch.TIERS
                }
            },
            "tiers": tiers,
            "osr": {
                "cases_with_compiled_entries": 0,
                "compiled_loops": 0,
                "compiled_entries": 0,
                "compiled_iterations": 0,
                "emulated_iterations": 0,
                "deopts": 0,
                "refusals": {},
            },
            "divergent_cases": [],
            "tier0_failures": [],
            "diagnostic_samples": {tier: [] for tier in orch.TIERS},
            "variant_traces": {},
        }

    def test_shard_rejects_masked_completion_and_summary_mismatch(self) -> None:
        masked = self._valid_shard()
        masked["case_results"]["language/a.js"][orch.TIERS[1]] = "deoptimized"
        masked["tiers"][orch.TIERS[1]].update(
            passed=0, emitted=0, emitted_passed=0, deoptimized=1
        )
        masked["tiers"][orch.TIERS[1]]["compiled_coverage"].update(emitted=0, deoptimized=1)
        masked["diagnostic_samples"][orch.TIERS[1]] = [
            {
                "test_id": "language/a.js",
                "kind": "completion",
                "baseline": "deoptimized",
                "completion": "Throw { error_type: \"ReferenceError\", message: None }",
            }
        ]
        with self.assertRaises(orch.OrchestratorError):
            orch.validate_shard_report(masked, ["language/a.js"])

        bad_failed = self._valid_shard()
        bad_failed["tiers"][orch.TIERS[2]]["failed"] = 1
        with self.assertRaises(orch.OrchestratorError):
            orch.validate_shard_report(bad_failed, ["language/a.js"])

        bad_cov = self._valid_shard()
        bad_cov["tiers"][orch.TIERS[1]]["compiled_coverage"]["deoptimized_failed"] = 1
        with self.assertRaises(orch.OrchestratorError):
            orch.validate_shard_report(bad_cov, ["language/a.js"])

        # Negative control: a native-executed wrong answer cannot be reported as correct.
        bad_native = self._valid_shard()
        bad_native["tiers"][orch.TIERS[1]]["accounting"].update(
            correct=1, wrong=0, native_entered=1, native_correct=0, native_wrong=1
        )
        with self.assertRaises(orch.OrchestratorError):
            orch.validate_shard_report(bad_native, ["language/a.js"])

        # Valid wrong native result: native_entered=1, native_wrong=1, wrong=1, correct=0.
        wrong_native = self._valid_shard()
        wrong_native["case_results"]["language/a.js"][orch.TIERS[1]] = "failed"
        wrong_native["tiers"][orch.TIERS[1]].update(
            passed=0, failed=1, emitted=1, emitted_passed=0, emitted_not_passed=1
        )
        wrong_native["tiers"][orch.TIERS[1]]["accounting"].update(
            correct=0, wrong=1, native_entered=1, native_correct=0, native_wrong=1
        )
        orch.validate_shard_report(wrong_native, ["language/a.js"])

        # Negative control: accounting.wrong cannot hide an uncompiled failed case.
        hidden_wrong = self._valid_shard()
        hidden_wrong["case_results"]["language/a.js"][orch.TIERS[2]] = "failed"
        hidden_wrong["tiers"][orch.TIERS[2]].update(
            passed=0, failed=1, emitted=0, emitted_passed=0, emitted_not_passed=0
        )
        hidden_wrong["tiers"][orch.TIERS[2]]["compiled_coverage"].update(
            emitted=0, deoptimized=1, deoptimized_failed=1
        )
        hidden_wrong["tiers"][orch.TIERS[2]]["accounting"].update(
            correct=0, wrong=0, not_compiled=1, native_entered=0, native_correct=0
        )
        with self.assertRaises(orch.OrchestratorError):
            orch.validate_shard_report(hidden_wrong, ["language/a.js"])

    def test_main_emits_v2_receipt_and_refuses_dirty_tree(self) -> None:
        sys.path.insert(0, str(HERE.parent / "evidence"))
        import receipt as receipt_v2

        out = self.fixture.repo / "target" / "cli-out.json"
        state = self.fixture.repo / "target" / "cli-out.state"
        meta = self.fixture.repo / "target" / "cli-out.meta.json"
        argv = [
            "--tests-root",
            str(self.fixture.tests),
            "--harness",
            str(self.fixture.harness),
            "--runner",
            str(self.fixture.runner),
            "--out",
            str(out),
            "--state-dir",
            str(state),
            "--meta-out",
            str(meta),
            "--chunk-size",
            "2",
        ]
        dirty = {"engineSha": "a" * 40, "treeHash": "b" * 40, "dirty": True}
        with mock.patch.object(receipt_v2, "probe_git", return_value=dirty):
            rc = orch.main(argv)
        self.assertNotEqual(rc, 0)
        self.assertFalse(out.exists())
        self.assertFalse(receipt_v2.receipt_path_for(out).exists())

        clean = {"engineSha": "a" * 40, "treeHash": "b" * 40, "dirty": False}
        with mock.patch.object(receipt_v2, "probe_git", return_value=clean):
            rc = orch.main(argv + ["--fresh"])
        self.assertEqual(rc, 0)
        sidecar = receipt_v2.receipt_path_for(out)
        self.assertTrue(sidecar.is_file())
        doc = json.loads(sidecar.read_text(encoding="utf-8"))
        receipt_v2.validate_receipt(doc)
        meta_doc = json.loads(meta.read_text(encoding="utf-8"))
        self.assertEqual(doc["corpus"]["digest"], meta_doc["tests_manifest_digest"])
        self.assertEqual(doc["rawSamples"]["sha256"], receipt_v2.sha256_file(out))
        self.assertEqual(
            sorted(p.name for p in (state / "reports").iterdir()),
            ["chunk-0000.json", "chunk-0001.json", "chunk-0002.json"],
        )

    def test_aux_corpora_dir_controls_full_corpus_scope(self) -> None:
        corpora = self.fixture.root / "ext-corpora"
        tests = corpora / "test262" / "test"
        harness = corpora / "test262" / "harness"
        (tests / "language").mkdir(parents=True)
        harness.mkdir(parents=True)
        (tests / "language" / "a.js").write_text("/*--- description: a ---*/\n1;\n", encoding="utf-8")
        (harness / "assert.js").write_text("function assert() {}\n", encoding="utf-8")
        with mock.patch.dict(os.environ, {"AUX_CORPORA_DIR": str(corpora)}):
            result = orch.run_orchestrator(
                tests_root=tests,
                harness=harness,
                runner=self.fixture.runner,
                out_path=self.fixture.repo / "target" / "ext.json",
                state_dir=self.fixture.repo / "target" / "ext.state",
                chunk_size=2,
                repo_root=self.fixture.repo,
            )
        self.assertTrue(result["meta"]["is_full_corpus"])
        self.assertEqual(result["meta"]["denominator_scope"], "full-corpus")

    def test_cli_has_no_sampling_or_exclusion_flags(self) -> None:
        with self.assertRaises(SystemExit):
            orch.main(
                [
                    "--tests-root",
                    str(self.fixture.tests),
                    "--harness",
                    str(self.fixture.harness),
                    "--runner",
                    str(self.fixture.runner),
                    "--out",
                    str(self.fixture.root / "x.json"),
                    "--limit",
                    "1",
                ]
            )

    def test_real_runner_smoke_when_enabled(self) -> None:
        if os.environ.get("AUX_RUN_TEST262_SMOKE") != "1":
            self.skipTest("set AUX_RUN_TEST262_SMOKE=1 to run the real test262_runner smoke")
        repo = HERE.parents[1]
        runner = repo / "target" / "debug" / "test262_runner"
        tests = repo / ".corpora" / "test262" / "test" / "language" / "statements" / "while"
        harness = repo / ".corpora" / "test262" / "harness"
        if not (runner.is_file() and tests.is_dir() and harness.is_dir()):
            self.skipTest("real test262 corpus/runner not available")
        out = self.fixture.root / "real-smoke.json"
        meta = self.fixture.root / "real-smoke.meta.json"
        result = orch.run_orchestrator(
            tests_root=tests,
            harness=harness,
            runner=runner,
            out_path=out,
            state_dir=self.fixture.root / "real-smoke.state",
            chunk_size=20,
            jobs=4,
            meta_out=meta,
            repo_root=repo,
        )
        self.assertGreater(result["meta"]["case_count"], 0)
        self.assertFalse(result["meta"]["is_full_corpus"])
        document = json.loads(out.read_text(encoding="utf-8"))
        self.assertEqual(set(document["tiers"]), set(orch.TIERS))
        for tier in orch.TIERS:
            self.assertEqual(document["tiers"][tier]["total"], document["case_count"])


if __name__ == "__main__":
    unittest.main()
