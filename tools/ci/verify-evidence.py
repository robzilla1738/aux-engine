#!/usr/bin/env python3
"""Collect one reproducible verification evidence directory for the roadmap.

Spec: Aux Engine ROADMAP-EXECUTION-GRAPH §1 work-queue row 1 requires, for one
host, a recorded revision, target and toolchain, the generated tables, the
pinned inputs, an IPC proof, smoke results and per-case comparisons. This tool
produces exactly that directory so a reviewer can reproduce the run instead of
trusting prose.

Recorded evidence (`<out>/summary.json` plus raw logs):

* `provenance` — commit, dirty-file digest, target triple and toolchain, so the
  measurement is tied to one tree and one compiler;
* `gates` — the `cargo xtask verify` gate list with the exit code of every
  named step (formatting, build, Clippy, workspace tests, specgen determinism,
  corpus smokes, parse audits, oracle smoke, fuzz compile, `cargo-deny`,
  unsafe-ledger/anti-slop audit, Oxlint);
* `specgen` — SHA-256 of every generated table, which is the determinism proof
  for the generated HTML/CSS/WebIDL/AAM data;
* `inputs` — the pinned corpora revisions plus the digest of
  `corpus-pins.toml` and of every committed per-case baseline;
* `ipc` — the sandboxed `ae-renderer` spawn/assignment/ping/shutdown round trip
  from `ae-kernel`, with the exact test names that carried it;
* `cases` — fresh runs of the committed WPT reftest and Test262 baselines
  ratcheted case by case against `evidence/`.

Exit codes: 0 when every recorded gate is green, 1 when any gate fails, 2 on a
usage error. A failing gate still writes the directory: the receipt of a red
run is worth keeping.

Usage (from the repository root):

    python3 -B tools/ci/verify-evidence.py --out evidence/verify-2026-12-17
    python3 -B tools/ci/verify-evidence.py --out target/verify --skip-verify

`--skip-verify` reuses an existing `target` build and only records provenance,
inputs, IPC and per-case comparisons.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path

SCHEMA = "aux-engine/verify-evidence/1"
GENERATOR = "aux-engine/verify-evidence.py"
REFTEST_SUITES = ("css-color", "css-display", "css-nesting", "css-shadow")
TEST262_SUITES = (
    "arguments",
    "while",
    "less-than",
    "modulus",
    "array-from",
    "array-map",
    "array-filter",
    "array-every",
    "array-some",
)
TEST262_DIRECTORIES = {
    "arguments": "language/arguments-object",
    "while": "language/statements/while",
    "less-than": "language/expressions/less-than",
    "modulus": "language/expressions/modulus",
    "array-from": "built-ins/Array/from",
    "array-map": "built-ins/Array/prototype/map",
    "array-filter": "built-ins/Array/prototype/filter",
    "array-every": "built-ins/Array/prototype/every",
    "array-some": "built-ins/Array/prototype/some",
}
# Gate identifiers are parsed from the verified command lines so a skipped or
# reordered gate is visible in the receipt instead of implicit. A command is
# classified by its first argument whose basename starts with a gate heading,
# which covers `cargo fmt --all`, `node tools/ci/provision-corpora.ts`,
# `cargo xtask verify` and the runner binaries alike.
GATE_HEADINGS = (
    "provision",
    "verify",
    "fmt",
    "build",
    "clippy",
    "test",
    "specgen",
    "smoke",
    "audit",
    "oracle",
    "fuzz",
    "deny",
    "ledger",
    "oxlint",
)
CORPORA = ("wpt", "test262", "html5lib-tests")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def run(command: list[str], log: Path) -> int:
    """Run one command, tee its combined output to `log`, return the status."""
    with log.open("wb") as sink:
        completed = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        sink.write(b"$ " + " ".join(command).encode() + b"\n")
        sink.write(completed.stdout)
        sink.write(b"\nexit=" + str(completed.returncode).encode() + b"\n")
    return completed.returncode


def capture(command: list[str]) -> tuple[int, str]:
    completed = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    return completed.returncode, completed.stdout


def provenance() -> dict:
    code, status = capture(["git", "status", "--porcelain=v1"])
    dirty_lines = [line for line in status.splitlines() if line.strip()]
    _, revision = capture(["git", "rev-parse", "HEAD"])
    _, rustc = capture(["rustc", "--version", "--verbose"])
    _, cargo = capture(["cargo", "--version"])
    _, uname = capture(["uname", "-sm"])
    _, python = capture(["python3", "--version"])
    understanding = {}
    for line in rustc.splitlines():
        key, _, value = line.partition(":")
        if key in {"binary", "commit-hash", "commit-date", "host", "release"}:
            understanding[key] = value.strip()
    return {
        "commit": revision.strip(),
        "dirty": bool(dirty_lines),
        "dirty_digest": hashlib.sha256("\n".join(sorted(dirty_lines)).encode()).hexdigest(),
        "dirty_files": len(dirty_lines),
        "status_exit": code,
        "toolchain": understanding,
        "cargo": cargo.strip(),
        "uname": uname.strip(),
        "python": python.strip(),
    }


def gate_name(command: str) -> str:
    """Classify one command line by its first gate heading argument."""
    for token in command.split()[1:]:
        stem = Path(token).name.split(".")[0].lower()
        for heading in GATE_HEADINGS:
            if stem.startswith(heading):
                return heading
    return "other"


def gate_list(log: Path) -> list[dict]:
    """Turn the verify log into an ordered gate list with per-gate status."""
    if not log.exists():
        return []
    text = log.read_text(errors="replace")
    gates: list[dict] = []
    current = None
    for line in text.splitlines():
        if line.startswith("$ "):
            command = line[2:].strip()
            current = {"command": command, "name": gate_name(command)}
            gates.append(current)
        elif line.startswith("exit=") and current is not None:
            current["exit"] = int(line[5:].strip() or "1")
            if current["exit"] != 0:
                current["status"] = "fail"
            current = None
    for gate in gates:
        gate.setdefault("exit", 1)
        gate.setdefault("status", "pass" if gate["exit"] == 0 else "fail")
    present = {gate["name"] for gate in gates}
    missing = [name for name in GATE_HEADINGS if name not in present]
    gates.append({"name": "missing-headings", "status": "pass" if not missing else "fail", "missing": missing})
    return gates


def specgen_tables(root: Path) -> list[dict]:
    tables = root / "target/specgen-verify"
    if not tables.is_dir():
        return []
    rows = []
    for path in sorted(tables.rglob("*")):
        if path.is_file():
            rows.append({"path": str(path.relative_to(root)), "sha256": sha256_file(path), "bytes": path.stat().st_size})
    return rows


def pinned_inputs(root: Path) -> dict:
    corpora = {}
    for name in CORPORA:
        directory = root / ".corpora" / name
        if directory.is_dir():
            code, out = capture(["git", "-C", str(directory), "rev-parse", "HEAD"])
            corpora[name] = out.strip() if code == 0 else "present, revision unknown"
        else:
            corpora[name] = "absent"
    baselines = {}
    for path in sorted((root / "evidence").glob("**/*.json")):
        if "reftests" in path.parts or path.name.startswith("test262-"):
            baselines[str(path.relative_to(root))] = sha256_file(path)
    pins = root / "corpus-pins.toml"
    return {
        "corpora": corpora,
        "corpus_pins_sha256": sha256_file(pins) if pins.is_file() else None,
        "baselines": baselines,
    }


def ipc_proof(root: Path, log_path: Path) -> dict:
    status = run(["cargo", "test", "-p", "ae-kernel", "--", "--nocapture"], log_path)
    text = log_path.read_text(errors="replace")
    tests = re.findall(r"^test (\S+) \.\.\. (\w+)", text, re.MULTILINE)
    passed = sum(1 for _, verdict in tests if verdict == "ok")
    failed = [name for name, verdict in tests if verdict != "ok"]
    sandboxed = [name for name, _ in tests if "sandbox" in name or "spawn" in name or "ipc" in name]
    return {
        "exit": status,
        "status": "pass" if status == 0 else "fail",
        "tests_passed": passed,
        "tests_failed": failed,
        "sandbox_tests": sandboxed,
        "log": str(log_path.relative_to(root)),
    }


def ratchet(root: Path, gate: str, baseline: Path, current: Path, log: Path) -> dict:
    status = run([sys.executable, "-B", f"tools/evidence/{gate}_ratchet.py", str(baseline), str(current)], log)
    return {"baseline": str(baseline.relative_to(root)), "exit": status, "status": "pass" if status == 0 else "fail", "log": str(log.relative_to(root))}


def case_comparisons(root: Path, out: Path) -> list[dict]:
    rows = []
    reftest_dir = out / "reftests"
    reftest_dir.mkdir(parents=True, exist_ok=True)
    runner = root / "target/debug/wpt_reftest_runner"
    for suite in REFTEST_SUITES:
        current = reftest_dir / f"{suite}.json"
        if runner.is_file():
            run(
                [str(runner), "--corpus-root", ".corpora/wpt", "--tests", f".corpora/wpt/css/{suite}", "--artifact-paths", "none", "--out", str(current)],
                reftest_dir / f"{suite}.log",
            )
        baseline = root / "evidence/reftests" / f"{suite}.json"
        if current.is_file() and baseline.is_file():
            rows.append({"suite": f"reftest:{suite}", **ratchet(root, "reftest", baseline, current, reftest_dir / f"{suite}.ratchet.log")})
    test262_dir = out / "test262"
    test262_dir.mkdir(parents=True, exist_ok=True)
    runner = root / "target/debug/test262_runner"
    for suite in TEST262_SUITES:
        current = test262_dir / f"{suite}-all.json"
        baseline = root / f"evidence/test262-{suite}-all.json"
        if runner.is_file():
            run(
                [
                    str(runner),
                    "--tests",
                    f".corpora/test262/test/{TEST262_DIRECTORIES[suite]}",
                    "--harness",
                    ".corpora/test262/harness",
                    "--tier",
                    "all",
                    "--jobs",
                    "3",
                    "--out",
                    str(current),
                ],
                test262_dir / f"{suite}.log",
            )
        if current.is_file() and baseline.is_file():
            rows.append({"suite": f"test262:{suite}", **ratchet(root, "test262", baseline, current, test262_dir / f"{suite}.ratchet.log")})
    return rows


def report(summary: dict) -> str:
    lines = [
        "# Verification evidence",
        "",
        f"- Schema: `{summary['schema']}`",
        f"- Commit: `{summary['provenance']['commit']}`",
        f"- Dirty tree: `{summary['provenance']['dirty']}` ({summary['provenance']['dirty_files']} files, digest `{summary['provenance']['dirty_digest']}`)",
        f"- Target: `{summary['provenance']['uname']}` / `{summary['provenance']['toolchain'].get('host', '?')}`",
        f"- rustc: `{summary['provenance']['toolchain'].get('release', '?')}` (`{summary['provenance']['toolchain'].get('commit-hash', '?')}`)",
        f"- cargo: `{summary['provenance']['cargo']}`",
        "",
        "## Gates",
        "",
        "| Gate | Status |",
        "| --- | --- |",
    ]
    for gate in summary["gates"]:
        lines.append(f"| `{gate['name']}` | {gate['status']} |")
    lines += ["", "## IPC proof", "", f"- Status: {summary['ipc']['status']} ({summary['ipc']['tests_passed']} tests passed)"]
    for name in summary["ipc"]["sandbox_tests"]:
        lines.append(f"- sandbox test: `{name}`")
    lines += ["", "## Per-case comparisons", "", "| Suite | Status |", "| --- | --- |"]
    for row in summary["cases"]:
        lines.append(f"| `{row['suite']}` | {row['status']} |")
    lines += ["", f"## Generated tables", "", f"{len(summary['specgen'])} tables hashed under `target/specgen-verify`."]
    lines += ["", "## Pinned inputs", ""]
    for name, revision in summary["inputs"]["corpora"].items():
        lines.append(f"- `{name}`: `{revision}`")
    lines.append("")
    lines.append(f"All green: **{summary['all_green']}**")
    lines.append("")
    return "\n".join(lines)


def write(out: Path, name: str, document: dict) -> None:
    (out / name).write_text(json.dumps(document, indent=2, sort_keys=True) + "\n")


def receipt_counts(summary: dict) -> tuple[int, int, int]:
    """Count every condition checked by `summary["all_green"]` as (pass, fail, unrun)."""
    passed = 0
    failed = 0
    unrun = 0
    for row in summary["gates"]:
        if row["status"] == "pass":
            passed += 1
        elif row["status"] == "fail":
            failed += 1
        else:
            unrun += 1
    ipc_status = summary["ipc"]["status"]
    if ipc_status == "pass":
        passed += 1
    elif ipc_status == "fail":
        failed += 1
    else:
        unrun += 1
    if summary["specgen"]:
        passed += 1
    else:
        failed += 1
    if not summary["cases"]:
        failed += 1
    for row in summary["cases"]:
        if row["status"] == "pass":
            passed += 1
        elif row["status"] == "fail":
            failed += 1
        else:
            unrun += 1
    return passed, failed, unrun


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--skip-verify", action="store_true", help="reuse the existing build")
    args = parser.parse_args(argv)

    root = Path.cwd()
    repo_root = Path(__file__).resolve().parents[2]
    sys.path.insert(0, str(repo_root / "tools" / "evidence"))
    import receipt as receipt_v2

    try:
        git_state = receipt_v2.probe_git(repo_root)
    except receipt_v2.ReceiptError as error:
        print(f"verify-evidence: {error}", file=sys.stderr)
        return 1
    started_at = receipt_v2.now_rfc3339_utc()
    out = (root / args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)

    summary: dict = {"schema": SCHEMA, "generator": GENERATOR, "provenance": provenance()}
    summary["gates"] = gate_list(out / "verify.log")
    if not args.skip_verify:
        run(["cargo", "xtask", "verify"], out / "verify.log")
        summary["gates"] = gate_list(out / "verify.log")
    summary["specgen"] = specgen_tables(root)
    summary["inputs"] = pinned_inputs(root)
    summary["ipc"] = ipc_proof(root, out / "ipc.log")
    summary["cases"] = case_comparisons(root, out)
    summary["all_green"] = (
        all(gate["status"] == "pass" for gate in summary["gates"])
        and summary["ipc"]["status"] == "pass"
        and bool(summary["cases"])
        and all(row["status"] == "pass" for row in summary["cases"])
        and bool(summary["specgen"])
    )
    ended_at = receipt_v2.now_rfc3339_utc()

    write(out, "summary.json", summary)
    (out / "report.md").write_text(report(summary))
    passed, failed, unrun = receipt_counts(summary)
    try:
        receipt_v2.write_receipt_for_file(
            out / "summary.json",
            gate="ci/verify-evidence",
            repo_root=repo_root,
            binary_path=Path(__file__).resolve(),
            argv=[sys.argv[0], *argv],
            started_at=started_at,
            ended_at=ended_at,
            corpus=receipt_v2.make_corpus("workspace-verify"),
            selection=receipt_v2.make_selection("subset" if args.skip_verify else "full", "skip-verify" if args.skip_verify else None, None),
            counts=receipt_v2.make_counts(passed=passed, failed=failed, unrun=unrun),
            process_model="orchestrator",
            git_state=git_state,
        )
    except (receipt_v2.ReceiptError, OSError) as error:
        print(f"verify-evidence: {error}", file=sys.stderr)
        return 1
    print(f"evidence written to {out}")
    print(f"all green: {summary['all_green']}")
    return 0 if summary["all_green"] else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
