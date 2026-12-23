#!/usr/bin/env python3
"""Aux Engine fuzz farm: persistent corpora, execution, Rule-10-safe triage,
minimization, and coverage reporting.

Environment:
  AUX_CORPORA_DIR  If set, persistent corpora default to
                   $AUX_CORPORA_DIR/fuzz/corpus (otherwise fuzz/corpus).
  AUX_FUZZ_TRIAGE_DIR
                   Optional private directory for unredacted crash logs
                   (defaults to <corpus-dir>/.triage, mode 0700).
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import functools
import hashlib
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import time
import tomllib

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
DEFAULT_FUZZ_DIR = REPO_ROOT / "fuzz"
ARTIFACT_PREFIXES = ("crash-", "timeout-", "oom-", "leak-", "slow-unit-")
TARGET_CPU_HOURS_GOAL = 72.0

HEX_ADDR_RE = re.compile(r"0x[0-9a-fA-F]+")
PID_PREFIX_RE = re.compile(r"==\d+==")
TMP_PATH_RE = re.compile(r"/tmp/[^\s:]+|/var/folders/[^\s:]+")
PANIC_RE = re.compile(r"panicked at ([^:\n]+:\d+:\d+)")
ASAN_SUMMARY_RE = re.compile(r"SUMMARY:\s*([^\n]+)")
LIBFUZZER_ERR_RE = re.compile(r"ERROR:\s*libFuzzer:\s*([^\n]+)")


@dataclass(frozen=True)
class CrashRecord:
    target: str
    kind: str
    signature_id: str
    signature: str
    artifact_sha256: str
    size_bytes: int
    artifact_path: pathlib.Path
    minimized_path: pathlib.Path | None = None


def default_corpus_dir() -> pathlib.Path:
    env = os.environ.get("AUX_CORPORA_DIR")
    if env:
        return pathlib.Path(env) / "fuzz" / "corpus"
    return DEFAULT_FUZZ_DIR / "corpus"


def default_triage_dir(corpus_dir: pathlib.Path) -> pathlib.Path:
    env = os.environ.get("AUX_FUZZ_TRIAGE_DIR")
    if env:
        return pathlib.Path(env)
    return corpus_dir / ".triage"


def load_targets(fuzz_dir: pathlib.Path) -> list[str]:
    manifest = tomllib.loads((fuzz_dir / "Cargo.toml").read_text(encoding="utf-8"))
    targets = [
        entry["name"]
        for entry in manifest.get("bin", [])
        if pathlib.Path(entry["path"]).parts[:1] == ("fuzz_targets",)
    ]
    return sorted(targets)


def current_engine_sha(repo_root: pathlib.Path) -> str:
    result = subprocess.run(
        ["git", "rev-parse", "HEAD"],
        cwd=repo_root,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode == 0:
        return result.stdout.strip()
    return "unknown"


def ensure_private_dir(path: pathlib.Path) -> None:
    path.mkdir(parents=True, exist_ok=True)
    os.chmod(path, 0o700)


def write_private_json(path: pathlib.Path, payload: dict[str, object]) -> None:
    ensure_private_dir(path.parent)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as handle:
        json.dump(payload, handle, indent=2, sort_keys=True)
        handle.write("\n")


def sha256_file(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65_536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def artifact_kind(name: str) -> str:
    for prefix in ARTIFACT_PREFIXES:
        if name.startswith(prefix):
            return prefix.rstrip("-")
    return "crash"


def extract_signature(log_text: str, kind: str) -> tuple[str, str]:
    for pattern, label in (
        (ASAN_SUMMARY_RE, "sanitizer"),
        (PANIC_RE, "panic"),
        (LIBFUZZER_ERR_RE, "libfuzzer"),
    ):
        match = pattern.search(log_text)
        if match:
            raw = f"{label}:{match.group(1).strip()}"
            normalized = TMP_PATH_RE.sub("<tmp>", PID_PREFIX_RE.sub("==PID==", HEX_ADDR_RE.sub("0xADDR", raw)))
            sig_id = hashlib.sha256(normalized.encode("utf-8")).hexdigest()[:12]
            return sig_id, normalized
    normalized = f"{kind}:unclassified"
    return hashlib.sha256(normalized.encode("utf-8")).hexdigest()[:12], normalized


def list_artifacts(artifacts_dir: pathlib.Path, target: str | None = None) -> list[pathlib.Path]:
    if not artifacts_dir.is_dir():
        return []
    dirs = [artifacts_dir / target] if target else sorted(p for p in artifacts_dir.iterdir() if p.is_dir())
    found: list[pathlib.Path] = []
    for sub in dirs:
        if not sub.is_dir():
            continue
        for entry in sorted(sub.iterdir()):
            if entry.is_file() and entry.name.startswith(ARTIFACT_PREFIXES):
                found.append(entry)
    return found


def sync_seeds_for_target(fuzz_dir: pathlib.Path, corpus_dir: pathlib.Path, target: str) -> int:
    dest = corpus_dir / target
    dest.mkdir(parents=True, exist_ok=True)
    seed_dir = fuzz_dir / "seeds" / target
    if not seed_dir.is_dir():
        return 0
    copied = 0
    for src in sorted(seed_dir.iterdir()):
        if not src.is_file():
            continue
        dst = dest / src.name
        if not dst.exists():
            shutil.copy2(src, dst)
            copied += 1
    return copied


def stats_path(corpus_dir: pathlib.Path) -> pathlib.Path:
    return corpus_dir / ".meta" / "stats.json"


def load_stats(corpus_dir: pathlib.Path) -> dict[str, object]:
    path = stats_path(corpus_dir)
    if not path.is_file():
        return {"targets": {}}
    return json.loads(path.read_text(encoding="utf-8"))


def record_run_stats(
    corpus_dir: pathlib.Path,
    target: str,
    elapsed_seconds: float,
    exit_code: int,
    crash_count: int,
    engine_sha: str,
) -> None:
    data = load_stats(corpus_dir)
    targets = data.setdefault("targets", {})
    if not isinstance(targets, dict):
        targets = {}
        data["targets"] = targets
    entry = targets.get(target, {"cpu_seconds": 0.0, "runs": 0, "crashes_seen": 0})
    entry["cpu_seconds"] = round(float(entry.get("cpu_seconds", 0.0)) + elapsed_seconds, 3)
    entry["runs"] = int(entry.get("runs", 0)) + 1
    entry["crashes_seen"] = int(entry.get("crashes_seen", 0)) + crash_count
    entry["last_exit_code"] = exit_code
    entry["last_engine_sha"] = engine_sha
    targets[target] = entry
    path = stats_path(corpus_dir)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")


@functools.cache
def host_triple() -> str:
    """The nightly toolchain's own target.

    A prebuilt cargo-fuzz defaults to the target it was built for, which on
    Linux is musl, where the address sanitizer cannot run.
    """
    version = subprocess.run(
        ["rustc", "+nightly", "-vV"], capture_output=True, text=True, check=True
    ).stdout
    for line in version.splitlines():
        if line.startswith("host: "):
            return line.removeprefix("host: ").strip()
    raise RuntimeError("rustc -vV names no host")


def run_minimize(
    fuzz_dir: pathlib.Path,
    target: str,
    input_path: pathlib.Path,
    output_path: pathlib.Path,
    runs: int,
    timeout_s: int,
) -> subprocess.CompletedProcess[str]:
    output_path.parent.mkdir(parents=True, exist_ok=True)
    cmd = [
        "cargo",
        "+nightly",
        "fuzz",
        "tmin",
        "--target",
        host_triple(),
        "--fuzz-dir",
        str(fuzz_dir),
        target,
        str(input_path),
        "--",
        f"-runs={runs}",
        f"-timeout={timeout_s}",
        f"-exact_artifact_path={output_path}",
    ]
    return subprocess.run(cmd, cwd=fuzz_dir.parent, capture_output=True, text=True, check=False)


def triage_artifact(
    fuzz_dir: pathlib.Path,
    artifact: pathlib.Path,
    triage_dir: pathlib.Path,
    log_text: str | None,
    do_minimize: bool,
    min_runs: int,
    timeout_s: int,
) -> CrashRecord:
    target = artifact.parent.name
    kind = artifact_kind(artifact.name)
    digest = sha256_file(artifact)
    size_bytes = artifact.stat().st_size

    combined_log = log_text or ""
    if not combined_log and (fuzz_dir / "Cargo.toml").is_file():
        probe = subprocess.run(
            [
                "cargo",
                "+nightly",
                "fuzz",
                "run",
                "--target",
                host_triple(),
                "--fuzz-dir",
                str(fuzz_dir),
                target,
                str(artifact),
                "--",
                f"-timeout={timeout_s}",
                "-runs=0",
            ],
            cwd=fuzz_dir.parent,
            capture_output=True,
            text=True,
            check=False,
        )
        combined_log = f"{probe.stdout}\n{probe.stderr}"

    sig_id, signature = extract_signature(combined_log, kind)
    minimized_path: pathlib.Path | None = None
    if do_minimize:
        candidate = triage_dir / "minimized" / target / f"{kind}-{sig_id}"
        res = run_minimize(fuzz_dir, target, artifact, candidate, min_runs, timeout_s)
        if candidate.is_file() and candidate.stat().st_size <= size_bytes:
            os.chmod(candidate, 0o600)
            minimized_path = candidate
        elif res.returncode != 0:
            candidate.unlink(missing_ok=True)

    meta_path = triage_dir / "records" / f"{target}-{sig_id}.json"
    # Rule 10: unredacted crash detail stays in mode-0600 local triage storage, never stdout.
    write_private_json(
        meta_path,
        {
            "target": target,
            "kind": kind,
            "signature_id": sig_id,
            "signature": signature,
            "artifact_sha256": digest,
            "size_bytes": size_bytes,
            "artifact_path": str(artifact),
            "minimized_path": str(minimized_path) if minimized_path else None,
            "minimized_bytes": minimized_path.stat().st_size if minimized_path else None,
            "log_excerpt": combined_log[-4096:],
        },
    )
    return CrashRecord(
        target=target,
        kind=kind,
        signature_id=sig_id,
        signature=signature,
        artifact_sha256=digest,
        size_bytes=size_bytes,
        artifact_path=artifact,
        minimized_path=minimized_path,
    )


def print_redacted_crash(record: CrashRecord, triage_dir: pathlib.Path) -> None:
    min_info = f" minimized={record.minimized_path.stat().st_size}B" if record.minimized_path else ""
    print(
        f"CRASH_REDACTED target={record.target} kind={record.kind} sig={record.signature_id} "
        f"sha256={record.artifact_sha256[:12]} bytes={record.size_bytes}{min_info} "
        f"private_record={triage_dir}/records/{record.target}-{record.signature_id}.json"
    )


def parse_llvm_cov_summary(report_json: str) -> dict[str, object]:
    payload = json.loads(report_json)
    totals = payload["data"][0]["totals"]
    return {
        "lines_percent": round(float(totals["lines"]["percent"]), 2),
        "lines_covered": int(totals["lines"]["covered"]),
        "lines_count": int(totals["lines"]["count"]),
        "regions_percent": round(float(totals["regions"]["percent"]), 2),
        "functions_percent": round(float(totals["functions"]["percent"]), 2),
    }


def find_llvm_cov() -> pathlib.Path | None:
    found = shutil.which("llvm-cov")
    if found:
        return pathlib.Path(found)
    sysroot_res = subprocess.run(
        ["rustc", "+nightly", "--print", "sysroot"],
        capture_output=True,
        text=True,
        check=False,
    )
    if sysroot_res.returncode != 0:
        return None
    sysroot = pathlib.Path(sysroot_res.stdout.strip())
    matches = sorted(sysroot.glob("lib/rustlib/*/bin/llvm-cov"))
    return matches[0] if matches else None


def cmd_list(args: argparse.Namespace) -> int:
    for target in load_targets(args.fuzz_dir):
        print(target)
    return 0


def cmd_sync_seeds(args: argparse.Namespace) -> int:
    targets = [args.target] if args.target else load_targets(args.fuzz_dir)
    total = 0
    for target in targets:
        copied = sync_seeds_for_target(args.fuzz_dir, args.corpus_dir, target)
        total += copied
        print(f"sync-seeds: {target}: copied {copied} new seed(s)")
    print(f"sync-seeds: total copied {total} into {args.corpus_dir}")
    return 0


def cmd_run(args: argparse.Namespace) -> int:
    available = load_targets(args.fuzz_dir)
    if args.all:
        targets = available
    elif args.target:
        if args.target not in available:
            print(f"farm: unknown target '{args.target}'", file=sys.stderr)
            return 2
        targets = [args.target]
    else:
        print("farm: pass --target <name> or --all", file=sys.stderr)
        return 2

    engine_sha = current_engine_sha(args.fuzz_dir.parent)
    triage_dir = args.triage_dir or default_triage_dir(args.corpus_dir)
    results: list[dict[str, object]] = []
    any_failure = False

    for target in targets:
        sync_seeds_for_target(args.fuzz_dir, args.corpus_dir, target)
        target_corpus = args.corpus_dir / target
        target_artifacts = args.artifacts_dir / target
        target_artifacts.mkdir(parents=True, exist_ok=True)
        before = set(list_artifacts(args.artifacts_dir, target))

        cmd = [
            "cargo",
            "+nightly",
            "fuzz",
            "run",
            "--target",
            host_triple(),
            "--fuzz-dir",
            str(args.fuzz_dir),
            target,
            str(target_corpus),
            "--",
            f"-max_total_time={args.time}",
            f"-timeout={args.timeout}",
            f"-max_len={args.max_len}",
            f"-artifact_prefix={target_artifacts}{os.sep}",
        ]
        if args.runs > 0:
            cmd.append(f"-runs={args.runs}")
        if args.seed is not None:
            cmd.append(f"-seed={args.seed}")
        cmd.extend(args.extra)

        started = time.monotonic()
        proc = subprocess.run(cmd, cwd=args.fuzz_dir.parent, capture_output=True, text=True, check=False)
        elapsed = time.monotonic() - started
        combined = f"{proc.stdout}\n{proc.stderr}"
        after = set(list_artifacts(args.artifacts_dir, target))
        new_artifacts = sorted(after - before)

        crash_sigs: list[str] = []
        for art in new_artifacts:
            record = triage_artifact(
                args.fuzz_dir,
                art,
                triage_dir,
                combined,
                do_minimize=args.minimize,
                min_runs=args.min_runs,
                timeout_s=args.timeout,
            )
            crash_sigs.append(record.signature_id)
            print_redacted_crash(record, triage_dir)

        record_run_stats(args.corpus_dir, target, elapsed, proc.returncode, len(new_artifacts), engine_sha)
        status = "ok" if proc.returncode == 0 and not new_artifacts else "fail"
        if status == "fail":
            any_failure = True
        if proc.returncode != 0 and not new_artifacts:
            # Nothing crashed, so this is Cargo's own complaint and holds no input.
            for line in proc.stderr.splitlines():
                if line.startswith("error"):
                    print(f"run: target={target} did not run: {line}", file=sys.stderr)
        corpus_files = sum(1 for p in target_corpus.iterdir() if p.is_file())
        print(
            f"run: target={target} status={status} exit={proc.returncode} "
            f"elapsed={elapsed:.2f}s corpus_files={corpus_files} new_artifacts={len(new_artifacts)}"
        )
        results.append(
            {
                "target": target,
                "status": status,
                "exit_code": proc.returncode,
                "elapsed_seconds": round(elapsed, 3),
                "corpus_files": corpus_files,
                "new_artifacts": len(new_artifacts),
                "crash_signatures": crash_sigs,
            }
        )

    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        report = {
            "schema": "aux-engine/fuzz-run/1",
            "engine_sha": engine_sha,
            "corpus_dir": str(args.corpus_dir),
            "targets": results,
        }
        args.report.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    return 1 if any_failure else 0


def cmd_triage(args: argparse.Namespace) -> int:
    triage_dir = args.triage_dir or default_triage_dir(args.corpus_dir)
    artifacts = list_artifacts(args.artifacts_dir, args.target)
    if not artifacts:
        print("triage: 0 artifacts")
        return 0

    seen: dict[tuple[str, str], CrashRecord] = {}
    for artifact in artifacts:
        record = triage_artifact(
            args.fuzz_dir,
            artifact,
            triage_dir,
            log_text=None,
            do_minimize=args.minimize,
            min_runs=args.min_runs,
            timeout_s=args.timeout,
        )
        key = (record.target, record.signature_id)
        if key not in seen or record.size_bytes < seen[key].size_bytes:
            seen[key] = record

    for record in sorted(seen.values(), key=lambda r: (r.target, r.signature_id)):
        print_redacted_crash(record, triage_dir)
    print(f"triage: {len(artifacts)} artifact(s) -> {len(seen)} unique signature(s)")
    return 1


def cmd_minimize(args: argparse.Namespace) -> int:
    if not args.input.is_file():
        print(f"minimize: input not found: {args.input}", file=sys.stderr)
        return 2
    before = args.input.stat().st_size
    res = run_minimize(args.fuzz_dir, args.target, args.input, args.out, args.runs, args.timeout)
    if not args.out.is_file():
        print(
            f"minimize: failed (exit={res.returncode}); no minimized artifact produced",
            file=sys.stderr,
        )
        return 1
    after = args.out.stat().st_size
    os.chmod(args.out, 0o600)
    print(f"minimize: target={args.target} before={before}B after={after}B out={args.out}")
    return 0


def cmd_cmin(args: argparse.Namespace) -> int:
    target_corpus = args.corpus_dir / args.target
    if not target_corpus.is_dir():
        print(f"cmin: corpus directory not found: {target_corpus}", file=sys.stderr)
        return 2
    before = sum(1 for p in target_corpus.iterdir() if p.is_file())
    if before == 0:
        print(f"cmin: target={args.target} corpus is empty", file=sys.stderr)
        return 1
    staging = args.corpus_dir / f".cmin-{args.target}-{os.getpid()}"
    if staging.exists():
        shutil.rmtree(staging)
    staging.mkdir(parents=True, exist_ok=True)
    # Invoke libFuzzer merge directly on the corpus filesystem to avoid cargo-fuzz cmin
    # failing with EXDEV when fuzz/ and $AUX_CORPORA_DIR sit on different volumes.
    cmd = [
        "cargo",
        "+nightly",
        "fuzz",
        "run",
        "--target",
        host_triple(),
        "--fuzz-dir",
        str(args.fuzz_dir),
        args.target,
        str(staging),
        str(target_corpus),
        "--",
        "-merge=1",
        f"-max_len={args.max_len}",
        f"-timeout={args.timeout}",
    ]
    res = subprocess.run(cmd, cwd=args.fuzz_dir.parent, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        shutil.rmtree(staging, ignore_errors=True)
        return res.returncode
    after = sum(1 for p in staging.iterdir() if p.is_file())
    if after == 0:
        shutil.rmtree(staging, ignore_errors=True)
        print(f"cmin: refused to replace {args.target} corpus with empty set", file=sys.stderr)
        return 1
    backup = args.corpus_dir / f".old-{args.target}-{os.getpid()}"
    target_corpus.rename(backup)
    staging.rename(target_corpus)
    shutil.rmtree(backup, ignore_errors=True)
    print(f"cmin: target={args.target} before={before} files after={after} files")
    return 0


def cmd_coverage(args: argparse.Namespace) -> int:
    llvm_cov = find_llvm_cov()
    if llvm_cov is None:
        print(
            "coverage: llvm-cov not found; install with: "
            "rustup component add llvm-tools-preview --toolchain nightly",
            file=sys.stderr,
        )
        return 1

    target_corpus = args.corpus_dir / args.target
    sync_seeds_for_target(args.fuzz_dir, args.corpus_dir, args.target)
    cov_res = subprocess.run(
        [
            "cargo",
            "+nightly",
            "fuzz",
            "coverage",
            "--target",
            host_triple(),
            "--fuzz-dir",
            str(args.fuzz_dir),
            args.target,
            str(target_corpus),
        ],
        cwd=args.fuzz_dir.parent,
        capture_output=True,
        text=True,
        check=False,
    )
    if cov_res.returncode != 0:
        print(cov_res.stderr, file=sys.stderr)
        return cov_res.returncode

    profdata = args.fuzz_dir / "coverage" / args.target / "coverage.profdata"
    if not profdata.is_file():
        print(f"coverage: profdata not generated at {profdata}", file=sys.stderr)
        return 1

    search_roots = [args.fuzz_dir.parent / "target", args.fuzz_dir / "target"]
    if "CARGO_TARGET_DIR" in os.environ:
        search_roots.insert(0, pathlib.Path(os.environ["CARGO_TARGET_DIR"]))
    candidates: list[pathlib.Path] = []
    for root in search_roots:
        for pattern in (
            f"*/coverage/*/release/{args.target}",
            f"*/coverage/*/{args.target}",
            f"coverage/*/{args.target}",
        ):
            candidates.extend(sorted(root.glob(pattern)))
        if candidates:
            break
    if not candidates:
        roots = ", ".join(str(r) for r in search_roots)
        print(f"coverage: coverage binary for '{args.target}' not found under {roots}", file=sys.stderr)
        return 1

    export_res = subprocess.run(
        [
            str(llvm_cov),
            "export",
            str(candidates[-1]),
            f"--instr-profile={profdata}",
            "--summary-only",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    if export_res.returncode != 0:
        print(export_res.stderr, file=sys.stderr)
        return export_res.returncode

    summary = parse_llvm_cov_summary(export_res.stdout)
    summary["target"] = args.target
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(
        f"coverage: target={args.target} lines={summary['lines_percent']}% "
        f"({summary['lines_covered']}/{summary['lines_count']}) "
        f"regions={summary['regions_percent']}% functions={summary['functions_percent']}%"
    )
    return 0


def cmd_status(args: argparse.Namespace) -> int:
    stats = load_stats(args.corpus_dir).get("targets", {})
    if not isinstance(stats, dict):
        stats = {}
    targets = load_targets(args.fuzz_dir)
    for target in targets:
        cdir = args.corpus_dir / target
        c_files = [p for p in cdir.iterdir() if p.is_file()] if cdir.is_dir() else []
        c_bytes = sum(p.stat().st_size for p in c_files)
        sdir = args.fuzz_dir / "seeds" / target
        seeds = sum(1 for p in sdir.iterdir() if p.is_file()) if sdir.is_dir() else 0
        open_artifacts = len(list_artifacts(args.artifacts_dir, target))
        cpu_hours = float(stats.get(target, {}).get("cpu_seconds", 0.0)) / 3600.0
        print(
            f"{target:26s} seeds={seeds:3d} corpus={len(c_files):4d} ({c_bytes:8d}B) "
            f"cpu={cpu_hours:6.3f}/{TARGET_CPU_HOURS_GOAL:.1f}h open_artifacts={open_artifacts}"
        )
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fuzz-dir", type=pathlib.Path, default=DEFAULT_FUZZ_DIR)
    parser.add_argument("--corpus-dir", type=pathlib.Path, default=default_corpus_dir())
    parser.add_argument("--artifacts-dir", type=pathlib.Path, default=DEFAULT_FUZZ_DIR / "artifacts")
    parser.add_argument("--triage-dir", type=pathlib.Path, default=None)

    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("list", help="List registered libFuzzer targets")

    p_sync = sub.add_parser("sync-seeds", help="Copy tracked seeds into persistent corpora")
    p_sync.add_argument("--target", default=None)

    p_run = sub.add_parser("run", help="Run one or all fuzz targets with persistent corpora")
    p_run.add_argument("--target", default=None)
    p_run.add_argument("--all", action="store_true")
    p_run.add_argument("--time", type=int, default=5, help="Max total seconds per target")
    p_run.add_argument("--runs", type=int, default=0, help="Optional fixed run count")
    p_run.add_argument("--timeout", type=int, default=5, help="Per-input timeout seconds")
    p_run.add_argument("--max-len", type=int, default=262_144)
    p_run.add_argument("--seed", type=int, default=None)
    p_run.add_argument("--minimize", action="store_true")
    p_run.add_argument("--min-runs", type=int, default=2000)
    p_run.add_argument("--report", type=pathlib.Path, default=None)
    p_run.add_argument("--extra", nargs=argparse.REMAINDER, default=[])

    p_triage = sub.add_parser("triage", help="Deduplicate and redact crash artifacts")
    p_triage.add_argument("--target", default=None)
    p_triage.add_argument("--minimize", action="store_true")
    p_triage.add_argument("--min-runs", type=int, default=2000)
    p_triage.add_argument("--timeout", type=int, default=5)

    p_min = sub.add_parser("minimize", help="Minimize one crashing input with cargo-fuzz tmin")
    p_min.add_argument("--target", required=True)
    p_min.add_argument("--input", type=pathlib.Path, required=True)
    p_min.add_argument("--out", type=pathlib.Path, required=True)
    p_min.add_argument("--runs", type=int, default=4000)
    p_min.add_argument("--timeout", type=int, default=5)

    p_cmin = sub.add_parser("cmin", help="Minimize a target's persistent corpus")
    p_cmin.add_argument("--target", required=True)
    p_cmin.add_argument("--max-len", type=int, default=262_144)
    p_cmin.add_argument("--timeout", type=int, default=5)

    p_cov = sub.add_parser("coverage", help="Collect LLVM coverage summary for a target")
    p_cov.add_argument("--target", required=True)
    p_cov.add_argument("--out", type=pathlib.Path, default=None)

    sub.add_parser("status", help="Show corpus sizes, CPU-hour totals, and open artifacts")
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    handlers = {
        "list": cmd_list,
        "sync-seeds": cmd_sync_seeds,
        "run": cmd_run,
        "triage": cmd_triage,
        "minimize": cmd_minimize,
        "cmin": cmd_cmin,
        "coverage": cmd_coverage,
        "status": cmd_status,
    }
    return handlers[args.command](args)


if __name__ == "__main__":
    raise SystemExit(main())
