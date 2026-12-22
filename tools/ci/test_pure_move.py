"""Unit tests for tools/ci/check_pure_move.py (negative-control red checks first)."""

from __future__ import annotations

from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_pure_move  # noqa: E402


ORIG = """\
use std::fmt;

struct Alpha {
    x: i32,
}

impl Alpha {
    fn one(&self) -> i32 {
        self.x + 1
    }

    fn two(&self) -> i32 {
        self.one() * 2
    }
}

fn helper(v: i32) -> i32 {
    v + 10
}
"""


class PureMoveTests(unittest.TestCase):
    def _run(self, orig: str, new_files: dict[str, str], **kwargs) -> list[str]:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            orig_path = root / "orig.rs"
            orig_path.write_text(orig, encoding="utf-8")
            paths = []
            for name, content in new_files.items():
                p = root / name
                p.write_text(content, encoding="utf-8")
                paths.append(p)
            return check_pure_move.check_pure_move(orig_path, paths, **kwargs)

    def test_valid_pure_move_passes(self) -> None:
        files = {
            "mod.rs": "mod a;\nmod b;\nuse std::fmt;\nstruct Alpha {\n    x: i32,\n}\n",
            "a.rs": "use super::*;\nimpl Alpha {\n    pub(super) fn one(&self) -> i32 {\n        self.x + 1\n    }\n}\nfn helper(v: i32) -> i32 {\n    v + 10\n}\n",
            "b.rs": "use super::*;\nimpl Alpha {\n    fn two(&self) -> i32 {\n        self.one() * 2\n    }\n}\n",
        }
        self.assertEqual(self._run(ORIG, files), [])

    def test_body_mutation_fails(self) -> None:
        files = {
            "mod.rs": "struct Alpha { x: i32 }\nimpl Alpha {\n    fn one(&self) -> i32 { self.x + 2 }\n    fn two(&self) -> i32 { self.one() * 2 }\n}\nfn helper(v: i32) -> i32 { v + 10 }\n",
        }
        errs = self._run(ORIG, files)
        self.assertTrue(any("body changed" in e for e in errs), errs)

    def test_rename_fails(self) -> None:
        files = {
            "mod.rs": "struct Alpha { x: i32 }\nimpl Alpha {\n    fn one(&self) -> i32 { self.x + 1 }\n    fn two(&self) -> i32 { self.one() * 2 }\n}\nfn helper_renamed(v: i32) -> i32 { v + 10 }\n",
        }
        errs = self._run(ORIG, files)
        self.assertTrue(any("missing item" in e for e in errs), errs)
        self.assertTrue(any("added item" in e for e in errs), errs)

    def test_dropped_item_fails(self) -> None:
        files = {
            "mod.rs": "struct Alpha { x: i32 }\nimpl Alpha {\n    fn one(&self) -> i32 { self.x + 1 }\n    fn two(&self) -> i32 { self.one() * 2 }\n}\n",
        }
        errs = self._run(ORIG, files)
        self.assertTrue(any("missing item" in e and "helper" in e for e in errs), errs)

    def test_duplicated_item_fails(self) -> None:
        files = {
            "mod.rs": ORIG + "\nfn helper(v: i32) -> i32 { v + 10 }\n",
        }
        errs = self._run(ORIG, files)
        self.assertTrue(any("count mismatch" in e for e in errs), errs)

    def test_line_limit_fails(self) -> None:
        errs = self._run(ORIG, {"mod.rs": ORIG}, max_lines=5)
        self.assertTrue(any("line limit exceeded" in e for e in errs), errs)

    def test_pub_without_scope_fails(self) -> None:
        files = {
            "mod.rs": "struct Alpha { x: i32 }\nimpl Alpha {\n    pub fn one(&self) -> i32 { self.x + 1 }\n    fn two(&self) -> i32 { self.one() * 2 }\n}\nfn helper(v: i32) -> i32 { v + 10 }\n",
        }
        errs = self._run(ORIG, files)
        self.assertTrue(any("visibility change" in e for e in errs), errs)

    def test_split_fn_detects_missing_logic(self) -> None:
        orig = "fn big() -> i32 { let a = 1; let b = 2; a + b }\n"
        good = {
            "mod.rs": "fn big() -> i32 { let a = part_a(); let b = 2; a + b }\n",
            "part.rs": "fn part_a() -> i32 { let a = 1; a }\n",
        }
        bad = {
            "mod.rs": "fn big() -> i32 { let a = part_a(); a }\n",
            "part.rs": "fn part_a() -> i32 { let a = 1; a }\n",
        }
        self.assertEqual(self._run(orig, good, split_fns={"big": ["part_a"]}), [])
        errs = self._run(orig, bad, split_fns={"big": ["part_a"]})
        self.assertTrue(any("tokens missing" in e for e in errs), errs)

    def test_split_struct_checks_fields_against_orig_fn(self) -> None:
        orig = "fn big() -> i32 { let a = 1; let b = 2; a + b }\n"
        good = {
            "mod.rs": "struct Carry { a: i32 }\nfn big() -> i32 { let Carry { a } = part_a(); let b = 2; a + b }\n",
            "part.rs": "fn part_a() -> Carry { let a = 1; Carry { a } }\n",
        }
        bad = {
            "mod.rs": "struct Carry { a: i32, sneaky: i32 }\nfn big() -> i32 { let Carry { a, sneaky: _ } = part_a(); let b = 2; a + b }\n",
            "part.rs": "fn part_a() -> Carry { let a = 1; Carry { a, sneaky: 0 } }\n",
        }
        self.assertEqual(
            self._run(orig, good, split_fns={"big": ["part_a"]}, split_structs={"Carry"}), []
        )
        errs = self._run(orig, bad, split_fns={"big": ["part_a"]}, split_structs={"Carry"})
        self.assertTrue(any("sneaky" in e for e in errs), errs)

    def test_raw_string_and_nested_comment_tokens(self) -> None:
        orig = 'fn s() -> &\'static str { /* outer /* inner */ */ r#"hello } fn fake()"# }\n'
        moved = 'fn s() -> &\'static str { r#"hello } fn fake()"# }\n'
        self.assertEqual(self._run(orig, {"mod.rs": moved}), [])

    def test_braced_use_tree_ignored_cleanly(self) -> None:
        orig = "use std::fmt::{self, Write as _};\nfn a() -> i32 { 1 }\n"
        moved = {
            "mod.rs": "mod sub;\nuse std::fmt::{self, Write as _};\n",
            "sub.rs": "use super::*;\nfn a() -> i32 { 1 }\n",
        }
        self.assertEqual(self._run(orig, moved), [])


if __name__ == "__main__":
    unittest.main()
