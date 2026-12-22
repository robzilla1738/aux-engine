#!/usr/bin/env python3
"""Unit tests and negative controls for TRUTH-10 spec suite receipts and pins."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT / "tools" / "evidence"))

import receipt  # noqa: E402
import spec_receipts  # noqa: E402


EXPECTED_SUITES = {
    "webgpu-cts",
    "webgl-cts",
    "autobahn",
    "h2spec",
    "quic-interop-runner",
    "pdfjs-corpus",
    "easylist",
    "playwright",
    "stylebench",
}


class SpecReceiptsTests(unittest.TestCase):
    def test_wpt_rows_receipt_maps_unclaimed_to_unrun_and_validates(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            report = root / "wpt-url.json"
            doc = {
                "suite": "wpt/url",
                "crate": "ae-url",
                "totals": {"pass": 10, "fail": 0, "unclaimed": 2, "measured": 10},
                "rows": {
                    "a.json": {"pass": 6, "fail": 0, "unclaimed": 2, "measured": 6},
                    "b.json": {"pass": 4, "fail": 0, "unclaimed": 0, "measured": 4},
                },
            }
            report.write_text(json.dumps(doc) + "\n", encoding="utf-8")
            fake_git = {"engineSha": "a" * 40, "treeHash": "b" * 40, "dirty": False}
            fake_bin = root / "fake-bin"
            fake_bin.write_bytes(b"binary")
            sidecar = spec_receipts.emit_wpt_rows_receipt(
                report_path=report,
                gate="wpt-rows/wpt/url",
                corpus_name="wpt",
                binary_path=fake_bin,
                argv=["cargo", "test", "-p", "ae-url", "--test", "wpt_rows"],
                started_at="2026-12-22T00:00:00Z",
                ended_at="2026-12-22T00:00:01Z",
                git_state=fake_git,
            )
            loaded = receipt.check_file(sidecar, verify_raw=True)
            self.assertEqual(loaded["counts"]["pass"], 10)
            self.assertEqual(loaded["counts"]["unrun"], 2)
            self.assertEqual(loaded["counts"]["total"], 12)
            self.assertEqual(loaded["selection"]["kind"], "full")
            self.assertEqual(loaded["selection"]["inventoryCount"], 12)

    def test_wpt_rows_rejects_mismatched_totals(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            report = root / "bad.json"
            doc = {
                "suite": "wpt/encoding",
                "totals": {"pass": 10, "fail": 0, "measured": 10},
                "rows": {"a.js": {"pass": 9, "fail": 0, "measured": 9}},
            }
            report.write_text(json.dumps(doc) + "\n", encoding="utf-8")
            fake_bin = root / "fake-bin"
            fake_bin.write_bytes(b"binary")
            with self.assertRaisesRegex(ValueError, "row sum|mismatch"):
                spec_receipts.emit_wpt_rows_receipt(
                    report_path=report,
                    gate="wpt-rows/wpt/encoding",
                    corpus_name="wpt",
                    binary_path=fake_bin,
                    argv=["test"],
                    started_at="2026-12-22T00:00:00Z",
                    ended_at="2026-12-22T00:00:01Z",
                    git_state={"engineSha": "a" * 40, "treeHash": "b" * 40, "dirty": False},
                )

    def test_wpt_rows_refuses_dirty_tree(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            report = root / "clean.json"
            doc = {
                "suite": "wpt/mimesniff",
                "totals": {"pass": 4, "fail": 0, "measured": 4},
                "rows": {"mime-types.json": {"pass": 4, "fail": 0, "measured": 4}},
            }
            report.write_text(json.dumps(doc) + "\n", encoding="utf-8")
            fake_bin = root / "fake-bin"
            fake_bin.write_bytes(b"binary")
            with self.assertRaisesRegex(ValueError, "dirty"):
                spec_receipts.emit_wpt_rows_receipt(
                    report_path=report,
                    gate="wpt-rows/wpt/mimesniff",
                    corpus_name="wpt",
                    binary_path=fake_bin,
                    argv=["test"],
                    started_at="2026-12-22T00:00:00Z",
                    ended_at="2026-12-22T00:00:01Z",
                    git_state={"engineSha": "a" * 40, "treeHash": "b" * 40, "dirty": True},
                )

    def test_corpus_pins_defines_all_nine_suites_with_revision_and_tree_sha(self) -> None:
        pins_path = REPO_ROOT / "corpus-pins.toml"
        suites = spec_receipts.parse_suite_pins(pins_path.read_text(encoding="utf-8"))
        self.assertTrue(
            EXPECTED_SUITES.issubset(suites.keys()),
            f"missing suites: {sorted(EXPECTED_SUITES - set(suites.keys()))}",
        )
        for name in sorted(EXPECTED_SUITES):
            pin = suites[name]
            self.assertTrue(pin["url"].startswith("https://"), f"{name}: bad url")
            self.assertRegex(pin["revision"], r"^[0-9a-f]{40}$", f"{name}: bad revision")
            self.assertRegex(pin["tree-sha"], r"^[0-9a-f]{40}$", f"{name}: bad tree-sha")

    def test_parse_suite_pins_rejects_missing_tree_sha_or_floating_ref(self) -> None:
        bad_floating = """
[suite.demo]
url = "https://example.com/demo"
revision = "main"
tree-sha = "1111111111111111111111111111111111111111"
purpose = "bad"
"""
        with self.assertRaisesRegex(ValueError, "revision"):
            spec_receipts.parse_suite_pins(bad_floating)

        bad_tree = """
[suite.demo]
url = "https://example.com/demo"
revision = "1111111111111111111111111111111111111111"
purpose = "bad"
"""
        with self.assertRaisesRegex(ValueError, "tree-sha"):
            spec_receipts.parse_suite_pins(bad_tree)


if __name__ == "__main__":
    unittest.main()
