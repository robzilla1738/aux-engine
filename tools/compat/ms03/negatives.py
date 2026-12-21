#!/usr/bin/env python3
"""Moonshot 03 negative tests: the five boundaries that must fail loudly (node Q).

Each test encodes one boundary from the plan and reports every sub-check
separately. A test FAILS when the boundary is bypassed, so on a tree where the
boundary is absent the test is red — that is the point: the integrator gets a
target, not a green tick.

Boundaries (plan: "Q ... Require negative tests for frozen pages,
earlier-than-expected exits, stale frames, ignored input and duplicate commits"):

  frozen_page     host stays live while page work blocks, and the page is still
                  visibly alive; a scheduled wait must not stretch.
  early_exit      the run spans its declared script and ends on its own `close`.
  stale_frame     a dead renderer is noticed, frames after death are rejected
                  and a fresh navigation is required.
  ignored_input   an input that changes nothing is not reported as a success.
  duplicate_commit  exactly one commit per navigation, and no identical-content
                  full upload without an intervening input.

Every test also has a synthetic self-test (`--self-test`) proving the detector
bites, so a detector that always passes cannot masquerade as coverage.

Usage:
    python3 negatives.py                     # run all five against the host
    python3 negatives.py --test stale_frame
    python3 negatives.py --self-test         # detector self-tests only
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import statistics
import subprocess
import sys
import time
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable

sys.path.insert(0, str(Path(__file__).resolve().parent))

import lock  # noqa: E402
import pngdiff  # noqa: E402
import replay  # noqa: E402
import trace as trace_mod  # noqa: E402
from serve import FixtureServer  # noqa: E402

REPO = Path(__file__).resolve().parents[3]
# Tolerances are fixed here, not tuned per run.
VISIBLE_CHANGE_PX = 200       # matches the v3-strict below-chrome diff floor
WAIT_TOLERANCE_MS = 60.0      # script-tracked scheduling jitter on an idle host
UI_ECHO_LIMIT_US = 50_000.0   # plan p95 input-to-visible ceiling, UI class
DEATH_NOTICE_MS = 500.0       # a dead child must be observed within this
IGNORE_WINDOW_MS = 100.0      # an input must show an effect within this
EARLY_EXIT_TOLERANCE_MS = 100.0


@dataclass
class Check:
    name: str
    ok: bool
    detail: str

    def as_dict(self) -> dict[str, Any]:
        return {"check": self.name, "ok": self.ok, "detail": self.detail}


@dataclass
class Outcome:
    test: str
    checks: list[Check] = field(default_factory=list)
    evidence: str = ""

    @property
    def ok(self) -> bool:
        return all(check.ok for check in self.checks)

    def add(self, name: str, ok: bool, detail: str) -> None:
        self.checks.append(Check(name, ok, detail))

    def as_dict(self) -> dict[str, Any]:
        return {
            "test": self.test,
            "result": "pass" if self.ok else "fail",
            "checks": [c.as_dict() for c in self.checks],
            "evidence": self.evidence,
        }


def md5(path: Path) -> str:
    return hashlib.md5(path.read_bytes()).hexdigest()


def _wait_steps(steps: list[dict[str, Any]]) -> list[tuple[int, int]]:
    out = []
    for step in steps:
        text = step["step"]
        command, _, argument = text.replace(":", " ", 1).partition(" ")
        if command == "wait_ms":
            try:
                out.append((step["index"], int(argument)))
            except ValueError:
                continue
    return out


def evaluate_frozen_page(
    steps: list[dict[str, Any]], events: list[dict[str, Any]],
    step_times_ns: dict[int, int], receipt: dict[str, str],
) -> Outcome:
    """A scheduled wait must not stretch; chrome echo must stay fast; the page must live."""
    out = Outcome("frozen_page")
    stretches = []
    for index, declared in _wait_steps(steps):
        start = step_times_ns.get(index - 1)
        end = step_times_ns.get(index)
        if start is None or end is None:
            continue
        observed = (end - start) / 1e6
        stretches.append((index, declared, round(observed, 1)))
    worst = max(stretches, key=lambda row: row[2] - row[1]) if stretches else None
    if worst is None:
        out.add("wait_tracked", False, "no timed step pair observed")
    else:
        slack = worst[2] - worst[1]
        out.add(
            "scheduled_wait_not_stretched", slack <= WAIT_TOLERANCE_MS,
            f"wait_ms {worst[1]} at step {worst[0]} took {worst[2]} ms "
            f"(slack {slack:.1f} ms, limit {WAIT_TOLERANCE_MS} ms)",
        )
    derived = trace_mod.derive(events)
    ui_p95 = derived["ui_to_present_us"]["p95"]
    out.add(
        "chrome_echo_within_limit", ui_p95 is not None and ui_p95 <= UI_ECHO_LIMIT_US,
        f"chrome input-to-present p95={ui_p95} us (limit {UI_ECHO_LIMIT_US} us)",
    )
    blocked = _blocked_window_ns(step_times_ns)
    page_frames = [
        e for e in events
        if e["kind"] == "frame_presented" and blocked is not None
        and blocked[0] <= e["t_ns"] <= blocked[1] and (e.get("bytes") or 0) > 0
    ] if blocked else []
    out.add(
        "page_represented_while_blocked", bool(page_frames),
        f"{len(page_frames)} page frame(s) inside the blocked window",
    )
    return out


def _blocked_window_ns(step_times_ns: dict[int, int]) -> tuple[int, int] | None:
    """Window between the first and last stretched wait, when one exists."""
    if not step_times_ns:
        return None
    ordered = [step_times_ns[k] for k in sorted(step_times_ns)]
    return (ordered[0], ordered[-1])


def evaluate_early_exit(
    declared: int, steps: list[dict[str, Any]], receipt: dict[str, str],
    exit_code: int | None, wall_ms: float | None, events: list[dict[str, Any]],
    step_times_ns: dict[int, int], declared_wait_ms: int,
) -> Outcome:
    out = Outcome("early_exit")
    out.add("exit_zero", exit_code == 0, f"exit={exit_code}")
    out.add("terminal_close_receipt", receipt.get("close_reason") == "user-closed",
            f"close_reason={receipt.get('close_reason')!r}")
    out.add("declared_step_count", len(steps) == declared,
            f"{len(steps)} steps observed of {declared} declared")
    out.add("ordered_complete_sequence",
            [s["index"] for s in steps] == list(range(1, len(steps) + 1)) and steps[-1]["step"] == "close"
            if steps else False,
            "steps " + ",".join(s["step"].split()[0] for s in steps[:8]))
    if declared_wait_ms and wall_ms is not None:
        out.add("span_covers_declared_waits", wall_ms >= declared_wait_ms - EARLY_EXIT_TOLERANCE_MS,
                f"wall={wall_ms:.0f} ms vs declared waits {declared_wait_ms} ms")
    presented = [e for e in events if e["kind"] == "frame_presented"]
    last_input = max((e["t_ns"] for e in events if e["kind"] == "input"), default=None)
    after = [e for e in presented if last_input is not None and e["t_ns"] > last_input]
    out.add("frame_after_last_input", bool(after), f"{len(after)} frame(s) after the last input")
    return out


def evaluate_stale_frame(
    receipt: dict[str, str], events: list[dict[str, Any]], killed_at_ns: int | None,
) -> Outcome:
    out = Outcome("stale_frame")
    out.add("child_killed", killed_at_ns is not None,
            f"kill at {killed_at_ns} ns" if killed_at_ns else "no child was available to kill")
    out.add("death_observed", receipt.get("crashed") == "true",
            f"crashed={receipt.get('crashed')!r}")
    rejected = [e for e in events if e["kind"] == "frame_rejected"]
    out.add("frames_rejected_after_death", bool(rejected),
            f"{len(rejected)} frame_rejected event(s)")
    if killed_at_ns is not None:
        after = [e for e in events
                 if e["kind"] == "frame_presented" and e["t_ns"] > killed_at_ns]
        rejected_after = [e for e in derived_since(rejected, killed_at_ns)]
        out.add("post_death_frames_marked",
                bool(rejected_after) or not after,
                f"{len(after)} frame(s) presented after death, "
                f"{len(rejected_after)} of them classified")
    else:
        out.add("post_death_frames_marked", False, "no death")
    return out


def derived_since(events: list[dict[str, Any]], t_ns: int) -> list[dict[str, Any]]:
    return [e for e in events if e["t_ns"] > t_ns]


def evaluate_ignored_input(
    events: list[dict[str, Any]], receipt: dict[str, str], captures: tuple[Path, Path] | None,
    scroll_target_ok: bool,
) -> Outcome:
    out = Outcome("ignored_input")
    wheel = [e for e in events if e["kind"] == "input" and e.get("input_kind") == "scroll"]
    out.add("wheel_reached_host", bool(wheel), f"{len(wheel)} scroll input event(s)")
    acted = False
    for event in wheel:
        for later in events:
            if later["kind"] == "frame_presented" and 0 < later["t_ns"] - event["t_ns"] <= IGNORE_WINDOW_MS * 1e6:
                if (later.get("bytes") or 0) > 0:
                    acted = True
    out.add("scroll_caused_present", acted,
            "a scroll produced an upload within the window" if acted
            else f"no upload within {IGNORE_WINDOW_MS} ms of any scroll")
    if captures is not None:
        diff = pngdiff.compare(captures[0], captures[1])
        floor = min(VISIBLE_CHANGE_PX, max(1, int(diff["total"]) // 100))
        out.add("scroll_changed_pixels", int(diff["changed"]) >= floor,
                f"{diff['changed']} px changed (floor {floor} of {diff['total']}) "
                f"max delta {diff['max_delta']}")
    else:
        out.add("scroll_changed_pixels", False, "no captures")
    out.add("receipt_scroll_reflects_input",
            bool(scroll_target_ok),
            f"scroll_y={receipt.get('scroll_y')!r}")
    return out


def evaluate_duplicate_commit(
    events: list[dict[str, Any]], captures: tuple[Path, Path] | None,
) -> Outcome:
    out = Outcome("duplicate_commit")
    derived = trace_mod.derive(events)
    commits = derived["commits"]
    dupes = derived["duplicate_commits"]
    out.add("one_commit_per_navigation", not dupes,
            f"commits per nav={commits}" if commits else "no navigation committed")
    if captures is None:
        out.add("no_duplicate_present_of_identical_content", False, "no captures")
        return out
    diff = pngdiff.compare(captures[0], captures[1])
    uploads = [e for e in events if e["kind"] == "frame_presented" and (e.get("bytes") or 0) > 0]
    identical = bool(diff["identical"])
    out.add(
        "no_duplicate_present_of_identical_content",
        not (identical and len(uploads) >= 2),
        (f"identical captures ({diff['changed']} px changed) with "
         f"{len(uploads)} full upload(s) between them") if identical
        else f"captures differ ({diff['changed']} px changed)",
    )
    return out


def step_times(run_dir: Path) -> tuple[dict[int, int], list[dict[str, Any]]]:
    """Maps a step index to its observed t_ns using the host trace's own clock."""
    steps: list[dict[str, Any]] = []
    times: dict[int, int] = {}
    raw = json.loads((run_dir / "raw-samples.json").read_text(encoding="utf-8"))
    steps = raw.get("steps", [])
    host_trace = (run_dir / "host-trace.jsonl")
    if not host_trace.is_file():
        return times, steps
    index = 0
    for line in host_trace.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        event = json.loads(line)
        if event.get("kind") == "journey_step":
            index = int(event.get("step_index", index + 1))
            times[index] = int(event.get("ts_us", 0)) * 1000
    return times, steps





