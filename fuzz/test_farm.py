#!/usr/bin/env python3
"""Tests for fuzz/check_coverage.py and fuzz/farm.py."""

from __future__ import annotations

import contextlib
import io
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest

FUZZ_DIR = pathlib.Path(__file__).resolve().parent
if str(FUZZ_DIR) not in sys.path:
    sys.path.insert(0, str(FUZZ_DIR))

import check_coverage  # noqa: E402
import farm  # noqa: E402


class CheckCoverageTests(unittest.TestCase):
    def _make_mini_repo(self, root: pathlib.Path, target_src: str, registry: dict[str, object]) -> None:
        (root / "crates" / "ae-demo").mkdir(parents=True)
        (root / "crates" / "ae-demo" / "Cargo.toml").write_text('[package]\nname = "ae-demo"\n', encoding="utf-8")
        (root / "fuzz" / "fuzz_targets").mkdir(parents=True)
        (root / "fuzz" / "fuzz_targets" / "demo_parse.rs").write_text(target_src, encoding="utf-8")
        (root / "fuzz" / "Cargo.toml").write_text(
            '[package]\nname = "demo-fuzz"\n[workspace]\n'
            '[[bin]]\nname = "demo_parse"\npath = "fuzz_targets/demo_parse.rs"\n',
            encoding="utf-8",
        )
        (root / "fuzz" / "registry.json").write_text(json.dumps(registry), encoding="utf-8")

    def test_repo_passes_coverage_check(self) -> None:
        errors = check_coverage.check_repo(FUZZ_DIR.parent)
        self.assertEqual(errors, [])

    def test_unclassified_crate_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._make_mini_repo(
                root,
                "#![no_main]\n#![forbid(unsafe_code)]\nfn f() { let _ = ae_demo::x; }\n",
                {"parser_crates": {"ae-demo": ["demo_parse"]}, "non_parser_crates": {}},
            )
            (root / "crates" / "ae-new").mkdir(parents=True)
            (root / "crates" / "ae-new" / "Cargo.toml").write_text('[package]\nname = "ae-new"\n', encoding="utf-8")
            errors = check_coverage.check_repo(root)
            self.assertTrue(any("unclassified crate 'ae-new'" in e for e in errors), errors)

    def test_missing_forbid_unsafe_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._make_mini_repo(
                root,
                "#![no_main]\nfn f() { let _ = ae_demo::x; }\n",
                {"parser_crates": {"ae-demo": ["demo_parse"]}, "non_parser_crates": {}},
            )
            errors = check_coverage.check_repo(root)
            self.assertTrue(any("#![forbid(unsafe_code)]" in e for e in errors), errors)

    def test_unreferenced_crate_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._make_mini_repo(
                root,
                "#![no_main]\n#![forbid(unsafe_code)]\nfn f() {}\n",
                {"parser_crates": {"ae-demo": ["demo_parse"]}, "non_parser_crates": {}},
            )
            errors = check_coverage.check_repo(root)
            self.assertTrue(any("does not reference crate 'ae-demo'" in e for e in errors), errors)

    def test_orphan_target_file_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self._make_mini_repo(
                root,
                "#![no_main]\n#![forbid(unsafe_code)]\nfn f() { let _ = ae_demo::x; }\n",
                {"parser_crates": {"ae-demo": ["demo_parse"]}, "non_parser_crates": {}},
            )
            (root / "fuzz" / "fuzz_targets" / "orphan.rs").write_text("", encoding="utf-8")
            errors = check_coverage.check_repo(root)
            self.assertTrue(any("orphan.rs" in e for e in errors), errors)


