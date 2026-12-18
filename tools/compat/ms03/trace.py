#!/usr/bin/env python3
"""Frozen Moonshot 03 trace writer and re-derivation reader (node Q).

Implements `evidence/moonshot03/TRACE-FORMAT.md` exactly: schema
`aux-engine/moonshot03-trace/1`, one JSON object per line, monotonic `seq` and
`t_ns` since process start.

Two responsibilities, kept together because they must not drift:

* `TraceWriter` appends validated lines and refuses a non-monotonic `seq`/`t_ns`.
* `derive` recomputes every headline number from the JSONL alone, so a verdict
  never trusts report prose.

The shell's own `aux-engine/trace@1` stream is a different schema and is
translated by `replay.py`; this module does no translation.
"""

from __future__ import annotations

import json
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Iterable, Iterator

SCHEMA = "aux-engine/moonshot03-trace/1"

KINDS = frozenset(
    {
        "baseline", "attach", "detach", "restore", "hide", "resize",
        "spawn", "terminate", "suspend", "resume",
        "nav_started", "nav_redirected", "nav_committed", "nav_failed",
        "dom_mutation", "frame_produced", "frame_presented", "frame_rejected",
        "input", "deadline_exit", "cancelled", "dropped", "error", "cpu", "memory",
    }
)

COMMON = ("schema", "seq", "t_ns", "node", "kind", "host")

# Counters the format keeps apart on purpose. Never collapse them.
# A chrome-band patch is exactly this many bytes (900 px wide x 78 px chrome
# strip x 4 bytes). `input_key` events in this tree are labelled `page` even
# while the omnibox holds focus, so the answering frame decides the class and
# the mismatch is counted.
CHROME_STRIP_BYTES = 900 * 78 * 4

SEPARATE_COUNTERS = (
    "error", "cancelled", "deadline_exit", "dropped", "frame_rejected",
)


class TraceError(RuntimeError):
    """A line violated the frozen format."""


@dataclass
class TraceWriter:
    """Append-only writer for one run file."""

    path: Path
    node: str
    host: str
    _seq: int = 0
    _last_ns: int = -1
    _handle: Any = field(default=None, repr=False)

    def open(self) -> TraceWriter:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self._handle = self.path.open("w", encoding="utf-8")
        return self

    def __enter__(self) -> TraceWriter:
        return self.open()

    def __exit__(self, *_exc: object) -> None:
        self.close()

    def close(self) -> None:
        if self._handle is not None:
            self._handle.flush()
            self._handle.close()
            self._handle = None

    def emit(self, event_kind: str, t_ns: int, **fields: Any) -> dict[str, Any]:
        """Appends one event. `event_kind` is positional so `kind` stays free as a field."""
        if event_kind not in KINDS:
            raise TraceError(f"unknown kind {event_kind!r}")
        if t_ns < self._last_ns:
            raise TraceError(f"t_ns went backwards: {t_ns} < {self._last_ns}")
        self._seq += 1
        self._last_ns = t_ns
        record: dict[str, Any] = {
            key: value for key, value in fields.items() if value is not None
        }
        record.update({
            "schema": SCHEMA, "seq": self._seq, "t_ns": t_ns,
            "node": self.node, "kind": event_kind, "host": self.host,
        })
        self._handle.write(json.dumps(record, separators=(",", ":")) + "\n")
        self._handle.flush()
        return record


def read(path: Path) -> list[dict[str, Any]]:
    """Reads and validates every line. Raises `TraceError` on any violation."""
    events: list[dict[str, Any]] = []
    last_seq = 0
    last_ns = -1
    for number, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if not raw.strip():
            continue
        try:
            record = json.loads(raw)
        except json.JSONDecodeError as err:
            raise TraceError(f"{path}:{number}: not JSON: {err}") from err
        missing = [key for key in COMMON if key not in record]
        if missing:
            raise TraceError(f"{path}:{number}: missing {missing}")
        if record["schema"] != SCHEMA:
            raise TraceError(f"{path}:{number}: schema {record['schema']!r}")
        if record["kind"] not in KINDS:
            raise TraceError(f"{path}:{number}: kind {record['kind']!r}")
        if record["seq"] != last_seq + 1:
            raise TraceError(f"{path}:{number}: seq {record['seq']} after {last_seq}")
        if record["t_ns"] < last_ns:
            raise TraceError(f"{path}:{number}: t_ns {record['t_ns']} after {last_ns}")
        last_seq, last_ns = record["seq"], record["t_ns"]
        events.append(record)
    return events