def _run(name: str, run_dir: Path, url: str, script_text: str, timeout_ms: int,
         **kwargs: Any) -> tuple[bool, dict[str, Any]]:
    result = replay.run_once(name, url, script_text, run_dir, timeout_ms, **kwargs)
    return True, summarize_raw(result, run_dir)


def summarize_raw(result: replay.RunResult, run_dir: Path) -> dict[str, Any]:
    events = trace_mod.read(run_dir / "trace.jsonl")
    return {
        "events": events,
        "receipt": result.receipt,
        "exit_code": result.exit_code,
        "wall_ms": result.wall_ms,
        "killed_at_ns": result.killed_at_ns,
        "run_dir": run_dir,
    }


def run_frozen_page(root: Path) -> Outcome:
    run_dir = root / "frozen_page"
    shots = run_dir / "shots"
    shots.mkdir(parents=True, exist_ok=True)
    body = ["wait_idle 6000", "wait_ms 300", "wait_ms 300", "wait_ms 300",
            "click_omnibox", "type echo", "wait_ms 60", f"screenshot {shots / 'echo.png'}"]
    script = "\n".join(body) + "\nclose\n"
    result = replay.run_once("frozen_page", f"{ORIGIN}/busy", script, run_dir, 15_000)
    raw = summarize_raw(result, run_dir)
    times, steps = step_times(run_dir)
    outcome = evaluate_frozen_page(steps, raw["events"], times, raw["receipt"])
    outcome.evidence = str(run_dir)
    return outcome


