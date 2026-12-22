#!/usr/bin/env python3
"""Emit and verify aux-engine/receipt/2 receipts for spec parser suites (TRUTH-10).

Runs the full-denominator html5lib, Wasm spec, WHATWG URL, URLSearchParams,
WHATWG Encoding, and WHATWG MIME Sniffing suites, writes deterministic JSON
reports plus validated `aux-engine/receipt/2` sidecars, and verifies the
`[suite.*]` pins in `corpus-pins.toml`.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import receipt  # noqa: E402

HEX40 = re.compile(r"^[0-9a-f]{40}$")
TABLE_HEADER = re.compile(r"^\[([a-z0-9-]+)\.([a-z0-9-]+)\]$")


def parse_suite_pins(source: str) -> dict[str, dict[str, str]]:
    """Parse and validate `[suite.<name>]` blocks from `corpus-pins.toml`."""
    suites: dict[str, dict[str, str]] = {}
    current_name: str | None = None
    current: dict[str, str] = {}

    def flush() -> None:
        if current_name is None:
            return
        url = current.get("url", "")
        revision = current.get("revision", "")
        tree_sha = current.get("tree-sha", "")
        if not url.startswith("https://"):
            raise ValueError(f"suite '{current_name}': missing https:// url")
        if not HEX40.match(revision):
            raise ValueError(f"suite '{current_name}': revision must be 40 lowercase hex chars")
        if not HEX40.match(tree_sha):
            raise ValueError(f"suite '{current_name}': tree-sha must be 40 lowercase hex chars")
        suites[current_name] = dict(current)

    for raw_line in source.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        match = TABLE_HEADER.match(line)
        if match:
            flush()
            section, name = match.groups()
            current_name = name if section == "suite" else None
            current = {}
            continue
        if current_name is None or "=" not in line:
            continue
        key, value = line.split("=", 1)
        current[key.strip()] = value.strip().strip('"')
    flush()
    return suites


def _req_nonneg_int(obj: dict[str, object], key: str, where: str) -> int:
    value = obj.get(key)
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        raise ValueError(f"{where}.{key}: expected non-negative integer")
    return value


def emit_wpt_rows_receipt(
    *,
    report_path: Path,
    gate: str,
    corpus_name: str,
    binary_path: Path,
    argv: list[str],
    started_at: str,
    ended_at: str,
    repo_root: Path | None = None,
    git_state: dict[str, object] | None = None,
) -> Path:
    """Wrap a `wpt-rows` JSON report in a validated `aux-engine/receipt/2` sidecar."""
    if not report_path.is_file():
        raise ValueError(f"report file not found: {report_path}")
    doc = json.loads(report_path.read_text(encoding="utf-8"))
    if not isinstance(doc, dict):
        raise ValueError(f"{report_path}: root must be an object")
    totals = doc.get("totals")
    rows = doc.get("rows")
    if not isinstance(totals, dict) or not isinstance(rows, dict):
        raise ValueError(f"{report_path}: missing totals or rows object")

    total_pass = _req_nonneg_int(totals, "pass", "totals")
    total_fail = _req_nonneg_int(totals, "fail", "totals")
    total_measured = _req_nonneg_int(totals, "measured", "totals")
    total_unclaimed = _req_nonneg_int(totals, "unclaimed", "totals") if "unclaimed" in totals else 0
    if total_pass + total_fail != total_measured:
        raise ValueError(f"{report_path}: totals mismatch (pass+fail != measured)")

    row_pass = 0
    row_fail = 0
    row_measured = 0
    row_unclaimed = 0
    for name, row in rows.items():
        if not isinstance(row, dict):
            raise ValueError(f"{report_path}: rows.{name} must be an object")
        rp = _req_nonneg_int(row, "pass", f"rows.{name}")
        rf = _req_nonneg_int(row, "fail", f"rows.{name}")
        rm = _req_nonneg_int(row, "measured", f"rows.{name}")
        ru = _req_nonneg_int(row, "unclaimed", f"rows.{name}") if "unclaimed" in row else 0
        if rp + rf != rm:
            raise ValueError(f"{report_path}: rows.{name} mismatch (pass+fail != measured)")
        row_pass += rp
        row_fail += rf
        row_measured += rm
        row_unclaimed += ru
    if (
        row_pass != total_pass
        or row_fail != total_fail
        or row_measured != total_measured
        or row_unclaimed != total_unclaimed
    ):
        raise ValueError(f"{report_path}: row sum mismatch against totals")

    counts = receipt.make_counts(passed=total_pass, failed=total_fail, unrun=total_unclaimed)
    selection = receipt.make_selection("full", None, counts["total"])
    try:
        sidecar = receipt.write_receipt_for_file(
            report_path,
            gate=gate,
            repo_root=repo_root or Path("."),
            binary_path=binary_path,
            argv=argv,
            started_at=started_at,
            ended_at=ended_at,
            corpus=receipt.make_corpus(corpus_name),
            selection=selection,
            counts=counts,
            process_model="in-process",
            git_state=git_state,
        )
    except receipt.ReceiptError as err:
        raise ValueError(str(err)) from err
    receipt.check_file(sidecar, verify_raw=True)
    return sidecar


def _find_latest_test_binary(target_dir: Path, crate_prefix: str) -> Path:
    deps_dir = target_dir / "debug" / "deps"
    candidates = [
        p
        for p in deps_dir.glob(f"{crate_prefix}-*")
        if p.is_file() and os.access(p, os.X_OK) and not p.name.endswith(".d")
    ]
    if not candidates:
        raise ValueError(f"test binary not found under {deps_dir} for {crate_prefix}")
    return max(candidates, key=lambda p: p.stat().st_mtime_ns)


def _run_cargo_row_suite(
    *,
    repo_root: Path,
    target_dir: Path,
    corpora_dir: Path,
    out_dir: Path,
    package: str,
    test_target: str,
    env_var: str,
    report_name: str,
    gate: str,
    corpus_name: str,
    git_state: dict[str, object],
) -> Path:
    report_path = out_dir / report_name
    env = dict(os.environ)
    env["AUX_CORPORA_DIR"] = str(corpora_dir)
    env["CARGO_TARGET_DIR"] = str(target_dir)
    env[env_var] = str(report_path)
    argv = ["cargo", "test", "-p", package, "--test", test_target]
    started_at = receipt.now_rfc3339_utc()
    subprocess.run(argv, cwd=repo_root, env=env, check=True)
    ended_at = receipt.now_rfc3339_utc()
    binary_path = _find_latest_test_binary(target_dir, test_target)
    return emit_wpt_rows_receipt(
        report_path=report_path,
        gate=gate,
        corpus_name=corpus_name,
        binary_path=binary_path,
        argv=argv,
        started_at=started_at,
        ended_at=ended_at,
        repo_root=repo_root,
        git_state=git_state,
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Emit v2 receipts for spec parser suites")
    parser.add_argument("--out-dir", required=True, type=Path)
    parser.add_argument("--repo-root", type=Path, default=Path("."))
    parser.add_argument("--corpora-dir", type=Path, default=None)
    parser.add_argument("--target-dir", type=Path, default=None)
    args = parser.parse_args(argv)

    repo_root = args.repo_root.resolve()
    corpora_dir = (
        args.corpora_dir.resolve()
        if args.corpora_dir is not None
        else Path(os.environ.get("AUX_CORPORA_DIR", str(repo_root / ".corpora"))).resolve()
    )
    target_dir = (
        args.target_dir.resolve()
        if args.target_dir is not None
        else Path(os.environ.get("CARGO_TARGET_DIR", str(repo_root / "target"))).resolve()
    )
    out_dir = args.out_dir.resolve()
    out_dir.mkdir(parents=True, exist_ok=True)

    parse_suite_pins((repo_root / "corpus-pins.toml").read_text(encoding="utf-8"))
    git_state = receipt.probe_git(repo_root)
    if git_state["dirty"]:
        print("spec_receipts: refusing to run on a dirty git tree", file=sys.stderr)
        return 1

    env = dict(os.environ)
    env["AUX_CORPORA_DIR"] = str(corpora_dir)
    env["CARGO_TARGET_DIR"] = str(target_dir)

    subprocess.run(
        ["cargo", "build", "-p", "ae-testing", "--bin", "html5lib_runner", "--bin", "wast_runner"],
        cwd=repo_root,
        env=env,
        check=True,
    )

    emitted: list[Path] = []
    html5lib_bin = target_dir / "debug" / "html5lib_runner"
    wast_bin = target_dir / "debug" / "wast_runner"

    for name, extra_args in [
        (
            "html5lib-tokenizer.json",
            ["--tests", str(repo_root / "crates/ae-html/tests/html5lib/tokenizer")],
        ),
        (
            "html5lib-tree.json",
            ["--tree", "--tests", str(repo_root / "crates/ae-html/tests/html5lib/tree-construction")],
        ),
    ]:
        report = out_dir / name
        subprocess.run([str(html5lib_bin), *extra_args, "--out", str(report)], cwd=repo_root, env=env, check=True)
        sidecar = receipt.receipt_path_for(report)
        receipt.check_file(sidecar, verify_raw=True)
        emitted.append(sidecar)

    wast_report = out_dir / "wasm-spec.json"
    wast_proc = subprocess.run(
        [str(wast_bin), "--corpus-dir", str(corpora_dir / "wasm-spec/test/core"), "--out", str(wast_report)],
        cwd=repo_root,
        env=env,
        check=False,
    )
    if wast_proc.returncode not in (0, 1) or not wast_report.is_file():
        print(f"spec_receipts: wast_runner failed with exit {wast_proc.returncode}", file=sys.stderr)
        return 1
    wast_sidecar = receipt.receipt_path_for(wast_report)
    receipt.check_file(wast_sidecar, verify_raw=True)
    emitted.append(wast_sidecar)

    for package, test_target, env_var, report_name, gate in [
        ("ae-url", "wpt_rows", "AUX_WPT_REPORT", "wpt-url.json", "wpt-rows/wpt/url"),
        ("ae-url", "url_search_params", "AUX_URL_PARAMS_REPORT", "wpt-url-search-params.json", "wpt-rows/wpt/url-search-params"),
        ("ae-encoding", "wpt_encoding", "AUX_WPT_ENCODING_REPORT", "wpt-encoding.json", "wpt-rows/wpt/encoding"),
        ("ae-net", "mime_types", "AUX_WPT_MIME_REPORT", "wpt-mimesniff.json", "wpt-rows/wpt/mimesniff"),
    ]:
        emitted.append(
            _run_cargo_row_suite(
                repo_root=repo_root,
                target_dir=target_dir,
                corpora_dir=corpora_dir,
                out_dir=out_dir,
                package=package,
                test_target=test_target,
                env_var=env_var,
                report_name=report_name,
                gate=gate,
                corpus_name="wpt",
                git_state=git_state,
            )
        )

    for sidecar in emitted:
        print(f"ok: {sidecar}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
