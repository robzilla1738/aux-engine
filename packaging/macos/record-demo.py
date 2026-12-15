#!/usr/bin/env python3
"""Reproducible single-take unedited 45–90s native macOS demo recorder.

Drives Aux Engine Preview (`ae-shell window --script`) through a live public-web
showcase (launch -> address entry -> withaux.com -> scrolling -> GitHub rust-lang/rust
-> directory click -> Back -> tab switching -> Find -> Back) while capturing the exact
native macOS window rectangle in one continuous, unedited `screencapture -v` take
(no hidden cuts, disposable profile, zero private personal state).
"""

from __future__ import annotations

import argparse
import datetime
import json
import os
import subprocess
import tempfile
import time
from pathlib import Path


def build_demo_script() -> str:
    """Returns the continuous live demo script (~55–75s unedited native flow)."""
    return "\n".join(
        [
            # 1. Start on New Tab Page so viewers see clean launch & Aqua chrome.
            "wait_ms 1800",
            # 2. Type flagship withaux.com into the native omnibox.
            "click_omnibox",
            "wait_ms 350",
            "type https://withaux.com",
            "wait_ms 400",
            "key Enter",
            "wait_idle 45000",
            "assert_no_error_page",
            "assert_url withaux.com",
            "assert_text A beautiful browser",
            "wait_ms 2200",
            # 3. Scroll smoothly to showcase Retina content, then return and follow Features.
            "scroll_down 240",
            "wait_ms 600",
            "scroll_down 240",
            "wait_ms 900",
            "scroll_up 480",
            "wait_ms 700",
            "click_link Features",
            "wait_idle 35000",
            "assert_no_error_page",
            "assert_url withaux.com/features",
            "wait_ms 1600",
            "click_back",
            "wait_ms 1200",
            # 4. Open a second tab for public github.com/rust-lang/rust + click compiler + Back.
            "key cmd+t",
            "wait_ms 600",
            "type https://github.com/rust-lang/rust",
            "wait_ms 350",
            "key Enter",
            "wait_idle 40000",
            "assert_no_error_page",
            "assert_url github.com/rust-lang/rust",
            "wait_ms 1800",
            "click_link compiler",
            "wait_idle 35000",
            "assert_no_error_page",
            "assert_url github.com/rust-lang/rust/tree/",
            "wait_ms 1600",
            "click_back",
            "wait_ms 1200",
            # 5. Switch back to Tab 1, run native Find-in-page, then close cleanly.
            "key ctrl+tab",
            "wait_ms 1000",
            "key cmd+f",
            "wait_ms 400",
            "type Aux",
            "wait_ms 900",
            "key cmd+g",
            "wait_ms 900",
            "key Escape",
            "wait_ms 1000",
            "close",
        ]
    )


def find_window_bounds(pid: int, timeout_s: float = 20.0) -> dict[str, int] | None:
    """Locates the native NSWindow screen bounds for `pid` via CoreGraphics."""
    import Quartz  # type: ignore[import-not-found]

    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        wins = Quartz.CGWindowListCopyWindowInfo(
            Quartz.kCGWindowListOptionOnScreenOnly,
            Quartz.kCGNullWindowID,
        )
        for win in wins or ():
            if win.get("kCGWindowOwnerPID") == pid:
                b = win.get("kCGWindowBounds", {})
                w = int(round(b.get("Width", 0)))
                h = int(round(b.get("Height", 0)))
                if w > 240 and h > 160:
                    return {
                        "x": int(round(b.get("X", 0))),
                        "y": int(round(b.get("Y", 0))),
                        "w": w,
                        "h": h,
                    }
        time.sleep(0.1)
    return None


