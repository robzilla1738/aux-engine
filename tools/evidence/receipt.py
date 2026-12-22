#!/usr/bin/env python3
"""Canonical `aux-engine/receipt/2` schema validator, emitter, and CLI checker.

Spec: Aux Engine ROADMAP §9.2 (`aux-engine/receipt/2`) and §9.3 (anti-gaming rules).
Runners never store `verdict`; the scoreboard computes it from `selection`,
`counts`, clean provenance, and diagnostics.

Usage:

    python3 tools/evidence/receipt.py --check <receipt.json> [--verify-raw]
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import platform
import re
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

SCHEMA = "aux-engine/receipt/2"
REQUIRED_TOP_LEVEL_KEYS = (
    "schema",
    "gate",
    "runId",
    "engineSha",
    "dirty",
    "treeHash",
    "binarySha256",
    "buildProfile",
    "rustc",
    "rustflags",
    "argv",
    "toolSha",
    "startedAt",
    "endedAt",
    "host",
    "corpus",
    "selection",
    "counts",
    "tolerance",
    "timeoutMs",
    "processModel",
    "reference",
    "design",
    "estimate",
    "aa",
    "rawSamples",
)
COUNT_FIELDS = (
    "total",
    "executed",
    "pass",
    "fail",
    "error",
    "timeout",
    "crash",
    "skip",
    "unrun",
    "manual",
)
SHA1_RE = re.compile(r"^[0-9a-f]{40}$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
RFC3339_RE = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$")


class ReceiptError(ValueError):
    """Validation or emission failure for an aux-engine/receipt/2 document."""


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def receipt_path_for(report_path: Path) -> Path:
    name = report_path.name
    if name.endswith(".json") and len(name) > len(".json"):
        return report_path.with_name(f"{name[:-len('.json')]}.receipt.json")
    return report_path.with_name(f"{name}.receipt.json")


def now_rfc3339_utc() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def make_corpus(
    name: str,
    *,
    revision: str | None = None,
    digest: str | None = None,
    patch_digest: str | None = None,
) -> dict[str, str | None]:
    return {
        "name": name,
        "revision": revision,
        "digest": digest,
        "patchDigest": patch_digest,
    }


def make_selection(
    kind: str,
    expression: str | None,
    inventory_count: int | None,
) -> dict[str, str | int | None]:
    return {
        "kind": kind,
        "expression": expression,
        "inventoryCount": inventory_count,
    }


def make_counts(
    *,
    passed: int = 0,
    failed: int = 0,
    error: int = 0,
    timeout: int = 0,
    crash: int = 0,
    skip: int = 0,
    unrun: int = 0,
    manual: int = 0,
) -> dict[str, int]:
    executed = passed + failed + error + timeout + crash
    total = executed + skip + unrun + manual
    return {
        "total": total,
        "executed": executed,
        "pass": passed,
        "fail": failed,
        "error": error,
        "timeout": timeout,
        "crash": crash,
        "skip": skip,
        "unrun": unrun,
        "manual": manual,
    }


def _git_stdout(repo_root: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=repo_root,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise ReceiptError(f"git {' '.join(args)} failed: {proc.stderr.strip()}")
    return proc.stdout.strip()


def _command_line(*args: str) -> str | None:
    try:
        proc = subprocess.run(args, capture_output=True, text=True, check=False)
    except OSError:
        return None
    if proc.returncode != 0:
        return None
    text = proc.stdout.strip()
    return text or None


def probe_git(repo_root: Path) -> dict[str, object]:
    return {
        "engineSha": _git_stdout(repo_root, "rev-parse", "HEAD"),
        "treeHash": _git_stdout(repo_root, "rev-parse", "HEAD^{tree}"),
        "dirty": bool(_git_stdout(repo_root, "status", "--porcelain", "--untracked-files=normal")),
    }


def probe_host() -> dict[str, object]:
    system = platform.system().lower()
    os_name = {"darwin": "macos", "win32": "windows"}.get(system, system or "unknown")
    kernel = platform.release() or None
    cpu: str | None = None
    gpu: str | None = None
    ram_bytes: int | None = None
    governor: str | None = None
    virtualized: bool | None = None

    if os_name == "macos":
        cpu = _command_line("sysctl", "-n", "machdep.cpu.brand_string")
        ram_text = _command_line("sysctl", "-n", "hw.memsize")
        if ram_text and ram_text.isdigit() and int(ram_text) > 0:
            ram_bytes = int(ram_text)
        hv = _command_line("sysctl", "-n", "kern.hv_vmm_present")
        if hv in ("0", "1"):
            virtualized = hv == "1"
        ioreg = _command_line("ioreg", "-r", "-d", "1", "-c", "IOAccelerator")
        if ioreg:
            for line in ioreg.splitlines():
                stripped = line.strip()
                if stripped.startswith('"model" = "') and stripped.endswith('"'):
                    gpu = stripped[len('"model" = "') : -1] or None
                    if gpu:
                        break
    elif os_name == "linux":
        cpuinfo = Path("/proc/cpuinfo")
        if cpuinfo.is_file():
            text = cpuinfo.read_text(encoding="utf-8", errors="replace")
            for line in text.splitlines():
                if line.startswith("model name") and ":" in line:
                    cpu = line.split(":", 1)[1].strip() or None
                    break
            virtualized = any(
                line.startswith("flags") and " hypervisor" in line for line in text.splitlines()
            )
        meminfo = Path("/proc/meminfo")
        if meminfo.is_file():
            for line in meminfo.read_text(encoding="utf-8", errors="replace").splitlines():
                if line.startswith("MemTotal:"):
                    parts = line.split()
                    if len(parts) >= 2 and parts[1].isdigit() and int(parts[1]) > 0:
                        ram_bytes = int(parts[1]) * 1024
                    break
        gov_path = Path("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor")
        if gov_path.is_file():
            governor = gov_path.read_text(encoding="utf-8", errors="replace").strip() or None

    return {
        "cpu": cpu,
        "gpu": gpu,
        "ramBytes": ram_bytes,
        "os": os_name,
        "kernel": kernel,
        "governor": governor,
        "virtualized": virtualized,
    }


def detect_build_profile(binary_path: Path) -> str:
    posix = binary_path.as_posix()
    for profile in ("release-pgo", "dist", "release", "debug"):
        if f"/{profile}/" in posix:
            return profile
    if binary_path.suffix in (".py", ".ts", ".js", ".sh"):
        return "script"
    return "unknown"


def write_receipt_for_file(
    report_path: Path,
    *,
    gate: str,
    repo_root: Path,
    binary_path: Path,
    argv: list[str],
    started_at: str,
    ended_at: str,
    corpus: dict[str, object],
    selection: dict[str, object],
    counts: dict[str, int],
    process_model: str,
    tolerance: object = None,
    timeout_ms: int | None = None,
    reference: dict[str, object] | None = None,
    design: dict[str, object] | None = None,
    estimate: dict[str, object] | None = None,
    aa: dict[str, object] | None = None,
    git_state: dict[str, object] | None = None,
) -> Path:
    state = git_state if git_state is not None else probe_git(repo_root)
    if state["dirty"]:
        raise ReceiptError("refusing to emit aux-engine/receipt/2 from a dirty git tree")
    if not binary_path.is_file():
        raise ReceiptError(f"binary not found for binarySha256: {binary_path}")
    if not report_path.is_file():
        raise ReceiptError(f"raw report file not found: {report_path}")

    engine_sha = str(state["engineSha"])
    receipt: dict[str, object] = {
        "schema": SCHEMA,
        "gate": gate,
        "runId": f"{started_at}-{engine_sha[:8]}",
        "engineSha": engine_sha,
        "dirty": bool(state["dirty"]),
        "treeHash": str(state["treeHash"]),
        "binarySha256": sha256_file(binary_path),
        "buildProfile": detect_build_profile(binary_path),
        "rustc": _command_line("rustc", "--version"),
        "rustflags": os.environ.get("RUSTFLAGS", "").strip() or None,
        "argv": list(argv),
        "toolSha": engine_sha,
        "startedAt": started_at,
        "endedAt": ended_at,
        "host": probe_host(),
        "corpus": corpus,
        "selection": selection,
        "counts": counts,
        "tolerance": tolerance,
        "timeoutMs": timeout_ms,
        "processModel": process_model,
        "reference": reference,
        "design": design,
        "estimate": estimate,
        "aa": aa,
        "rawSamples": {
            "path": report_path.name,
            "sha256": sha256_file(report_path),
        },
    }
    validate_receipt(receipt)
    out = receipt_path_for(report_path)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return out


def _req_object(value: object, where: str) -> dict[str, object]:
    if not isinstance(value, dict):
        raise ReceiptError(f"{where}: expected a JSON object")
    return value


def _req_str(obj: dict[str, object], key: str, where: str) -> str:
    if key not in obj:
        raise ReceiptError(f"{where}: missing required field '{key}'")
    value = obj[key]
    if not isinstance(value, str) or not value.strip():
        raise ReceiptError(f"{where}.{key}: expected a non-empty string")
    return value


def _opt_str(obj: dict[str, object], key: str, where: str, *, allow_empty: bool = False) -> str | None:
    if key not in obj:
        raise ReceiptError(f"{where}: missing required field '{key}'")
    value = obj[key]
    if value is None:
        return None
    if not isinstance(value, str):
        raise ReceiptError(f"{where}.{key}: expected a string or null")
    if not allow_empty and not value.strip():
        raise ReceiptError(f"{where}.{key}: must not be empty")
    return value


def _req_hex(obj: dict[str, object], key: str, pattern: re.Pattern[str], label: str, where: str) -> str:
    text = _req_str(obj, key, where)
    if pattern.fullmatch(text) is None:
        raise ReceiptError(f"{where}.{key}: expected {label}")
    return text


def _opt_hex(obj: dict[str, object], key: str, pattern: re.Pattern[str], label: str, where: str) -> str | None:
    text = _opt_str(obj, key, where)
    if text is not None and pattern.fullmatch(text) is None:
        raise ReceiptError(f"{where}.{key}: expected {label}")
    return text


def _req_bool(obj: dict[str, object], key: str, where: str) -> bool:
    if key not in obj:
        raise ReceiptError(f"{where}: missing required field '{key}'")
    value = obj[key]
    if not isinstance(value, bool):
        raise ReceiptError(f"{where}.{key}: expected a boolean")
    return value


def _opt_bool(obj: dict[str, object], key: str, where: str) -> bool | None:
    if key not in obj:
        raise ReceiptError(f"{where}: missing required field '{key}'")
    value = obj[key]
    if value is None:
        return None
    if not isinstance(value, bool):
        raise ReceiptError(f"{where}.{key}: expected a boolean or null")
    return value


def _req_int(obj: dict[str, object], key: str, where: str, *, positive: bool = False) -> int:
    if key not in obj:
        raise ReceiptError(f"{where}: missing required field '{key}'")
    value = obj[key]
    if isinstance(value, bool) or not isinstance(value, int):
        raise ReceiptError(f"{where}.{key}: expected a non-negative integer")
    if positive and value <= 0:
        raise ReceiptError(f"{where}.{key}: expected a positive integer")
    if value < 0:
        raise ReceiptError(f"{where}.{key}: expected a non-negative integer")
    return value


def _opt_int(obj: dict[str, object], key: str, where: str, *, positive: bool = False) -> int | None:
    if key not in obj:
        raise ReceiptError(f"{where}: missing required field '{key}'")
    if obj[key] is None:
        return None
    return _req_int(obj, key, where, positive=positive)


def _opt_num(obj: dict[str, object], key: str, where: str) -> float | None:
    if key not in obj:
        raise ReceiptError(f"{where}: missing required field '{key}'")
    value = obj[key]
    if value is None:
        return None
    if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value):
        raise ReceiptError(f"{where}.{key}: expected a finite number or null")
    return float(value)


def _req_str_list(obj: dict[str, object], key: str, where: str, *, non_empty: bool) -> list[str]:
    if key not in obj:
        raise ReceiptError(f"{where}: missing required field '{key}'")
    value = obj[key]
    if not isinstance(value, list):
        raise ReceiptError(f"{where}.{key}: expected an array")
    if non_empty and not value:
        raise ReceiptError(f"{where}.{key}: must not be empty")
    for index, item in enumerate(value):
        if not isinstance(item, str):
            raise ReceiptError(f"{where}.{key}[{index}]: expected a string")
    return value


def _parse_rfc3339(text: str, where: str) -> datetime:
    if RFC3339_RE.fullmatch(text) is None:
        raise ReceiptError(f"{where}: invalid RFC-3339 timestamp '{text}'")
    normalized = text[:-1] + "+00:00" if text.endswith("Z") else text
    try:
        return datetime.fromisoformat(normalized)
    except ValueError as error:
        raise ReceiptError(f"{where}: invalid RFC-3339 timestamp '{text}'") from error


def _validate_finite_json(value: object, where: str) -> None:
    if value is None or isinstance(value, (bool, str, int)):
        return
    if isinstance(value, float):
        if not math.isfinite(value):
            raise ReceiptError(f"{where}: non-finite number")
        return
    if isinstance(value, list):
        for index, item in enumerate(value):
            _validate_finite_json(item, f"{where}[{index}]")
        return
    if isinstance(value, dict):
        for key, item in value.items():
            _validate_finite_json(item, f"{where}.{key}")
        return
    raise ReceiptError(f"{where}: unsupported JSON value")


def _check_ci(low: float | None, high: float | None, where: str) -> None:
    if low is not None and high is not None and low > high:
        raise ReceiptError(f"{where}.ciLow ({low}) exceeds ciHigh ({high})")


def _validate_relative_posix_path(path: str, where: str) -> None:
    if path.startswith("/") or "\\" in path:
        raise ReceiptError(f"{where}: must be a relative POSIX path")
    if any(part in ("", ".", "..") for part in path.split("/")):
        raise ReceiptError(f"{where}: must not contain empty, '.', or '..' segments")


def validate_receipt(doc: object) -> dict[str, object]:
    """Validate an `aux-engine/receipt/2` document and raise ReceiptError on any violation."""
    root = _req_object(doc, "receipt")
    if "verdict" in root:
        raise ReceiptError("receipt must not store 'verdict' (computed by scoreboard)")
    for key in REQUIRED_TOP_LEVEL_KEYS:
        if key not in root:
            raise ReceiptError(f"receipt missing required field '{key}'")

    schema = _req_str(root, "schema", "receipt")
    if schema != SCHEMA:
        raise ReceiptError(f"receipt.schema: expected '{SCHEMA}', got '{schema}'")
    _req_str(root, "gate", "receipt")
    _req_str(root, "runId", "receipt")
    _req_hex(root, "engineSha", SHA1_RE, "40 lowercase hex characters", "receipt")
    if _req_bool(root, "dirty", "receipt"):
        raise ReceiptError("receipt.dirty must be false (refusing receipt from a dirty tree)")
    _req_hex(root, "treeHash", SHA1_RE, "40 lowercase hex characters", "receipt")
    _req_hex(root, "binarySha256", SHA256_RE, "64 lowercase hex characters", "receipt")
    _req_str(root, "buildProfile", "receipt")
    _opt_str(root, "rustc", "receipt")
    _opt_str(root, "rustflags", "receipt", allow_empty=True)
    _req_str_list(root, "argv", "receipt", non_empty=True)
    _opt_hex(root, "toolSha", SHA1_RE, "40 lowercase hex characters", "receipt")
    started = _parse_rfc3339(_req_str(root, "startedAt", "receipt"), "receipt.startedAt")
    ended = _parse_rfc3339(_req_str(root, "endedAt", "receipt"), "receipt.endedAt")
    if ended < started:
        raise ReceiptError("receipt.endedAt must be >= receipt.startedAt")

    host = _req_object(root["host"], "receipt.host")
    _opt_str(host, "cpu", "receipt.host")
    _opt_str(host, "gpu", "receipt.host")
    _opt_int(host, "ramBytes", "receipt.host", positive=True)
    _req_str(host, "os", "receipt.host")
    _opt_str(host, "kernel", "receipt.host")
    _opt_str(host, "governor", "receipt.host")
    _opt_bool(host, "virtualized", "receipt.host")

    corpus = _req_object(root["corpus"], "receipt.corpus")
    _req_str(corpus, "name", "receipt.corpus")
    _opt_str(corpus, "revision", "receipt.corpus")
    _opt_hex(corpus, "digest", SHA256_RE, "64 lowercase hex characters", "receipt.corpus")
    _opt_hex(corpus, "patchDigest", SHA256_RE, "64 lowercase hex characters", "receipt.corpus")

    counts_obj = _req_object(root["counts"], "receipt.counts")
    counts = {field: _req_int(counts_obj, field, "receipt.counts") for field in COUNT_FIELDS}
    executed = counts["pass"] + counts["fail"] + counts["error"] + counts["timeout"] + counts["crash"]
    if counts["executed"] != executed:
        raise ReceiptError(
            f"receipt.counts.executed ({counts['executed']}) != pass+fail+error+timeout+crash ({executed})"
        )
    total = counts["executed"] + counts["skip"] + counts["unrun"] + counts["manual"]
    if counts["total"] != total:
        raise ReceiptError(
            f"receipt.counts.total ({counts['total']}) != executed+skip+unrun+manual ({total})"
        )

    selection = _req_object(root["selection"], "receipt.selection")
    kind = _req_str(selection, "kind", "receipt.selection")
    if kind not in ("full", "subset"):
        raise ReceiptError(f"receipt.selection.kind: expected 'full' or 'subset', got '{kind}'")
    _opt_str(selection, "expression", "receipt.selection")
    inventory = _opt_int(selection, "inventoryCount", "receipt.selection")
    if inventory is not None:
        if inventory < counts["total"]:
            raise ReceiptError(
                f"receipt.selection.inventoryCount ({inventory}) < counts.total ({counts['total']})"
            )
        if kind == "full" and inventory != counts["total"]:
            raise ReceiptError(
                f"receipt.selection.inventoryCount ({inventory}) must equal counts.total ({counts['total']}) for full selection"
            )

    _validate_finite_json(root["tolerance"], "receipt.tolerance")
    _opt_int(root, "timeoutMs", "receipt", positive=True)
    _req_str(root, "processModel", "receipt")

    if root["reference"] is not None:
        reference = _req_object(root["reference"], "receipt.reference")
        _req_str(reference, "name", "receipt.reference")
        _opt_str(reference, "version", "receipt.reference")
        _opt_hex(reference, "sha256", SHA256_RE, "64 lowercase hex characters", "receipt.reference")
        _req_str_list(reference, "flags", "receipt.reference", non_empty=False)

    if root["design"] is not None:
        design = _req_object(root["design"], "receipt.design")
        _opt_int(design, "runs", "receipt.design", positive=True)
        _opt_int(design, "launches", "receipt.design", positive=True)
        _opt_str(design, "order", "receipt.design")
        if "seed" not in design:
            raise ReceiptError("receipt.design: missing required field 'seed'")
        seed = design["seed"]
        if seed is not None:
            if isinstance(seed, bool) or (not isinstance(seed, (int, str))):
                raise ReceiptError("receipt.design.seed: expected non-empty string, non-negative integer, or null")
            if isinstance(seed, int) and seed < 0:
                raise ReceiptError("receipt.design.seed: must be non-negative")
            if isinstance(seed, str) and not seed.strip():
                raise ReceiptError("receipt.design.seed: must not be empty")

    if root["estimate"] is not None:
        estimate = _req_object(root["estimate"], "receipt.estimate")
        _req_str(estimate, "metric", "receipt.estimate")
        _opt_num(estimate, "value", "receipt.estimate")
        ci_low = _opt_num(estimate, "ciLow", "receipt.estimate")
        ci_high = _opt_num(estimate, "ciHigh", "receipt.estimate")
        _check_ci(ci_low, ci_high, "receipt.estimate")
        _opt_str(estimate, "method", "receipt.estimate")

    if root["aa"] is not None:
        aa = _req_object(root["aa"], "receipt.aa")
        _check_ci(
            _opt_num(aa, "ciLow", "receipt.aa"),
            _opt_num(aa, "ciHigh", "receipt.aa"),
            "receipt.aa",
        )

    raw_samples = _req_object(root["rawSamples"], "receipt.rawSamples")
    raw_path = _req_str(raw_samples, "path", "receipt.rawSamples")
    _validate_relative_posix_path(raw_path, "receipt.rawSamples.path")
    _req_hex(raw_samples, "sha256", SHA256_RE, "64 lowercase hex characters", "receipt.rawSamples")
    return root


def check_file(path: Path, *, verify_raw: bool = False) -> dict[str, object]:
    text = path.read_text(encoding="utf-8")
    try:
        parsed = json.loads(text)
    except json.JSONDecodeError as error:
        raise ReceiptError(f"{path}: invalid JSON: {error.msg} (line {error.lineno})") from error
    receipt = validate_receipt(parsed)
    if verify_raw:
        raw_samples = _req_object(receipt["rawSamples"], "receipt.rawSamples")
        rel = _req_str(raw_samples, "path", "receipt.rawSamples")
        expected_sha = _req_str(raw_samples, "sha256", "receipt.rawSamples")
        raw_path = path.parent / rel
        if not raw_path.is_file():
            raise ReceiptError(f"{path}: rawSamples file missing: {raw_path}")
        actual_sha = sha256_file(raw_path)
        if actual_sha != expected_sha:
            raise ReceiptError(
                f"{path}: rawSamples.sha256 mismatch for {rel}: expected {expected_sha}, got {actual_sha}"
            )
    return receipt


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Validate an aux-engine/receipt/2 JSON file.")
    parser.add_argument("--check", required=True, help="Path to receipt JSON file.")
    parser.add_argument(
        "--verify-raw",
        action="store_true",
        help="Also hash rawSamples.path relative to the receipt directory.",
    )
    args = parser.parse_args(argv)
    try:
        receipt = check_file(Path(args.check), verify_raw=args.verify_raw)
    except (ReceiptError, OSError) as error:
        print(f"receipt check failed: {error}", file=sys.stderr)
        return 1
    print(f"receipt ok: {receipt['gate']} ({receipt['schema']})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
