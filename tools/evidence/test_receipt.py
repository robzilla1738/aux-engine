#!/usr/bin/env python3
"""Tests for the aux-engine/receipt/2 schema library and CLI checker.

Run from the repository root:

    python3 -m unittest discover -s tools/evidence -p "test_receipt.py" -v
"""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
FIXTURES = REPO / "tools" / "testing" / "fixtures" / "evidence" / "receipt-v2"
TOOL = Path(__file__).resolve().with_name("receipt.py")

INVALID_FIXTURES = (
    ("golden-invalid-dirty.json", "dirty"),
    ("golden-invalid-counts-sum.json", "counts"),
    ("golden-invalid-executed-sum.json", "executed"),
    ("golden-invalid-missing-binary-sha.json", "binarySha256"),
    ("golden-invalid-verdict-present.json", "verdict"),
    ("golden-invalid-bool-count.json", "integer"),
    ("golden-invalid-ci-order.json", "ciLow"),
    ("golden-invalid-engine-sha.json", "engineSha"),
    ("golden-invalid-raw-path.json", "rawSamples.path"),
    ("golden-invalid-inventory.json", "inventoryCount"),
)


def run_check(path: Path, *extra: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-B", str(TOOL), "--check", str(path), *extra],
        capture_output=True,
        text=True,
        check=False,
    )


class ReceiptGoldenFixturesTest(unittest.TestCase):
    def test_valid_golden_fixtures_pass_check(self) -> None:
        for name in ("golden-valid-conformance.json", "golden-valid-benchmark.json"):
            with self.subTest(fixture=name):
                result = run_check(FIXTURES / name, "--verify-raw")
                self.assertEqual(result.returncode, 0, msg=result.stderr)

    def test_invalid_golden_fixtures_are_refused(self) -> None:
        for name, expected in INVALID_FIXTURES:
            with self.subTest(fixture=name):
                result = run_check(FIXTURES / name)
                self.assertNotEqual(result.returncode, 0, msg=f"{name} unexpectedly passed")
                self.assertIn(expected, result.stderr)

    def test_tampered_raw_sample_is_refused_with_verify_raw(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            receipt = json.loads((FIXTURES / "golden-valid-conformance.json").read_text(encoding="utf-8"))
            receipt_path = root / "sample.receipt.json"
            receipt_path.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n", encoding="utf-8")
            (root / "golden-raw.json").write_text('{"tampered":true}\n', encoding="utf-8")
            result = run_check(receipt_path, "--verify-raw")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("sha256", result.stderr.lower())

    def test_dirty_git_repo_is_refused_on_emit(self) -> None:
        sys.path.insert(0, str(TOOL.parent))
        import receipt as receipt_mod

        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
            subprocess.run(["git", "config", "user.name", "robzilla1738"], cwd=repo, check=True)
            subprocess.run(
                ["git", "config", "user.email", "135086771+robzilla1738@users.noreply.github.com"],
                cwd=repo,
                check=True,
            )
            tracked = repo / "engine.txt"
            tracked.write_text("v1\n", encoding="utf-8")
            subprocess.run(["git", "add", "engine.txt"], cwd=repo, check=True)
            subprocess.run(["git", "commit", "-q", "-m", "init"], cwd=repo, check=True)
            tracked.write_text("dirty\n", encoding="utf-8")
            raw = repo / "report.json"
            raw.write_text("{}\n", encoding="utf-8")
            binary = repo / "runner"
            binary.write_bytes(b"bin")
            with self.assertRaisesRegex(receipt_mod.ReceiptError, "dirty"):
                receipt_mod.write_receipt_for_file(
                    raw,
                    gate="test/dirty-control",
                    repo_root=repo,
                    binary_path=binary,
                    argv=["runner"],
                    started_at="2026-12-22T15:00:00Z",
                    ended_at="2026-12-22T15:00:01Z",
                    corpus=receipt_mod.make_corpus("unit"),
                    selection=receipt_mod.make_selection("full", None, 1),
                    counts=receipt_mod.make_counts(passed=1),
                    process_model="in-process",
                )


if __name__ == "__main__":
    unittest.main()