def git_head_sha(repo_root: Path) -> str:
    try:
        return subprocess.check_output(
            ["git", "-C", str(repo_root), "rev-parse", "--short", "HEAD"],
            text=True,
        ).strip()
    except Exception:
        return "unknown"


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Record a single-take unedited native macOS demo of Aux Engine Preview."
    )
    parser.add_argument("--binary", required=True, help="Path to ae-shell or app executable")
    parser.add_argument("--out", required=True, help="Output .mov video path")
    parser.add_argument("--receipt-out", help="Optional JSON receipt output path")
    parser.add_argument("--width", type=int, default=1280, help="Window width in points")
    parser.add_argument("--height", type=int, default=820, help="Window height in points")
    parser.add_argument(
        "--theme",
        choices=["light", "dark"],
        default="dark",
        help="Window chrome theme (default: dark)",
    )
    parser.add_argument(
        "--max-duration-secs",
        type=int,
        default=90,
        help="Hard cap for single-take recording duration in seconds (default: 90)",
    )
    parser.add_argument(
        "--profile-dir",
        default=str(Path(tempfile.gettempdir()) / "aux-engine-demo-profile"),
        help="Disposable profile directory",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print generated demo script and exit without recording",
    )
    args = parser.parse_args()

    script_text = build_demo_script()
    if args.dry_run:
        print(script_text)
        return 0

    binary = Path(args.binary).resolve()
    out_video = Path(args.out).resolve()
    out_video.parent.mkdir(parents=True, exist_ok=True)
    profile_dir = Path(args.profile_dir)
    profile_dir.mkdir(parents=True, exist_ok=True)
    script_path = profile_dir / "demo-script.txt"
    script_path.write_text(script_text + "\n")

    env = os.environ.copy()
    env["AUX_ENGINE_PROFILE_DIR"] = str(profile_dir)
    timeout_ms = max(60_000, (args.max_duration_secs + 30) * 1000)

    started = time.monotonic()
    app_proc = subprocess.Popen(
        [
            str(binary),
            "window",
            "--width",
            str(args.width),
            "--height",
            str(args.height),
            "--theme",
            args.theme,
            "--timeout-ms",
            str(timeout_ms),
            "--script",
            str(script_path),
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=env,
    )

    bounds = find_window_bounds(app_proc.pid, timeout_s=20.0)
    if bounds is None:
        app_proc.terminate()
        out, err = app_proc.communicate(timeout=10)
        raise SystemExit(f"demo window did not appear: out={out} err={err}")

    rect_arg = f"{bounds['x']},{bounds['y']},{bounds['w']},{bounds['h']}"
    rec_proc = subprocess.Popen(
        [
            "/usr/sbin/screencapture",
            "-v",
            "-x",
            "-C",
            "-R",
            rect_arg,
            "-V",
            str(args.max_duration_secs),
            str(out_video),
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )

    app_out, app_err = app_proc.communicate(timeout=args.max_duration_secs + 45)
    duration_secs = round(time.monotonic() - started, 2)
    if rec_proc.poll() is None:
        rec_proc.send_signal(2)  # SIGINT flushes .mov container cleanly
    rec_out, rec_err = rec_proc.communicate(timeout=20)

    repo_root = Path(__file__).resolve().parents[2]
    receipt = {
        "schema": "aux-engine/native-demo-receipt@1",
        "generated_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "commit": git_head_sha(repo_root),
        "video_path": str(out_video),
        "video_bytes": out_video.stat().st_size if out_video.exists() else 0,
        "duration_secs": duration_secs,
        "window_bounds": bounds,
        "theme": args.theme,
        "app_returncode": app_proc.returncode,
        "recorder_returncode": rec_proc.returncode,
        "app_stdout": app_out.strip(),
        "app_stderr": app_err.strip(),
        "recorder_stderr": (rec_out + "\n" + rec_err).strip(),
    }
    if args.receipt_out:
        rpath = Path(args.receipt_out)
        rpath.parent.mkdir(parents=True, exist_ok=True)
        rpath.write_text(json.dumps(receipt, indent=2) + "\n")

    print(
        f"Demo complete: rc={app_proc.returncode} duration={duration_secs}s "
        f"video={out_video} ({receipt['video_bytes']} bytes)"
    )
    return 0 if app_proc.returncode == 0 and receipt["video_bytes"] > 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
