#!/usr/bin/env python3
"""One exclusive measurement slot for this Mac (node Q).

Two things must not overlap on the measurement Mac: a timing run and a rebuild
that relinks `target/debug`. On 2026-12-17 a sibling rebuild landed 41 s into a run
and invalidated 82 of 145 trials, because each spawn re-resolved the binary.

The slot is a lock file other tools honour:

* a timing run holds it for the whole run (`replay.py`, `negatives.py` do this),
* a rebuild wraps itself in it (`slot.py run -- cargo build …`),
* anyone can ask whether it is free (`slot.py status`) without taking it.

A lock left by a dead process is reclaimed, and the reclaim is reported rather
than silently swallowed. `acquire` fails on a live holder instead of queueing,
so a second timing run cannot quietly start.

Usage:
    python3 lock.py status
    python3 lock.py acquire --purpose "baseline replay"
    python3 lock.py release
    python3 lock.py run --purpose "relink" -- cargo build -p ae-shell -p ae-renderer
    python3 lock.py run --wait --purpose "replay" -- python3 replay.py --suite all
"""

from __future__ import annotations

import argparse
import json
import os
import signal
import socket
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

HELD_ENV = "MS03_SLOT_HELD"

DEFAULT_LOCK = (
    Path(__file__).resolve().parents[3] / "evidence/perf/moonshot03/.measurement-slot.lock"
)


def _alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def _read(path: Path) -> dict | None:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None


def status(path: Path) -> dict:
    """Reports the slot without changing it."""
    if not path.is_file():
        return {"state": "free", "path": str(path)}
    holder = _read(path)
    if holder is None:
        return {"state": "unreadable", "path": str(path)}
    pid = int(holder.get("pid", 0))
    holder["state"] = "held" if pid and _alive(pid) else "stale"
    holder["path"] = str(path)
    return holder


def acquire(path: Path, purpose: str, pid: int | None = None) -> dict:
    """Takes the slot. Raises `SlotBusy` when a live owner holds it."""
    path.parent.mkdir(parents=True, exist_ok=True)
    record = {
        "pid": pid if pid is not None else os.getpid(),
        "purpose": purpose,
        "host": socket.gethostname(),
        "since": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    }
    for _attempt in range(2):
        try:
            handle = path.open("x", encoding="utf-8")
        except FileExistsError:
            current = status(path)
            if current["state"] == "held":
                raise SlotBusy(current) from None
            record["reclaimed_from"] = current
            path.unlink(missing_ok=True)
            continue
        with handle:
            json.dump(record, handle, indent=2)
        record["state"] = "acquired"
        return record
    raise SlotBusy(status(path))


def release(path: Path, pid: int | None = None) -> bool:
    """Releases the slot. With `pid`, only when that process owns it."""
    holder = _read(path)
    if holder is None:
        path.unlink(missing_ok=True)
        return False
    if pid is not None and int(holder.get("pid", 0)) != pid:
        return False
    path.unlink(missing_ok=True)
    return True


class SlotBusy(RuntimeError):
    """A live owner holds the measurement slot."""

    def __init__(self, holder: dict) -> None:
        detail = holder.get("purpose", "?")
        pid = holder.get("pid", "?")
        since = holder.get("since", "?")
        super().__init__(f"measurement slot held by pid {pid} since {since}: {detail}")
        self.holder = holder


class Held:
    """Context manager wrapping the slot around a block of work."""

    def __init__(self, path: Path = DEFAULT_LOCK, purpose: str = "unnamed") -> None:
        self.path = path
        self.purpose = purpose

    def __enter__(self) -> Held:
        acquire(self.path, self.purpose)
        return self

    def __exit__(self, *_exc: object) -> None:
        release(self.path, os.getpid())


def _wait_free(path: Path, timeout_s: float) -> None:
    deadline = time.monotonic() + timeout_s
    while status(path)["state"] == "held":
        if time.monotonic() >= deadline:
            raise SlotBusy(status(path))
        time.sleep(0.5)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lock", type=Path, default=DEFAULT_LOCK)
    sub = parser.add_subparsers(dest="cmd", required=True)
    sub.add_parser("status")
    acq = sub.add_parser("acquire")
    acq.add_argument("--purpose", default="unspecified")
    acq.add_argument("--pid", type=int, default=None,
                     help="owner to record (default: this process; use a shell pid to hold across calls)")
    rel = sub.add_parser("release")
    rel.add_argument("--pid", type=int, default=None)
    run = sub.add_parser("run")
    run.add_argument("--purpose", default="wrapped command")
    run.add_argument("--wait", action="store_true")
    run.add_argument("--timeout", type=float, default=900.0)
    run.add_argument("command", nargs=argparse.REMAINDER)

    args = parser.parse_args(argv)

    if args.cmd == "status":
        current = status(args.lock)
        print(json.dumps(current, indent=2))
        return 0 if current["state"] in ("free", "stale") else 1
    if args.cmd == "acquire":
        try:
            print(json.dumps(acquire(args.lock, args.purpose, args.pid), indent=2))
        except SlotBusy as busy:
            print(f"busy: {busy}", file=sys.stderr)
            return 1
        return 0
    if args.cmd == "release":
        released = release(args.lock, args.pid)
        print("released" if released else "nothing to release")
        return 0 if released else 1

    command = [part for part in args.command if part != "--"]
    if not command:
        print("no command given", file=sys.stderr)
        return 2
    if args.wait:
        try:
            _wait_free(args.lock, args.timeout)
        except SlotBusy as busy:
            print(f"busy: {busy}", file=sys.stderr)
            return 1
    # A caller that kills us still leaves a lock behind; release on the way out.
    def _term(_signum: int, _frame: object) -> None:
        release(args.lock, os.getpid())
        raise SystemExit(130)

    signal.signal(signal.SIGTERM, _term)
    child_env = dict(os.environ)
    # Tell a wrapped timing run that the slot is already ours, so it does not
    # refuse itself.
    child_env[HELD_ENV] = str(os.getpid())
    try:
        with Held(args.lock, f"command: {' '.join(command)}"):
            done = subprocess.run(command, check=False, env=child_env)
    except SlotBusy as busy:
        print(f"busy: {busy}", file=sys.stderr)
        return 1
    return done.returncode


if __name__ == "__main__":
    raise SystemExit(main())