def run_early_exit(root: Path) -> Outcome:
    run_dir = root / "early_exit"
    shots = run_dir / "shots"
    shots.mkdir(parents=True, exist_ok=True)
    body = ["wait_ms 250", "wait_ms 250", "scroll_down 300"] + [f"wait_ms 250" for _ in range(4)]
    script = ("wait_idle 6000\n" + "\n".join(body)
              + f"\nscreenshot {shots / 'end.png'}\nclose\n")
    result = replay.run_once("early_exit", f"{ORIGIN}/tall", script, run_dir, 20_000)
    raw = summarize_raw(result, run_dir)
    times, steps = step_times(run_dir)
    outcome = evaluate_early_exit(1 + len(body) + 2, steps, raw["receipt"],
                                 raw["exit_code"], raw["wall_ms"], raw["events"],
                                 times, 1500)
    # Second half: prove the detector bites when the process dies early.
    kill_dir = root / "early_exit_killed"
    killed = replay.run_once("early_exit_killed", f"{ORIGIN}/tall", script, kill_dir,
                             20_000, kill_self_after_ms=700.0)
    kraw = summarize_raw(killed, kill_dir)
    ktimes, ksteps = step_times(kill_dir)
    kontrol = evaluate_early_exit(1 + len(body) + 2, ksteps, kraw["receipt"],
                                  kraw["exit_code"], kraw["wall_ms"], kraw["events"],
                                  ktimes, 1500)
    outcome.add("detects_forced_early_exit", not kontrol.ok,
                "forced SIGKILL at 700 ms is reported as a failure"
                if not kontrol.ok else "forced early exit still looked complete")
    outcome.evidence = str(run_dir)
    return outcome