def _percentile(values: list[float], fraction: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    index = min(len(ordered) - 1, max(0, round(fraction * (len(ordered) - 1))))
    return ordered[index]


def derive(events: Iterable[dict[str, Any]]) -> dict[str, Any]:
    """Recomputes headline numbers from trace events alone.

    Every field states what it counts, so the verdict cannot borrow a number
    from a receipt that means something else.
    """
    rows = list(events)
    latencies_us: list[float] = []
    ui_latencies: list[float] = []
    pending: list[dict[str, Any]] = []
    region_mismatch = 0

    # One input pairs with the next presented frame; a frame absorbs at most one
    # input, so a burst of keystrokes cannot all borrow the same frame.
    for event in rows:
        if event["kind"] == "input":
            pending.append(event)
            continue
        if event["kind"] != "frame_presented" or not pending:
            continue
        waiting = pending.pop(0)
        latency = (event["t_ns"] - waiting["t_ns"]) / 1000.0
        answered_in_chrome = int(event.get("bytes") or 0) == CHROME_STRIP_BYTES
        if answered_in_chrome:
            ui_latencies.append(latency)
            if waiting.get("region") != "chrome":
                region_mismatch += 1
        else:
            latencies_us.append(latency)

    presented = [e for e in rows if e["kind"] == "frame_presented"]
    produced = [e for e in rows if e["kind"] == "frame_produced"]
    with_pixels = [e for e in presented if (e.get("bytes") or 0) > 0]
    duplicate_present = sum(
        1
        for prev, cur in zip(presented, presented[1:])
        if prev.get("content_hash") and prev.get("content_hash") == cur.get("content_hash")
    )
    commits_by_request: dict[str, int] = {}
    for event in rows:
        if event["kind"] == "nav_committed":
            request = str(event.get("nav", "?"))
            commits_by_request[request] = commits_by_request.get(request, 0) + 1

    first_present = next((e["t_ns"] for e in with_pixels), None)
    last_event = rows[-1]["t_ns"] if rows else None

    return {
        "event_count": len(rows),
        "span_ms": round((last_event or 0) / 1e6, 3),
        "startup_to_first_presented_ms": round(first_present / 1e6, 3) if first_present else None,
        "frames_produced": len(produced),
        "frames_presented": len(presented),
        "frames_presented_with_pixels": len(with_pixels),
        "duplicate_presented": duplicate_present,
        "bytes_uploaded": sum(int(e.get("bytes") or 0) for e in presented),
        "input_to_present_us": {
            "count": len(latencies_us),
            "p50": _percentile(latencies_us, 0.50),
            "p95": _percentile(latencies_us, 0.95),
            "max": max(latencies_us) if latencies_us else None,
        },
        "ui_to_present_us": {
            "count": len(ui_latencies),
            "p50": _percentile(ui_latencies, 0.50),
            "p95": _percentile(ui_latencies, 0.95),
            "max": max(ui_latencies) if ui_latencies else None,
        },
        "commits": commits_by_request,
        "duplicate_commits": {
            nav: count for nav, count in commits_by_request.items() if count > 1
        },
        "counters": {kind: sum(1 for e in rows if e["kind"] == kind) for kind in SEPARATE_COUNTERS},
        "cpu_samples": [
            {"tree_percent": e.get("tree_percent"), "window_seconds": e.get("window_seconds")}
            for e in rows if e["kind"] == "cpu"
        ],
        "memory_samples": [
            {"rss_kb": e.get("rss_kb"), "source": e.get("source")}
            for e in rows if e["kind"] == "memory"
        ],
        "pids": sorted({e["renderer_pid"] for e in rows if e.get("renderer_pid") is not None}),
        "host_pids": sorted({e["host_pid"] for e in rows if e.get("host_pid") is not None}),
        "unmatched_inputs": len(pending),
        "input_region_label_mismatches": region_mismatch,
    }


def now_ns(origin_ns: int) -> int:
    """Monotonic nanoseconds relative to `origin_ns` (a `time.monotonic_ns()`)."""
    return time.monotonic_ns() - origin_ns


def iter_kind(events: Iterable[dict[str, Any]], *kinds: str) -> Iterator[dict[str, Any]]:
    wanted = set(kinds)
    for event in events:
        if event["kind"] in wanted:
            yield event
