"""Unit tests for the verification evidence collector. SPEC §24 / roadmap §1."""

from __future__ import annotations

import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path

MODULE_PATH = Path(__file__).with_name("verify-evidence.py")
spec = importlib.util.spec_from_file_location("verify_evidence", MODULE_PATH)
if spec is None or spec.loader is None:  # pragma: no cover - import machinery
    raise ImportError(MODULE_PATH)
verify_evidence = importlib.util.module_from_spec(spec)
sys.modules["verify_evidence"] = verify_evidence
spec.loader.exec_module(verify_evidence)


class GateListTest(unittest.TestCase):
    def write(self, body: str) -> Path:
        directory = tempfile.mkdtemp()
        path = Path(directory) / "verify.log"
        path.write_text(body)
        return path

    def test_records_every_command_with_its_exit(self) -> None:
        log = self.write(
            "$ cargo fmt --all -- --check\nexit=0\n"
            "$ cargo test --workspace\nexit=0\n"
            "$ node tools/ci/provision-corpora.ts\nexit=0\n"
            "$ cargo clippy --workspace -- -D warnings\nexit=1\n"
        )
        gates = verify_evidence.gate_list(log)
        named = {gate["name"]: gate for gate in gates if gate["name"] != "missing-headings"}
        self.assertEqual(named["fmt"]["status"], "pass")
        self.assertEqual(named["test"]["status"], "pass")
        self.assertEqual(named["provision"]["status"], "pass")
        self.assertEqual(named["clippy"]["status"], "fail")

    def test_reports_a_missing_gate_heading(self) -> None:
        log = self.write("$ cargo fmt --all -- --check\nexit=0\n")
        gates = verify_evidence.gate_list(log)
        missing = gates[-1]
        self.assertEqual(missing["name"], "missing-headings")
        self.assertEqual(missing["status"], "fail")
        for name in ("clippy", "test", "ledger", "oxlint", "deny"):
            self.assertIn(name, missing["missing"])

    def test_all_headings_green_passes(self) -> None:
        body = "".join(f"$ cargo begin {name}\nexit=0\n" for name in verify_evidence.GATE_HEADINGS)
        gates = verify_evidence.gate_list(Path(self.write(body)))
        self.assertEqual(gates[-1]["status"], "pass")
        self.assertEqual(gates[-1]["missing"], [])


class ReportTest(unittest.TestCase):
    def test_report_renders_gate_and_case_rows(self) -> None:
        summary = {
            "schema": verify_evidence.SCHEMA,
            "provenance": {
                "commit": "abc",
                "dirty": False,
                "dirty_files": 0,
                "dirty_digest": "d",
                "uname": "Darwin arm64",
                "toolchain": {"host": "aarch64-apple-darwin", "release": "1.99.0", "commit-hash": "c"},
                "cargo": "cargo 1.99.0",
            },
            "gates": [{"name": "fmt", "status": "pass"}],
            "ipc": {"status": "pass", "tests_passed": 9, "sandbox_tests": ["spawns_sandbox"]},
            "cases": [{"suite": "reftest:css-color", "status": "pass"}],
            "specgen": [{"path": "a", "sha256": "b", "bytes": 1}],
            "inputs": {"corpora": {"wpt": "rev"}},
            "all_green": True,
        }
        text = verify_evidence.report(summary)
        self.assertIn("| `fmt` | pass |", text)
        self.assertIn("reftest:css-color", text)
        self.assertIn("spawns_sandbox", text)
        self.assertIn("All green: **True**", text)

    def test_receipt_counts_track_ipc_cases_and_specgen(self) -> None:
        base = {
            "gates": [{"name": "fmt", "status": "pass"}],
            "ipc": {"status": "pass"},
            "cases": [{"suite": "reftest:css-color", "status": "pass"}],
            "specgen": [{"path": "a"}],
        }
        self.assertEqual(verify_evidence.receipt_counts(base), (4, 0, 0))
        self.assertEqual(
            verify_evidence.receipt_counts({**base, "ipc": {"status": "fail"}}),
            (3, 1, 0),
        )
        self.assertEqual(
            verify_evidence.receipt_counts(
                {**base, "cases": [{"suite": "reftest:css-color", "status": "fail"}]}
            ),
            (3, 1, 0),
        )
        self.assertEqual(verify_evidence.receipt_counts({**base, "cases": []}), (3, 1, 0))
        self.assertEqual(verify_evidence.receipt_counts({**base, "specgen": []}), (3, 1, 0))


if __name__ == "__main__":
    unittest.main()
