#!/usr/bin/env python3
"""Record and assert Moonshot 03 measurement conditions (node Q).

The plan freezes "display and thermal conditions" and requires every result to
carry the machine, display, refresh, power and corpus context. This module
records that once into a conditions file and asserts it on every later run, so a
silently changed condition is visible instead of being folded into a number.

Usage:
    python3 conditions.py record --out evidence/perf/moonshot03/conditions.json
    python3 conditions.py assert --against evidence/perf/moonshot03/conditions.json

`assert` exits 3 on a changed condition and prints every field that moved. A
change is not fatal by itself; the caller records it as
`condition_drift` in the run manifest.
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

SCHEMA = "aux-engine/moonshot03-conditions/1"

# Fields a later run must match. Everything else is recorded but not asserted:
# free-form context (load, build noise) changes legitimately.
ASSERTED = (
    "machine.model",
    "machine.chip",
    "machine.cores.physical",
    "machine.memory_bytes",
    "os.version",
    "os.build",
    "os.kernel",
    "display.id",
    "display.resolution_px",
    "display.scale",
    "display.refresh_hz",
    "display.hdr_enabled",
    "power.source",
    "power.low_power_mode",
    "thermal.pressure",
)


def _run(argv: list[str]) -> str:
    try:
        done = subprocess.run(argv, capture_output=True, text=True, timeout=20, check=False)
    except (OSError, subprocess.SubprocessError):
        return ""
    return done.stdout.strip()


def _sysctl(name: str) -> str:
    return _run(["sysctl", "-n", name])


def _display() -> dict[str, Any]:
    info: dict[str, Any] = {
        "id": None,
        "resolution_px": None,
        "scale": None,
        "refresh_hz": None,
        "hdr_enabled": None,
        "provenance": "system_profiler",
    }
    try:
        import Quartz  # type: ignore[import-not-found]
    except ImportError:
        info["provenance"] = "system_profiler (pyobjc Quartz unavailable)"
    else:
        try:
            main = Quartz.CGMainDisplayID()
            mode = Quartz.CGDisplayCopyDisplayMode(main)
            pixel_w = int(Quartz.CGDisplayModeGetPixelWidth(mode))
            pixel_h = int(Quartz.CGDisplayModeGetPixelHeight(mode))
            point_w = max(1, int(Quartz.CGDisplayModeGetWidth(mode)))
            info.update(
                id=int(main),
                resolution_px=[pixel_w, pixel_h],
                scale=round(pixel_w / point_w, 4),
                refresh_hz=float(Quartz.CGDisplayModeGetRefreshRate(mode)) or None,
                provenance="CGDisplayCopyDisplayMode",
            )
            info["hdr_enabled"] = bool(
                Quartz.CGDisplayModeUsesOpenGL(mode) or False
            ) if hasattr(Quartz, "CGDisplayModeUsesOpenGL") else None
        except (AttributeError, RuntimeError, ValueError):
            info["provenance"] = "system_profiler (Quartz query failed)"
    if info["resolution_px"] is None:
        for line in _run(["system_profiler", "SPDisplaysDataType"]).splitlines():
            stripped = line.strip()
            if stripped.startswith("Resolution:"):
                parts = stripped.removeprefix("Resolution:").split()
                numbers = [int(p) for p in parts if p.isdigit()]
                if len(numbers) >= 2:
                    info["resolution_px"] = numbers[:2]
            if stripped.startswith("Main Display:"):
                pass
        info["scale"] = 2.0 if "Retina" in _run(
            ["system_profiler", "SPDisplaysDataType"]
        ) else 1.0
    return info


def _power() -> dict[str, Any]:
    battery = _run(["pmset", "-g", "batt"])
    source = "unknown"
    if "AC Power" in battery:
        source = "ac"
    elif "Battery Power" in battery:
        source = "battery"
    settings = _run(["pmset", "-g"])
    low_power = next(
        (line.split("lowpowermode", 1)[1].strip() for line in settings.splitlines()
         if "lowpowermode" in line),
        "unknown",
    )
    return {
        "source": source,
        "percent": next(
            (int(tok.rstrip("%;")) for tok in battery.split() if tok.rstrip("%;").isdigit()),
            None,
        ),
        "low_power_mode": low_power,
    }


def _thermal() -> dict[str, Any]:
    therm = _run(["pmset", "-g", "therm"])
    scheduler = next(
        (line.split("=", 1)[1].strip() for line in therm.splitlines()
         if "CPU_Scheduler_Limit" in line),
        "unknown",
    )
    warning = next(
        (line.strip() for line in therm.splitlines() if "thermal warning level" in line.lower()),
        "none",
    )
    return {
        "pressure": f"scheduler_limit={scheduler};{warning}",
        "scheduler_limit": scheduler,
        "warning": warning,
        "raw": therm,
    }


def collect(*, measurement_slot: str = "free") -> dict[str, Any]:
    """Collects one full condition record."""
    physical = int(_sysctl("hw.physicalcpu") or 0)
    return {
        "schema": SCHEMA,
        "recorded_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "machine": {
            "model": _sysctl("hw.model"),
            "chip": _sysctl("machdep.cpu.brand_string"),
            "cores": {"physical": physical, "logical": int(_sysctl("hw.logicalcpu") or 0)},
            "memory_bytes": int(_sysctl("hw.memsize") or 0),
            "arch": platform.machine(),
        },
        "os": {
            "version": platform.mac_ver()[0],
            "build": _sysctl("kern.osversion"),
            "kernel": _sysctl("kern.osrelease"),
        },
        "display": _display(),
        "power": _power(),
        "thermal": _thermal(),
        "measurement_slot": {
            # Other agents build on this Mac. The slot is a note, not a lock
            # file, because the integrator owns scheduling.
            "declared": measurement_slot,
            "concurrent_cargo": _run(["pgrep", "-f", "cargo|rustc"]).splitlines(),
            "load_avg": list(os.getloadavg()),
        },
        "toolchain": {
            "rustc": _run(["rustc", "-vV"]).splitlines()[0] if _run(["rustc", "-vV"]) else "",
        },
        "corpus": _corpus_pins(),
        "git": {
            "head": _run(["git", "rev-parse", "HEAD"]),
            "dirty_paths": len(_run(["git", "status", "--porcelain"]).splitlines()),
        },
    }


def _corpus_pins() -> dict[str, str]:
    out: dict[str, str] = {}
    pins = Path("corpus-pins.toml")
    if pins.is_file():
        import hashlib

        out["corpus_pins_sha256"] = hashlib.sha256(pins.read_bytes()).hexdigest()
    return out


def _dig(data: Any, dotted: str) -> Any:
    cur = data
    for part in dotted.split("."):
        if not isinstance(cur, dict) or part not in cur:
            return None
        cur = cur[part]
    return cur


def diff(frozen: dict[str, Any], current: dict[str, Any]) -> list[dict[str, Any]]:
    """Returns one entry per asserted field whose value changed."""
    moved = []
    for field_name in ASSERTED:
        before, now = _dig(frozen, field_name), _dig(current, field_name)
        if before != now:
            moved.append({"field": field_name, "frozen": before, "current": now})
    return moved


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="cmd", required=True)
    rec = sub.add_parser("record")
    rec.add_argument("--out", type=Path, required=True)
    rec.add_argument("--measurement-slot", default="free")
    ass = sub.add_parser("assert")
    ass.add_argument("--against", type=Path, required=True)
    args = parser.parse_args(argv)

    if args.cmd == "record":
        record = collect(measurement_slot=args.measurement_slot)
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
        print(f"recorded conditions -> {args.out}")
        return 0

    frozen = json.loads(args.against.read_text(encoding="utf-8"))
    moved = diff(frozen, collect())
    if not moved:
        print(f"conditions match {args.against}")
        return 0
    print(f"CONDITION DRIFT against {args.against}:", file=sys.stderr)
    for item in moved:
        print(f"  {item['field']}: frozen={item['frozen']!r} current={item['current']!r}", file=sys.stderr)
    return 3


if __name__ == "__main__":
    raise SystemExit(main())