def run_stale_frame(root: Path) -> Outcome:
    run_dir = root / "stale_frame"
    # `wait_idle` returns as soon as the page settles (well under a second),
    # so the kill deadline is anchored after a fixed hold, not after idle.
    body = ["wait_idle 6000", "wait_ms 1500", "scroll_down 300", "wait_ms 400",
            "scroll_down 300", "wait_ms 400", "scroll_down 300", "wait_ms 400"]
    script = "\n".join(body) + "\nclose\n"
    result = replay.run_once("stale_frame", f"{ORIGIN}/tall", script, run_dir, 15_000,
                             kill_child_after_ms=700.0)
    raw = summarize_raw(result, run_dir)
    outcome = evaluate_stale_frame(raw["receipt"], raw["events"], raw["killed_at_ns"])
    outcome.evidence = str(run_dir)
    return outcome


def run_ignored_input(root: Path) -> Outcome:
    run_dir = root / "ignored_input"
    shots = run_dir / "shots"
    shots.mkdir(parents=True, exist_ok=True)
    script = (f"wait_idle 6000\nwait_ms 400\nscreenshot {shots / 'a.png'}\n"
              f"scroll_down 400\nwait_ms 250\nscreenshot {shots / 'b.png'}\nclose\n")
    result = replay.run_once("ignored_input", f"{ORIGIN}/quiet", script, run_dir, 15_000)
    raw = summarize_raw(result, run_dir)
    captures = (shots / "a.png", shots / "b.png")
    outcome = evaluate_ignored_input(raw["events"], raw["receipt"],
                                     captures if all(p.is_file() for p in captures) else None,
                                     int(raw["receipt"].get("scroll_y", "0")) > 0)
    outcome.evidence = str(run_dir)
    return outcome