class FarmHelperTests(unittest.TestCase):
    def test_signature_normalization_deduplicates_addresses_and_pids(self) -> None:
        log_a = "==1234==ERROR: AddressSanitizer: heap-buffer-overflow on address 0xdeadbeef\nSUMMARY: AddressSanitizer: heap-buffer-overflow /tmp/foo123/bar.rs:10"
        log_b = "==9876==ERROR: AddressSanitizer: heap-buffer-overflow on address 0xcafebabe\nSUMMARY: AddressSanitizer: heap-buffer-overflow /tmp/zzz999/bar.rs:10"
        self.assertEqual(farm.extract_signature(log_a, "crash"), farm.extract_signature(log_b, "crash"))

    def test_sync_seeds_preserves_existing_corpus_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            fuzz_dir = root / "fuzz"
            corpus_dir = root / "corpus"
            (fuzz_dir / "seeds" / "demo").mkdir(parents=True)
            (fuzz_dir / "seeds" / "demo" / "a.bin").write_bytes(b"seed")
            (corpus_dir / "demo").mkdir(parents=True)
            (corpus_dir / "demo" / "a.bin").write_bytes(b"mutated")
            copied = farm.sync_seeds_for_target(fuzz_dir, corpus_dir, "demo")
            self.assertEqual(copied, 0)
            self.assertEqual((corpus_dir / "demo" / "a.bin").read_bytes(), b"mutated")

    def test_redacted_output_hides_input_and_stack(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            art = root / "artifacts" / "demo" / "crash-01"
            art.parent.mkdir(parents=True)
            art.write_bytes(b"SECRET_EXPLOIT_PAYLOAD")
            triage_dir = root / "triage"
            record = farm.triage_artifact(
                root / "missing-fuzz",
                art,
                triage_dir,
                "panicked at parser.rs:42:5\nSECRET_EXPLOIT_PAYLOAD",
                do_minimize=False,
                min_runs=0,
                timeout_s=5,
            )
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                farm.print_redacted_crash(record, triage_dir)
            out = buf.getvalue()
            self.assertNotIn("SECRET_EXPLOIT_PAYLOAD", out)
            self.assertNotIn("parser.rs:42:5", out)
            self.assertIn("CRASH_REDACTED", out)
            meta = triage_dir / "records" / f"demo-{record.signature_id}.json"
            mode = os.stat(meta).st_mode & 0o777
            self.assertEqual(mode, 0o600)

    def test_parse_llvm_cov_summary(self) -> None:
        sample = json.dumps(
            {
                "data": [
                    {
                        "totals": {
                            "lines": {"percent": 42.346, "covered": 42, "count": 100},
                            "regions": {"percent": 31.2},
                            "functions": {"percent": 50.0},
                        }
                    }
                ]
            }
        )
        summary = farm.parse_llvm_cov_summary(sample)
        self.assertEqual(summary["lines_percent"], 42.35)
        self.assertEqual(summary["lines_covered"], 42)
        self.assertEqual(summary["lines_count"], 100)


class SeededBugNegativeControlTest(unittest.TestCase):
    """End-to-end red-first proof: real seeded parser bug is caught, triaged, and minimized."""

    def test_catches_and_minimizes_seeded_parser_bug(self) -> None:
        probe = subprocess.run(
            ["cargo", "+nightly", "fuzz", "--version"],
            capture_output=True,
            text=True,
            check=False,
        )
        if probe.returncode != 0:
            self.skipTest("cargo +nightly fuzz not installed")

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            fuzz_dir = root / "fuzz"
            (fuzz_dir / "fuzz_targets").mkdir(parents=True)
            (fuzz_dir / "Cargo.toml").write_text(
                '[package]\nname = "seeded-bug-fuzz"\nversion = "0.1.0"\n'
                'edition = "2024"\npublish = false\n[workspace]\n'
                '[package.metadata]\ncargo-fuzz = true\n'
                '[dependencies]\nlibfuzzer-sys = "=0.4.10"\n'
                '[[bin]]\nname = "seeded_parser"\npath = "fuzz_targets/seeded_parser.rs"\n',
                encoding="utf-8",
            )
            (fuzz_dir / "fuzz_targets" / "seeded_parser.rs").write_text(
                "#![no_main]\n#![forbid(unsafe_code)]\n"
                "use libfuzzer_sys::fuzz_target;\n"
                "fn parse_seeded(data: &[u8]) {\n"
                "    if data.windows(8).any(|w| w == b\"SEEDBUG!\") {\n"
                "        panic!(\"seeded parser defect\");\n"
                "    }\n"
                "}\n"
                "fuzz_target!(|data: &[u8]| parse_seeded(data));\n",
                encoding="utf-8",
            )

            corpus_dir = root / "corpus"
            artifacts_dir = root / "artifacts"
            triage_dir = root / "triage"
            noisy_seed = corpus_dir / "seeded_parser" / "noisy.bin"
            noisy_seed.parent.mkdir(parents=True)
            noisy_seed.write_bytes(b"A" * 80 + b"SEEDBUG!" + b"Z" * 80)

            run_code = farm.main(
                [
                    "--fuzz-dir",
                    str(fuzz_dir),
                    "--corpus-dir",
                    str(corpus_dir),
                    "--artifacts-dir",
                    str(artifacts_dir),
                    "--triage-dir",
                    str(triage_dir),
                    "run",
                    "--target",
                    "seeded_parser",
                    "--runs",
                    "1",
                    "--time",
                    "5",
                    "--minimize",
                    "--min-runs",
                    "2000",
                ]
            )
            self.assertEqual(run_code, 1, "farm run must fail when seeded parser bug crashes")

            records = sorted((triage_dir / "records").glob("seeded_parser-*.json"))
            self.assertEqual(len(records), 1)
            meta = json.loads(records[0].read_text(encoding="utf-8"))
            self.assertIn("seeded_parser", meta["target"])
            self.assertIsNotNone(meta["minimized_path"])
            minimized = pathlib.Path(meta["minimized_path"]).read_bytes()
            self.assertEqual(minimized, b"SEEDBUG!")
            self.assertLess(len(minimized), noisy_seed.stat().st_size)


if __name__ == "__main__":
    unittest.main()
