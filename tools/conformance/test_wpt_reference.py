#!/usr/bin/env python3
"""Tests for pinned Chrome WPT reference merging, stability, and checking."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import wpt_reference  # noqa: E402


class WptReferenceTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.repo = self.root / "repo"
        self.corpus = self.root / "wpt"
        self.exclusions = self.repo / "wpt-exclusions.toml"
        self.evidence = self.repo / "evidence" / "conformance" / "chrome"
        self.repo.mkdir(parents=True)
        (self.corpus / "dom").mkdir(parents=True)
        (self.corpus / "url").mkdir(parents=True)
        (self.corpus / "dom" / "a.html").write_text(
            '<script src="/resources/testharness.js"></script><script>test(()=>{},"t");</script>\n',
            encoding="utf-8",
        )
        (self.corpus / "url" / "b.html").write_text(
            '<script src="/resources/testharness.js"></script><script>test(()=>{},"u");</script>\n',
            encoding="utf-8",
        )
        self.exclusions.write_text("schema_version = 1\n", encoding="utf-8")
        (self.repo / "corpus-pins.toml").write_text(
            '[corpus.wpt]\n'
            'url = "https://github.com/web-platform-tests/wpt"\n'
            f'revision = "{"a" * 40}"\n\n'
            '[oracle.chrome-for-testing]\n'
            'version = "160.0.8195.7"\n'
            f'sha256-{wpt_reference.platform_key()} = "{"b" * 64}"\n\n'
            '[oracle.chromedriver]\n'
            'version = "160.0.8195.7"\n'
            f'sha256-{wpt_reference.platform_key()} = "{"c" * 64}"\n',
            encoding="utf-8",
        )

    def _write_shard(self, directory: Path, name: str, results: list[dict]) -> Path:
        directory.mkdir(parents=True, exist_ok=True)
        path = directory / name
        path.write_text(json.dumps({"run_info": {"product": "chrome"}, "results": results}), encoding="utf-8")
        return path

    def _build_sample(self) -> tuple[Path, Path]:
        r1 = self.root / "run1"
        r2 = self.root / "run2"
        self._write_shard(
            r1,
            "s1.json",
            [{"test": "/dom/a.html", "status": "OK", "subtests": [{"name": "t1", "status": "PASS"}, {"name": "t2", "status": "FAIL"}]}],
        )
        self._write_shard(
            r1,
            "s2.json",
            [{"test": "/url/b.html", "status": "PASS", "subtests": []}],
        )
        self._write_shard(
            r2,
            "s1.json",
            [{"test": "/dom/a.html", "status": "OK", "subtests": [{"name": "t1", "status": "PASS"}, {"name": "t2", "status": "PASS"}]}],
        )
        self._write_shard(
            r2,
            "s2.json",
            [{"test": "/url/b.html", "status": "PASS", "subtests": []}],
        )
        return r1, r2

    def test_build_compare_and_check_round_trip(self) -> None:
        r1, r2 = self._build_sample()
        summary = wpt_reference.build_reference_bundle(
            run1_source=r1,
            run2_source=r2,
            out_dir=self.evidence,
            repo_root=self.repo,
            corpus_root=self.corpus,
            exclusions_path=self.exclusions,
            test_types=["testharness"],
        )
        self.assertEqual(summary["included_directories_count"], 2)
        self.assertEqual(summary["totals"]["total_tests"], 2)
        self.assertEqual(summary["totals"]["passing_tests"], 1)

        unstable = json.loads((self.evidence / "unstable.json").read_text(encoding="utf-8"))
        self.assertEqual(unstable["count"], 1)
        self.assertEqual(unstable["entries"][0], {"test": "/dom/a.html", "subtest": "t2", "run1": "FAIL", "run2": "PASS"})

        code = wpt_reference.main(
            [
                "--check",
                "--repo-root",
                str(self.repo),
                "--corpus-root",
                str(self.corpus),
                "--exclusions",
                str(self.exclusions),
                "--evidence-dir",
                str(self.evidence),
            ]
        )
        self.assertEqual(code, 0)

    def test_check_rejects_tampered_artifact_and_version_mismatch(self) -> None:
        r1, r2 = self._build_sample()
        wpt_reference.build_reference_bundle(
            run1_source=r1,
            run2_source=r2,
            out_dir=self.evidence,
            repo_root=self.repo,
            corpus_root=self.corpus,
            exclusions_path=self.exclusions,
            test_types=["testharness"],
        )
        (self.evidence / "unstable.json").write_text('{"schema":"bad","count":0,"unstable_tests_count":0,"entries":[]}\n', encoding="utf-8")
        with self.assertRaises(wpt_reference.ReferenceError):
            wpt_reference.check_reference_bundle(
                evidence_dir=self.evidence,
                repo_root=self.repo,
                corpus_root=self.corpus,
                exclusions_path=self.exclusions,
            )

        pins = self.repo / "corpus-pins.toml"
        pins.write_text(pins.read_text(encoding="utf-8").replace('version = "160.0.8195.7"', 'version = "160.0.8195.8"', 1), encoding="utf-8")
        with self.assertRaises(wpt_reference.ReferenceError):
            wpt_reference.load_pins(self.repo)

    def test_check_with_explicit_corpus_root_ignores_aux_corpora_dir_manifest(self) -> None:
        from unittest import mock

        r1, r2 = self._build_sample()
        wpt_reference.build_reference_bundle(
            run1_source=r1,
            run2_source=r2,
            out_dir=self.evidence,
            repo_root=self.repo,
            corpus_root=self.corpus,
            exclusions_path=self.exclusions,
            test_types=["testharness"],
        )
        other = self.root / "other-corpora"
        (other / "tools").mkdir(parents=True)
        (other / "tools" / "MANIFEST.json").write_text(
            json.dumps({"items": {"testharness": {"FileAPI": {}, "dom": {}, "url": {}}}}),
            encoding="utf-8",
        )
        with mock.patch.dict("os.environ", {"AUX_CORPORA_DIR": str(other)}):
            code = wpt_reference.main(
                [
                    "--check",
                    "--repo-root",
                    str(self.repo),
                    "--corpus-root",
                    str(self.corpus),
                    "--exclusions",
                    str(self.exclusions),
                    "--evidence-dir",
                    str(self.evidence),
                ]
            )
        self.assertEqual(code, 0)

    def test_check_rejects_lockfile_sha_mismatch(self) -> None:
        lock = self.repo / "tools" / "conformance" / "wpt-runner-requirements.lock"
        lock.parent.mkdir(parents=True)
        lock.write_text("# lock v1\n", encoding="utf-8")
        r1, r2 = self._build_sample()
        wpt_reference.build_reference_bundle(
            run1_source=r1,
            run2_source=r2,
            out_dir=self.evidence,
            repo_root=self.repo,
            corpus_root=self.corpus,
            exclusions_path=self.exclusions,
            test_types=["testharness"],
        )
        lock.write_text("# lock v2\n", encoding="utf-8")
        with self.assertRaises(wpt_reference.ReferenceError):
            wpt_reference.check_reference_bundle(
                evidence_dir=self.evidence,
                repo_root=self.repo,
                corpus_root=self.corpus,
                exclusions_path=self.exclusions,
            )

    def test_check_verifies_cross_platform_oracle_digests(self) -> None:
        pins = self.repo / "corpus-pins.toml"
        pins.write_text(
            '[corpus.wpt]\n'
            'url = "https://github.com/web-platform-tests/wpt"\n'
            f'revision = "{"a" * 40}"\n\n'
            '[oracle.chrome-for-testing]\n'
            'version = "160.0.8195.7"\n'
            f'sha256-linux-x64 = "{"d" * 64}"\n\n'
            '[oracle.chromedriver]\n'
            'version = "160.0.8195.7"\n'
            f'sha256-linux-x64 = "{"e" * 64}"\n',
            encoding="utf-8",
        )
        r1, r2 = self._build_sample()
        summary = wpt_reference.build_reference_bundle(
            run1_source=r1,
            run2_source=r2,
            out_dir=self.evidence,
            repo_root=self.repo,
            corpus_root=self.corpus,
            exclusions_path=self.exclusions,
            test_types=["testharness"],
            platform_override="linux-x64",
        )
        self.assertEqual(summary["platform"], "linux-x64")
        self.assertEqual(summary["chrome_sha256"], "d" * 64)
        summary_path = self.evidence / "summary.json"
        tampered = json.loads(summary_path.read_text(encoding="utf-8"))
        tampered["chrome_sha256"] = "0" * 64
        summary_path.write_text(json.dumps(tampered), encoding="utf-8")
        with self.assertRaises(wpt_reference.ReferenceError):
            wpt_reference.check_reference_bundle(
                evidence_dir=self.evidence,
                repo_root=self.repo,
                corpus_root=self.corpus,
                exclusions_path=self.exclusions,
            )

    def test_merge_rejects_duplicate_entries(self) -> None:
        r1 = self.root / "dup"
        self._write_shard(r1, "a.json", [{"test": "/dom/a.html", "status": "PASS", "subtests": []}])
        self._write_shard(r1, "b.json", [{"test": "/dom/a.html", "status": "FAIL", "subtests": []}])
        with self.assertRaises(wpt_reference.ReferenceError):
            wpt_reference.merge_wptreports(r1)


if __name__ == "__main__":
    unittest.main()
