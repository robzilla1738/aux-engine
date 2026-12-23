#!/usr/bin/env python3
"""Unit tests for tools/conformance/baseline_feed.py (TRUTH-31)."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import baseline_feed  # noqa: E402

HEX_A = "a" * 40
HEX_B = "b" * 40
HEX_C = "c" * 40


def _write(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")


def _build_fixture(root: Path) -> tuple[Path, Path]:
    repo = root / "repo"
    corpora = root / "corpora"
    _write(
        repo / "corpus-pins.toml",
        f'[corpus.wpt]\nurl = "https://example.invalid/wpt"\nrevision = "{HEX_A}"\n\n'
        f'[corpus.web-features]\nurl = "https://example.invalid/wf"\nrevision = "{HEX_B}"\n\n'
        f'[corpus.interop]\nurl = "https://example.invalid/interop"\nrevision = "{HEX_C}"\n',
    )
    _write(repo / "wpt-exclusions.toml", "schema_version = 1\n")

    # web-features fixture: high, low, false, uncomputed, moved redirect, split redirect, unmapped
    wf = corpora / "web-features" / "features"
    _write(wf / "grid.yml", "name: Grid\nstatus:\n  baseline: high\n")
    _write(wf / "grid.yml.dist", "status:\n  baseline: high\n  baseline_low_date: 2020-01-01\n")
    _write(wf / "nesting.yml", "name: Nesting\nstatus:\n  baseline: low\n")
    _write(wf / "nesting.yml.dist", "status:\n  baseline: low\n  baseline_low_date: 2024-01-01\n")
    _write(wf / "experimental.yml", "name: Exp\nstatus:\n  baseline: false\n")
    _write(wf / "experimental.yml.dist", "status:\n  baseline: false\n")
    _write(wf / "autofocus.yml", "name: Autofocus\nstatus:\n  by_compat_key: {}\n")
    _write(wf / "autofocus.yml.dist", "compat_features:\n  - html.global_attributes.autofocus\n")
    _write(wf / "old-grid.yml", "kind: moved\nredirect_target: grid\n")
    _write(wf / "old-grid.yml.dist", "{}\n")
    _write(wf / "orphan.yml", "name: Orphan\nstatus:\n  baseline: high\n")
    _write(wf / "orphan.yml.dist", "status:\n  baseline: high\n")

    # interop fixture with one mapped area, one redirected area, one unmapped empty area
    _write(
        corpora / "interop" / "web-features.json",
        json.dumps(
            {
                "2026": {
                    "interop-2026-grid": ["old-grid"],
                    "interop-2026-nesting": ["nesting"],
                    "interop-2026-empty": [],
                    "interop-2026-orphan": ["orphan"],
                }
            }
        ),
    )

    # WPT fixture with nested overrides, empty [] override, and .any.js variants
    wpt = corpora / "wpt"
    _write(wpt / "css" / "css-grid" / "WEB_FEATURES.yml", 'rules:\n- "**": [grid]\n')
    _write(wpt / "css" / "css-grid" / "basic.html", "<!doctype html><title>grid</title>")
    _write(
        wpt / "css" / "css-nesting" / "WEB_FEATURES.yml",
        "rules:\n- ignored-ref.html: &empty []\n- also-ignored.html: *empty\n- '*': [nesting]\n",
    )
    _write(wpt / "css" / "css-nesting" / "also-ignored.html", "<!doctype html>")
    _write(wpt / "css" / "css-nesting" / "rule.html", "<!doctype html>")
    _write(
        wpt / "idb" / "WEB_FEATURES.yml",
        "rules:\n- get.any.js: [grid,\n  nesting]\n- '*': [experimental]\n",
    )
    _write(wpt / "idb" / "get.any.js", "test(() => {});")
    _write(wpt / "idb" / "exp.html", "<!doctype html>")
    return repo, corpora


class BaselineFeedTests(unittest.TestCase):
    def test_parse_web_features_yml_handles_multiline_anchors_and_comments(self) -> None:
        rules = baseline_feed.parse_web_features_yml(
            """
            rules:
            - a.html: &empty [] # comment
            - b.html: *empty
            - "c.html": [grid,
              nesting] # trailing comment
            - "**": [fallback]
            """,
            "sample.yml",
        )
        self.assertEqual(
            rules,
            [
                ("a.html", []),
                ("b.html", []),
                ("c.html", ["grid", "nesting"]),
                ("**", ["fallback"]),
            ],
        )

    def test_parse_web_features_yml_rejects_bad_syntax_and_unknown_alias(self) -> None:
        with self.assertRaises(baseline_feed.FeedError):
            baseline_feed.parse_web_features_yml("rules:\n- a.html: *missing\n", "bad.yml")
        with self.assertRaises(baseline_feed.FeedError):
            baseline_feed.parse_web_features_yml("rules:\n- a.html: [unclosed\n", "bad.yml")
        with self.assertRaises(baseline_feed.FeedError):
            baseline_feed.parse_web_features_yml("not_rules: true\n", "bad.yml")

    def test_glob_single_star_does_not_cross_slash(self) -> None:
        self.assertIsNotNone(baseline_feed.compile_wpt_glob("*").match("a.html"))
        self.assertIsNone(baseline_feed.compile_wpt_glob("*").match("sub/a.html"))
        self.assertIsNotNone(baseline_feed.compile_wpt_glob("**").match("sub/a.html"))
        self.assertIsNotNone(baseline_feed.compile_wpt_glob("sub/**/*.html").match("sub/a.html"))

    def test_null_scores_when_receipts_absent_and_unmapped_listed(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo, corpora = _build_fixture(Path(tmp))
            feed = baseline_feed.build_feed(repo_root=repo, corpora_root=corpora)
            d2 = feed["d2"]
            self.assertEqual(d2["status"], "unmeasured")
            self.assertIsNone(feed["receipts"]["chrome"])
            self.assertIsNone(feed["receipts"]["aux"])
            self.assertIsNone(d2["baseline"]["all_baseline"]["chrome"])
            self.assertIsNone(d2["baseline"]["all_baseline"]["aux"])
            self.assertIn("orphan", d2["unmapped_wpt_features"])
            self.assertIn("autofocus", d2["unmapped_wpt_features"])
            year = d2["interop"]["years"]["2026"]
            self.assertEqual(year["areas_unmapped"], ["interop-2026-empty", "interop-2026-orphan"])

    def test_receipts_score_subtests_and_any_js_variants_and_flag_regressions(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo, corpora = _build_fixture(root)
            chrome_report = root / "chrome.json"
            _write(
                chrome_report,
                json.dumps(
                    {
                        "run_info": {"revision": HEX_A},
                        "results": [
                            {"test": "/css/css-grid/basic.html", "status": "PASS"},
                            {"test": "/css/css-nesting/rule.html", "status": "OK", "subtests": [{"name": "s1", "status": "PASS"}]},
                            {"test": "/idb/get.any.html", "status": "PASS"},
                            {"test": "/idb/get.any.worker.html", "status": "FAIL"},
                            {"test": "/idb/exp.html", "status": "PASS"},
                        ],
                    }
                ),
            )
            aux_report = root / "aux.json"
            _write(
                aux_report,
                json.dumps(
                    {
                        "corpus": {"revision": HEX_A},
                        "run": {
                            "results": [
                                {"id": "css/css-grid/basic.html", "status": "pass"},
                                {"id": "css/css-nesting/rule.html", "status": "pass"},
                                {"id": "idb/get.any.js", "status": "pass"},
                                {"id": "idb/exp.html", "status": "pass"},
                            ]
                        },
                    }
                ),
            )
            feed = baseline_feed.build_feed(
                repo_root=repo,
                corpora_root=corpora,
                chrome_path=chrome_report,
                aux_path=aux_report,
            )
            d2 = feed["d2"]
            # grid & nesting share idb/get.any.js where chrome failed worker variant -> 3/4 passing.
            self.assertEqual(d2["baseline"]["all_baseline"]["chrome"], {"passed": 3, "total": 4, "rate": 0.75})
            self.assertEqual(d2["baseline"]["all_baseline"]["chrome_features_passing_100"], 0)
            # Aux passed every mapped test, but orphan/empty remain unmapped -> incomplete (never pass).
            self.assertEqual(d2["baseline"]["all_baseline"]["aux"], {"passed": 3, "total": 3, "rate": 1.0})
            self.assertEqual(d2["status"], "incomplete")

            # Seed one Aux failure -> status flips to fail.
            _write(
                aux_report,
                json.dumps(
                    {
                        "corpus": {"revision": HEX_A},
                        "run": {
                            "results": [
                                {"id": "css/css-grid/basic.html", "status": "fail"},
                                {"id": "css/css-nesting/rule.html", "status": "pass"},
                                {"id": "idb/get.any.js", "status": "pass"},
                                {"id": "idb/exp.html", "status": "pass"},
                            ]
                        },
                    }
                ),
            )
            regressed = baseline_feed.build_feed(
                repo_root=repo,
                corpora_root=corpora,
                chrome_path=chrome_report,
                aux_path=aux_report,
            )
            self.assertEqual(regressed["d2"]["status"], "fail")

            stale_chrome = root / "stale-chrome.json"
            _write(stale_chrome, json.dumps({"run_info": {"revision": "f" * 40}, "results": []}))
            with self.assertRaises(baseline_feed.FeedError):
                baseline_feed.build_feed(
                    repo_root=repo,
                    corpora_root=corpora,
                    chrome_path=stale_chrome,
                )

    def test_full_suite_rows_group_by_source_and_strip_type_prefix(self) -> None:
        # TRUTH-05 full-suite rows carry `id` like "testharness:/idb/get.any.html"
        # plus the manifest `source` path; scoring must key on the source.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo, corpora = _build_fixture(root)
            aux_report = root / "aux-full-suite.json"
            _write(
                aux_report,
                json.dumps(
                    {
                        "corpus": {"revision": HEX_A},
                        "run": {
                            "results": [
                                {"id": "reftest:/css/css-grid/basic.html", "source": "css/css-grid/basic.html", "status": "pass"},
                                {"id": "reftest:/css/css-nesting/rule.html", "source": "css/css-nesting/rule.html", "status": "pass"},
                                {"id": "testharness:/idb/get.any.html", "source": "idb/get.any.js", "status": "pass"},
                                {"id": "testharness:/idb/get.any.worker.html", "source": "idb/get.any.js", "status": "unmeasured"},
                                {"id": "testharness:/idb/exp.html", "source": "idb/exp.html", "status": "pass"},
                            ]
                        },
                    }
                ),
            )
            feed = baseline_feed.build_feed(repo_root=repo, corpora_root=corpora, aux_path=aux_report)
            # Union of grid+nesting sources: basic.html (pass), rule.html
            # (pass), get.any.js (2 variants, 1 pass + 1 unmeasured) -> 3/4.
            self.assertEqual(
                feed["d2"]["baseline"]["all_baseline"]["aux"],
                {"passed": 3, "total": 4, "rate": 0.75},
            )
            # The unmeasured worker variant stays in the denominator and
            # blocks the 100% feature count for both features.
            self.assertEqual(feed["d2"]["baseline"]["all_baseline"]["aux_features_passing_100"], 0)

    def test_report_with_no_matching_sources_is_an_error_not_zero(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo, corpora = _build_fixture(root)
            aux_report = root / "aux-mismatched.json"
            _write(
                aux_report,
                json.dumps(
                    {
                        "corpus": {"revision": HEX_A},
                        "run": {
                            "results": [
                                {"id": "weird-scheme-/css/css-grid/basic.html", "status": "pass"},
                                {"id": "another/unknown/path.html", "status": "pass"},
                            ]
                        },
                    }
                ),
            )
            with self.assertRaisesRegex(baseline_feed.FeedError, "no result row matches"):
                baseline_feed.build_feed(repo_root=repo, corpora_root=corpora, aux_path=aux_report)

    def test_receipt_v2_dereferences_raw_samples_and_rejects_missing_or_corrupt(self) -> None:
        import gzip as _gzip
        import hashlib as _hashlib

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo, corpora = _build_fixture(root)
            samples_doc = {
                "corpus": {"revision": HEX_A},
                "run": {
                    "results": [
                        {"id": "reftest:/css/css-grid/basic.html", "source": "css/css-grid/basic.html", "status": "pass"},
                        {"id": "testharness:/idb/get.any.html", "source": "idb/get.any.js", "status": "pass"},
                        {"id": "testharness:/idb/exp.html", "source": "idb/exp.html", "status": "fail"},
                    ]
                },
            }
            samples_path = repo / "evidence" / "conformance" / "wpt-full-suite-2026-12-22.json.gz"
            samples_path.parent.mkdir(parents=True, exist_ok=True)
            with _gzip.open(samples_path, "wt", encoding="utf-8") as stream:
                json.dump(samples_doc, stream)
            sha = _hashlib.sha256(samples_path.read_bytes()).hexdigest()
            receipt_path = repo / "evidence" / "conformance" / "wpt-full-suite-2026-12-22.receipt.json"
            _write(
                receipt_path,
                json.dumps(
                    {
                        "schema": "aux-engine/receipt/2",
                        "gate": "conformance/wpt-full-suite",
                        "rawSamples": {"path": "wpt-full-suite-2026-12-22.json.gz", "sha256": sha},
                    }
                ),
            )
            # The default lookup finds the receipt and dereferences the samples.
            feed = baseline_feed.build_feed(repo_root=repo, corpora_root=corpora)
            self.assertEqual(
                feed["receipts"]["aux"]["path"],
                "evidence/conformance/wpt-full-suite-2026-12-22.json.gz",
            )
            self.assertIsNotNone(feed["d2"]["baseline"]["all_baseline"]["aux"])

            # A corrupt raw-samples file is an error, never a zero score.
            with _gzip.open(samples_path, "wt", encoding="utf-8") as stream:
                json.dump({"tampered": True}, stream)
            with self.assertRaisesRegex(baseline_feed.FeedError, "sha256 mismatch"):
                baseline_feed.build_feed(repo_root=repo, corpora_root=corpora)

            # A missing raw-samples file is an error too.
            samples_path.unlink()
            with self.assertRaisesRegex(baseline_feed.FeedError, "does not exist"):
                baseline_feed.build_feed(repo_root=repo, corpora_root=corpora)

    def test_cli_check_rejects_unknown_interop_feature_and_stale_out(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo, corpora = _build_fixture(root)
            out_path = root / "feed.json"
            self.assertEqual(
                baseline_feed.main(["--repo-root", str(repo), "--corpora-root", str(corpora), "--out", str(out_path)]),
                0,
            )
            self.assertEqual(
                baseline_feed.main(
                    ["--repo-root", str(repo), "--corpora-root", str(corpora), "--out", str(out_path), "--check"]
                ),
                0,
            )
            _write(out_path, "{}\n")
            self.assertEqual(
                baseline_feed.main(
                    ["--repo-root", str(repo), "--corpora-root", str(corpora), "--out", str(out_path), "--check"]
                ),
                1,
            )
            _write(
                corpora / "interop" / "web-features.json",
                json.dumps({"2026": {"interop-2026-bad": ["no-such-feature"]}}),
            )
            self.assertEqual(
                baseline_feed.main(["--repo-root", str(repo), "--corpora-root", str(corpora), "--check"]),
                1,
            )


if __name__ == "__main__":
    unittest.main()