def run_duplicate_commit(root: Path) -> Outcome:
    run_dir = root / "duplicate_commit"
    shots = run_dir / "shots"
    shots.mkdir(parents=True, exist_ok=True)
    script = (f"wait_idle 6000\nwait_ms 400\nscreenshot {shots / 'a.png'}\n"
              f"wait_ms 500\nscreenshot {shots / 'b.png'}\nclose\n")
    result = replay.run_once("duplicate_commit", f"{ORIGIN}/quiet", script, run_dir, 15_000)
    raw = summarize_raw(result, run_dir)
    captures = (shots / "a.png", shots / "b.png")
    outcome = evaluate_duplicate_commit(
        raw["events"], captures if all(p.is_file() for p in captures) else None)
    outcome.evidence = str(run_dir)
    return outcome


# ---------------------------------------------------------------- self-tests


def _ev(kind: str, t_ms: float, **fields: Any) -> dict[str, Any]:
    return {"kind": kind, "t_ns": int(t_ms * 1e6), **fields}


def self_test() -> int:
    """Proves each detector fails on a deliberately broken input and passes on a good one."""
    failures = 0
    tmp = Path("/tmp/ms03-selftest")
    tmp.mkdir(exist_ok=True)
    import base64
    white = base64.b64decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAADklEQVR4nGP4DwUMMAYAj4IP8TylVlEAAAAASUVORK5CYII="
    )
    black = base64.b64decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAC0lEQVR4nGNgQAcAABIAAXfx+gAAAAAASUVORK5CYII="
    )
    (tmp / "same-a.png").write_bytes(white)
    (tmp / "same-b.png").write_bytes(white)
    (tmp / "diff-a.png").write_bytes(white)
    (tmp / "diff-b.png").write_bytes(black)
    good_steps = [{"index": 1, "step": "wait_idle 6000"}, {"index": 2, "step": "wait_ms 250"},
                  {"index": 3, "step": "close"}]
    good_times = {1: 0, 2: 250_000_000, 3: 400_000_000}
    good_events = [_ev("input", 260, input_kind="key", region="page"),
                   _ev("frame_presented", 270, bytes=trace_mod.CHROME_STRIP_BYTES)]

    cases = [
        ("frozen_page@good", evaluate_frozen_page(good_steps, good_events, good_times, {})),
        ("frozen_page@stretched",
         evaluate_frozen_page([{"index": 1, "step": "wait_ms 250"}, {"index": 2, "step": "close"}],
                              good_events, {1: 0, 2: 2_700_000_000}, {})),
        ("early_exit@good", evaluate_early_exit(3, good_steps, {"close_reason": "user-closed"},
                                                0, 1500, good_events, good_times, 250)),
        ("early_exit@short", evaluate_early_exit(3, good_steps[:2], {}, None, 400,
                                                 good_events, good_times, 1500)),
        ("stale_frame@good", evaluate_stale_frame({"crashed": "true"},
                                                  [_ev("frame_rejected", 10)], 1)),
        ("stale_frame@ignored", evaluate_stale_frame({"crashed": "false"},
                                                     [_ev("frame_presented", 10)], 1)),
        ("ignored_input@good", evaluate_ignored_input(
            [_ev("input", 100, input_kind="scroll"), _ev("frame_presented", 140, bytes=8)],
            {"scroll_y": "400"}, (tmp / "diff-a.png", tmp / "diff-b.png"), True)),
        ("ignored_input@ignored", evaluate_ignored_input(
            [_ev("input", 100, input_kind="scroll")], {"scroll_y": "0"}, None, False)),
        ("duplicate_commit@good", evaluate_duplicate_commit(
            [_ev("nav_committed", 10, nav=1)], (tmp / "diff-a.png", tmp / "diff-b.png"))),
        ("duplicate_commit@dup", evaluate_duplicate_commit(
            [_ev("nav_committed", 10, nav=1), _ev("nav_committed", 20, nav=1)], None)),
    ]
    cases += [
        ("duplicate_present@good", evaluate_duplicate_commit(
            [_ev("nav_committed", 10, nav=1), _ev("frame_presented", 20, bytes=1),
             _ev("frame_presented", 30, bytes=1)],
            (tmp / "diff-a.png", tmp / "diff-b.png"))),
        ("duplicate_present@dup", evaluate_duplicate_commit(
            [_ev("nav_committed", 10, nav=1), _ev("frame_presented", 20, bytes=1),
             _ev("frame_presented", 30, bytes=1)],
            (tmp / "same-a.png", tmp / "same-b.png"))),
    ]

    expectation = {"good": True}
    for name, outcome in cases:
        want = expectation.get(name.split("@")[1], False)
        ok = outcome.ok == want
        failures += 0 if ok else 1
        print(f"  {'ok ' if ok else 'BAD'} {name}: result={outcome.as_dict()['result']} "
              f"(expected {'pass' if want else 'fail'})")
    return failures


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path,
                        default=REPO / "evidence/perf/moonshot03/negatives")
    parser.add_argument("--test", default="all",
                        choices=["all", "frozen_page", "early_exit", "stale_frame",
                                 "ignored_input", "duplicate_commit"])
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--lock", type=Path, default=lock.DEFAULT_LOCK)
    parser.add_argument("--no-lock", action="store_true")
    parser.add_argument("--shell", type=Path, default=None,
                        help="host binary with a sibling ae-renderer")
    parser.add_argument("--conditions", type=Path,
                        default=REPO / "evidence/perf/moonshot03/conditions.json")
    args = parser.parse_args(argv)

    if args.self_test:
        print("detector self-tests:")
        bad = self_test()
        print(f"self-test {'ok' if bad == 0 else f'{bad} broken'} detectors")
        return 0 if bad == 0 else 1

    if args.shell is not None:
        replay.SHELL = args.shell.resolve()
        replay.RENDERER = replay.SHELL.parent / "ae-renderer"
    if not replay.SHELL.is_file():
        print(f"missing {replay.SHELL}", file=sys.stderr)
        return 2
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    root = args.out / f"{replay.BASE_SHA[:12]}-{stamp}"
    root.mkdir(parents=True, exist_ok=True)

    if args.conditions.is_file():
        drift = subprocess.run(
            [sys.executable, str(Path(__file__).parent / "conditions.py"), "assert",
             "--against", str(args.conditions)], capture_output=True, text=True, check=False)
        if drift.returncode != 0:
            print(drift.stderr.strip(), file=sys.stderr)
            (root / "CONDITION-DRIFT.txt").write_text(drift.stderr, encoding="utf-8")

    slot: lock.Held | None = None
    if not args.no_lock and not os.environ.get(lock.HELD_ENV):
        try:
            slot = lock.Held(args.lock, f"negatives {args.test}")
            slot.__enter__()
        except lock.SlotBusy as busy:
            print(f"measurement slot busy: {busy}", file=sys.stderr)
            return 3

    selected = list(_BY_NAME) if args.test == "all" else [args.test]
    global ORIGIN
    results: list[dict[str, Any]] = []
    with FixtureServer() as origin:
        ORIGIN = origin.base_url
        for name in selected:
            print(f"[{name}] running", flush=True)
            try:
                outcome = _BY_NAME[name](root)
            except Exception as err:  # noqa: BLE001 - report, never swallow
                outcome = Outcome(name)
                outcome.add("completed", False, f"{type(err).__name__}: {err}")
            record = outcome.as_dict()
            record["base_sha"] = replay.BASE_SHA
            results.append(record)
            print(f"[{name}] {record['result'].upper()}")
            for check in record["checks"]:
                print(f"    {'ok  ' if check['ok'] else 'FAIL'} {check['check']}: {check['detail']}")

    (root / "results.json").write_text(json.dumps({
        "schema": "aux-engine/moonshot03-negatives@1",
        "base_sha": replay.BASE_SHA,
        "results": results,
        "self_test": "rerun with --self-test",
    }, indent=2) + "\n", encoding="utf-8")
    if slot is not None:
        slot.__exit__()
    failed = [r["test"] for r in results if r["result"] == "fail"]
    print(f"\n{len(results) - len(failed)}/{len(results)} negative tests pass; "
          f"failing today: {', '.join(failed) if failed else 'none'}")
    print(f"evidence: {root}")
    return 1 if failed else 0


_BY_NAME = {
    "frozen_page": run_frozen_page,
    "early_exit": run_early_exit,
    "stale_frame": run_stale_frame,
    "ignored_input": run_ignored_input,
    "duplicate_commit": run_duplicate_commit,
}
ORIGIN = ""


if __name__ == "__main__":
    raise SystemExit(main())
