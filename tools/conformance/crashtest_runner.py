#!/usr/bin/env python3
"""Crash-test runner adapter for `ae-shell-headless` WPT crashtests.

A WPT crashtest passes when the engine loads the document without crashing or
timing out; assertion outcomes do not affect a crashtest result. WPT's own
default crashtest timeout is 10 seconds (`tools/wptrunner/wptrunner/wpttest.py`
`default_timeout = 10`), so this runner keeps that timeout fixed. It records
the process exit/signal and rendered-output evidence, and never turns a crash,
timeout, missing binary or refused render into a pass.
"""

from __future__ import annotations

import hashlib
import json
import signal
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

SCHEMA = "aux-engine/conformance/crashtest/1"
CRASHTEST_TIMEOUT_MS = 10_000
VIEWPORT_WIDTH = 800
VIEWPORT_HEIGHT = 600


def _signal_name(returncode: int) -> str:
    try:
        return signal.Signals(-returncode).name
    except ValueError:
        return f"SIG{-returncode}"


def _sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run_crashtest(
    headless_binary: Path,
    source_path: Path,
    *,
    timeout_ms: int = CRASHTEST_TIMEOUT_MS,
) -> dict[str, Any]:
    """Run one crashtest document and return a deterministic result row."""
    binary = Path(headless_binary)
    source = Path(source_path)
    if not binary.is_file():
        return {
            "status": "unmeasured",
            "reason": "missing-dependency:runner-binary:ae-shell-headless",
            "detail": {"binary_present": False},
        }
    if not source.is_file():
        return {
            "status": "error",
            "reason": "source-missing",
            "detail": {"source_present": False},
        }
    with tempfile.TemporaryDirectory(prefix="aux-crashtest-") as directory:
        work = Path(directory)
        png_path = work / "out.png"
        report_path = work / "report.json"
        command = [
            str(binary),
            "render",
            str(source),
            str(png_path),
            "--width",
            str(VIEWPORT_WIDTH),
            "--height",
            str(VIEWPORT_HEIGHT),
            "--report",
            str(report_path),
        ]
        try:
            completed = subprocess.run(
                command,
                capture_output=True,
                timeout=timeout_ms / 1000.0,
                check=False,
            )
        except subprocess.TimeoutExpired:
            return {
                "status": "fail",
                "reason": f"timeout-{timeout_ms}ms",
                "detail": {"timed_out": True, "timeout_ms": timeout_ms},
            }
        except OSError as error:
            return {
                "status": "error",
                "reason": "runner-spawn-failed",
                "detail": {"error": type(error).__name__},
            }
        detail: dict[str, Any] = {
            "timeout_ms": timeout_ms,
            "exit_code": completed.returncode,
        }
        if completed.returncode < 0:
            detail["signal"] = _signal_name(completed.returncode)
            detail["output_present"] = png_path.is_file()
            return {
                "status": "fail",
                "reason": f"crash-signal:{detail['signal']}",
                "detail": detail,
            }
        if completed.returncode != 0:
            detail["output_present"] = png_path.is_file()
            return {
                "status": "fail",
                "reason": f"engine-exit:{completed.returncode}",
                "detail": detail,
            }
        if not png_path.is_file():
            return {
                "status": "error",
                "reason": "no-rendered-output",
                "detail": detail,
            }
        detail["output_bytes"] = png_path.stat().st_size
        detail["output_sha256"] = _sha256(png_path)
        if report_path.is_file():
            try:
                report = json.loads(report_path.read_text(encoding="utf-8"))
            except (OSError, json.JSONDecodeError):
                detail["report_readable"] = False
            else:
                detail["report_readable"] = True
                if isinstance(report, dict):
                    detail["report_error"] = str(report.get("error", ""))[:120]
                    detail["scripts_executed"] = int(report.get("scripts_executed", 0) or 0)
                    detail["script_errors"] = int(report.get("script_errors", 0) or 0)
        else:
            detail["report_readable"] = False
        return {"status": "pass", "reason": None, "detail": detail}


def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    if len(args) != 4 or args[0] != "--binary" or args[2] != "--tests":
        print(
            "usage: crashtest_runner.py --binary <ae-shell-headless> --tests <file>",
            file=sys.stderr,
        )
        return 2
    result = run_crashtest(Path(args[1]), Path(args[3]))
    result["schema"] = SCHEMA
    sys.stdout.write(json.dumps(result, indent=2, sort_keys=True) + "\n")
    return 0 if result["status"] == "pass" else 1


if __name__ == "__main__":
    raise SystemExit(main())
