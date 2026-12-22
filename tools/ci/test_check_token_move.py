"""Negative-control and positive tests for tools/ci/check_token_move.py."""

from __future__ import annotations

from pathlib import Path
import subprocess
import sys

SCRIPT = Path(__file__).with_name("check_token_move.py")


def run_check(old: Path, new_args: list[str], max_lines: int = 2500) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-B", str(SCRIPT), "--old", str(old), "--new", *new_args, "--max-lines", str(max_lines)],
        capture_output=True,
        text=True,
        check=False,
    )


def test_accepts_pure_move_with_pub_super_and_split_impl(tmp_path: Path) -> None:
    old = tmp_path / "old.rs"
    old.write_text(
        """//! Module doc.
use std::fmt;

struct Boxed {
    x: i32,
}

impl Boxed {
    fn one(&self) -> i32 {
        helper(self.x)
    }

    fn two(&self) -> i32 {
        self.x + 2
    }
}

fn helper(v: i32) -> i32 {
    v * 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn works() {
        assert_eq!(helper(2), 4);
    }
}
""",
        encoding="utf-8",
    )
    root = tmp_path / "new.rs"
    root.write_text(
        """//! Module doc.
mod part;
#[cfg(test)]
mod tests;

struct Boxed {
    pub(super) x: i32,
}

impl Boxed {
    fn one(&self) -> i32 {
        helper(self.x)
    }
}

pub(super) fn helper(v: i32) -> i32 {
    v * 2
}
""",
        encoding="utf-8",
    )
    part = tmp_path / "part.rs"
    part.write_text(
        """use super::Boxed;

impl Boxed {
    fn two(&self) -> i32 {
        self.x + 2
    }
}
""",
        encoding="utf-8",
    )
    tests = tmp_path / "tests.rs"
    tests.write_text(
        """use super::*;

#[test]
fn works() {
    assert_eq!(helper(2), 4);
}
""",
        encoding="utf-8",
    )
    res = run_check(old, [str(root), str(part), f"mod:tests:{tests}"])
    assert res.returncode == 0, res.stderr


def test_rejects_literal_change(tmp_path: Path) -> None:
    old = tmp_path / "old.rs"
    new = tmp_path / "new.rs"
    old.write_text("fn f() -> i32 { 1 }\n", encoding="utf-8")
    new.write_text("fn f() -> i32 { 2 }\n", encoding="utf-8")
    assert run_check(old, [str(new)]).returncode != 0


def test_rejects_rename(tmp_path: Path) -> None:
    old = tmp_path / "old.rs"
    new = tmp_path / "new.rs"
    old.write_text("fn f(alpha: i32) -> i32 { alpha }\n", encoding="utf-8")
    new.write_text("fn f(beta: i32) -> i32 { beta }\n", encoding="utf-8")
    assert run_check(old, [str(new)]).returncode != 0


def test_rejects_statement_reorder(tmp_path: Path) -> None:
    old = tmp_path / "old.rs"
    new = tmp_path / "new.rs"
    old.write_text("fn f() { a(); b(); }\n", encoding="utf-8")
    new.write_text("fn f() { b(); a(); }\n", encoding="utf-8")
    assert run_check(old, [str(new)]).returncode != 0


def test_rejects_added_branch(tmp_path: Path) -> None:
    old = tmp_path / "old.rs"
    new = tmp_path / "new.rs"
    old.write_text("fn f(x: bool) -> i32 { 1 }\n", encoding="utf-8")
    new.write_text("fn f(x: bool) -> i32 { if x { 1 } else { 1 } }\n", encoding="utf-8")
    assert run_check(old, [str(new)]).returncode != 0


def test_rejects_full_pub_promotion(tmp_path: Path) -> None:
    old = tmp_path / "old.rs"
    new = tmp_path / "new.rs"
    old.write_text("fn secret() -> i32 { 1 }\n", encoding="utf-8")
    new.write_text("pub fn secret() -> i32 { 1 }\n", encoding="utf-8")
    assert run_check(old, [str(new)]).returncode != 0


def test_rejects_impl_header_change(tmp_path: Path) -> None:
    old = tmp_path / "old.rs"
    new = tmp_path / "new.rs"
    old.write_text("impl Foo { fn a(&self) {} }\n", encoding="utf-8")
    new.write_text("impl Bar { fn a(&self) {} }\n", encoding="utf-8")
    assert run_check(old, [str(new)]).returncode != 0


def test_rejects_dropped_attribute(tmp_path: Path) -> None:
    old = tmp_path / "old.rs"
    new = tmp_path / "new.rs"
    old.write_text("#[inline]\nfn f() {}\n", encoding="utf-8")
    new.write_text("fn f() {}\n", encoding="utf-8")
    assert run_check(old, [str(new)]).returncode != 0


def test_rejects_file_over_max_lines(tmp_path: Path) -> None:
    old = tmp_path / "old.rs"
    new = tmp_path / "new.rs"
    text = "fn f() {}\n" * 5
    old.write_text(text, encoding="utf-8")
    new.write_text(text, encoding="utf-8")
    assert run_check(old, [str(new)], max_lines=4).returncode != 0


def test_allows_local_reexport_and_rejects_external_pub_use(tmp_path: Path) -> None:
    old = tmp_path / "old.rs"
    old.write_text("pub(super) fn helper() -> i32 { 1 }\n", encoding="utf-8")
    root = tmp_path / "new.rs"
    part = tmp_path / "part.rs"
    root.write_text("mod part;\npub(super) use part::helper;\n", encoding="utf-8")
    part.write_text("pub(in crate::builder) fn helper() -> i32 { 1 }\n", encoding="utf-8")
    res = run_check(old, [str(root), str(part)])
    assert res.returncode == 0, res.stderr

    root.write_text("mod part;\npub(super) use part::helper;\npub use std::fmt;\n", encoding="utf-8")
    assert run_check(old, [str(root), str(part)]).returncode != 0

    root.write_text("mod part;\npub use part::helper;\n", encoding="utf-8")
    assert run_check(old, [str(root), str(part)]).returncode != 0


def test_handles_braced_use_and_braced_reexport(tmp_path: Path) -> None:
    old = tmp_path / "old.rs"
    old.write_text("use a::{b, c};\npub fn one() {}\npub fn two() {}\nfn priv_fn() {}\n", encoding="utf-8")
    root = tmp_path / "new.rs"
    part = tmp_path / "part.rs"
    root.write_text("mod part;\npub use part::{one, two};\n", encoding="utf-8")
    part.write_text("use a::{b, c};\npub fn one() {}\npub fn two() {}\nfn priv_fn() {}\n", encoding="utf-8")
    assert run_check(old, [str(root), str(part)]).returncode == 0
    root.write_text("mod part;\npub use part::{one, priv_fn};\n", encoding="utf-8")
    assert run_check(old, [str(root), str(part)]).returncode != 0


def test_normalizes_rustfmt_trailing_commas_but_preserves_one_tuples(tmp_path: Path) -> None:
    old = tmp_path / "old.rs"
    new = tmp_path / "new.rs"
    old.write_text("fn f(a: i32, b: i32) { call(a); }\n", encoding="utf-8")
    new.write_text("fn f(\n    a: i32,\n    b: i32,\n) {\n    call(a,);\n}\n", encoding="utf-8")
    assert run_check(old, [str(new)]).returncode == 0

    old.write_text("fn g() -> i32 { (1) }\n", encoding="utf-8")
    new.write_text("fn g() -> i32 { (1,) }\n", encoding="utf-8")
    assert run_check(old, [str(new)]).returncode != 0
