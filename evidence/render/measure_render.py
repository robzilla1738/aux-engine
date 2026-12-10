#!/usr/bin/env python3
"""Measure the render evidence: A12 goldens, the A11 reftest receipt, CLI timing.

Every number in the emitted JSON is read from a committed artifact, decoded from a
committed PNG, or timed from a real process run. Nothing is estimated.

Usage (from the repository root):

    python3 evidence/render/measure_render.py \
        --binary target/release/ae-shell-headless \
        --out evidence/render/render-metrics.json

Without ``--binary`` the CLI section is omitted and the rest is still measured.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import statistics
import subprocess
import sys
import time
from pathlib import Path

from PIL import Image

SCHEMA = "aux-engine-render-metrics/1"
GOLDEN_DIR = Path("crates/ae-shell-headless/tests/golden")
PAGES_DIR = Path("crates/ae-shell-headless/tests/pages")
FIXTURE_SOURCE = Path("crates/ae-shell-headless/tests/golden_pages.rs")
REFTEST_RECEIPT = Path("evidence/wpt-reftest-css-color.json")
CORPUS_CANDIDATES = (
    Path("corpora/wpt/css/css-color"),
    Path("../corpora/wpt/css/css-color"),
)
CLI_FIXTURE = PAGES_DIR / "inline.html"
CLI_RUNS = 3

# The E3 table is cited from the resolve-cost commit message, not re-measured.
E3_COMMIT = "fefb2cbacb03d751280b8b3bc8e2c70ed3fb85e7"
E3_TABLE = [
    # (elements, depth, baseline ns/elem, memo ns/elem, cited ratio)
    (100, 5, 12442, 12721, "0.99x"),
    (100, 20, 57249, 50558, "1.12x"),
    (100, 50, 171560, 130275, "1.31x"),
    (1000, 5, 10294, 10441, "0.99x"),
    (1000, 20, 61154, 51923, "1.16x"),
    (1000, 50, 228750, 170000, "1.35x"),
    (10000, 5, 10077, 10462, "0.98x"),
    (10000, 20, 60333, 51667, "1.16x"),
    (10000, 50, 235000, 175000, "1.34x"),
]

DARK = lambda rgb: all(channel <= 96 for channel in rgb)  # noqa: E731
NON_WHITE = lambda rgb: any(channel < 250 for channel in rgb)  # noqa: E731


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def png_chunks(data: bytes) -> list[str]:
    chunks: list[str] = []
    offset = 8
    while offset + 8 <= len(data):
        length = int.from_bytes(data[offset : offset + 4], "big")
        kind = data[offset + 4 : offset + 8].decode("ascii")
        chunks.append(kind)
        offset += 12 + length
    return chunks


def png_header(data: bytes) -> dict:
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise SystemExit("golden is not a PNG")
    width = int.from_bytes(data[16:20], "big")
    height = int.from_bytes(data[20:24], "big")
    return {
        "bit_depth": data[24],
        "color_type": data[25],
        "interlace": data[28],
        "ihdr_width": width,
        "ihdr_height": height,
    }


def parse_fixtures() -> list[dict]:
    """Read the fixture contract out of golden_pages.rs so it cannot drift."""
    source = FIXTURE_SOURCE.read_text(encoding="utf-8")
    start = source.index("const FIXTURES: [Fixture; 3] = [")
    body = source[start:]
    blocks = body.split("    Fixture {")[1:]
    fixtures = []
    band_pattern = re.compile(
        r"Band \{\s*x0: (\d+),\s*y0: (\d+),\s*x1: (\d+),\s*y1: (\d+),?\s*\}", re.S
    )
    for block in blocks:
        stem = re.search(r'stem: "([^"]+)"', block)
        height = re.search(r"height: (\d+)", block)
        text_ink = re.search(r"text_ink: &\[(.*?)\],\s*\n\s*line_ink:", block, re.S)
        line_ink = re.search(r"line_ink: &\[(.*?)\],\s*\n\s*blank:", block, re.S)
        if not (stem and height and text_ink and line_ink):
            raise SystemExit("cannot parse FIXTURES from golden_pages.rs")
        fixtures.append(
            {
                "stem": stem.group(1),
                "height": int(height.group(1)),
                "text_ink_bands": [tuple(map(int, m.groups())) for m in band_pattern.finditer(text_ink.group(1))],
                "line_ink_bands": [tuple(map(int, m.groups())) for m in band_pattern.finditer(line_ink.group(1))],
            }
        )
    return fixtures


def flat_pixels(image: Image.Image) -> list:
    getter = getattr(image, "get_flattened_data", None)
    return list(getter()) if getter is not None else list(image.getdata())


def band_counts(image: Image.Image, bands: list[tuple[int, int, int, int]]) -> dict:
    width, height = image.size
    pixels = flat_pixels(image)
    colors = [pixel[:3] for pixel in pixels]
    counts = []
    total = 0
    for x0, y0, x1, y1 in bands:
        dark = 0
        for y in range(max(0, y0), min(height, y1)):
            row = y * width
            for x in range(max(0, x0), min(width, x1)):
                if DARK(colors[row + x]):
                    dark += 1
        counts.append({"band": [x0, y0, x1, y1], "dark_pixels": dark})
        total += dark
    return {"bands": counts, "dark_pixels": total}


def measure_fixtures() -> list[dict]:
    fixtures = []
    for spec in parse_fixtures():
        path = GOLDEN_DIR / f"{spec['stem']}.png"
        data = path.read_bytes()
        image = Image.open(path)
        rgba = image.convert("RGBA")
        text = band_counts(rgba, spec["text_ink_bands"])
        line = band_counts(rgba, spec["line_ink_bands"])
        width, height = rgba.size
        non_white = sum(1 for pixel in flat_pixels(rgba) if NON_WHITE(pixel[:3]))
        fixtures.append(
            {
                "stem": spec["stem"],
                "golden": str(path),
                "width": width,
                "height": height,
                "contract_height": spec["height"],
                "png_bytes": len(data),
                "sha256": sha256(data),
                "png_chunks": png_chunks(data),
                "png_header": png_header(data),
                "text_ink_bands": text["bands"],
                "text_ink_pixels": text["dark_pixels"],
                "decoration_ink_bands": line["bands"],
                "decoration_ink_pixels": line["dark_pixels"],
                "non_white_pixels": non_white,
            }
        )
    return fixtures


def fail_shape(row: dict) -> str:
    reason = row.get("reason", "")
    if row.get("actual_size") != row.get("expected_size"):
        return "size-mismatch"
    if reason.startswith("channel delta"):
        return "channel-delta"
    return reason or "unknown"


def measure_reftest() -> dict:
    document = json.loads(REFTEST_RECEIPT.read_text(encoding="utf-8"))
    tests = document["tests"]
    statuses = {}
    for row in tests:
        statuses[row["status"]] = statuses.get(row["status"], 0) + 1

    hash_shapes = {"both": 0, "expected_only": 0, "actual_only": 0, "none": 0}
    for row in tests:
        hashes = row.get("artifact_hashes", {})
        key = ("both" if "actual" in hashes and "expected" in hashes
               else "expected_only" if "expected" in hashes
               else "actual_only" if "actual" in hashes
               else "none")
        hash_shapes[key] += 1

    errors = []
    for row in tests:
        if row["status"] != "error":
            continue
        reason = row.get("reason", "")
        side = "actual"
        if reason.startswith("expected:"):
            side = "expected"
        elif reason.startswith("actual:"):
            side = "actual"
        message = reason.split(":", 1)[1].strip() if ":" in reason else reason
        errors.append(
            {
                "name": row["name"],
                "failing_side": side,
                "reason": message,
                "artifact_hashes": sorted(row.get("artifact_hashes", {})),
            }
        )
    error_reasons: dict[str, int] = {}
    for row in errors:
        error_reasons[row["reason"]] = error_reasons.get(row["reason"], 0) + 1
    fails = [row for row in tests if row["status"] == "fail"]
    fail_shapes: dict[str, int] = {}
    for row in fails:
        shape = fail_shape(row)
        fail_shapes[shape] = fail_shapes.get(shape, 0) + 1

    selection = {}
    corpus_dir = next((path for path in CORPUS_CANDIDATES if path.is_dir()), None)
    if corpus_dir is not None:
        candidates = sorted(
            name
            for name in os.listdir(corpus_dir)
            if name.endswith(".html") and not name.endswith("-ref.html")
        )
        selected = 0
        for name in candidates:
            text = (corpus_dir / name).read_text(encoding="utf-8", errors="replace")
            has_match = re.search(r"<link[^>]*rel\s*=\s*[\"']?match", text, re.I) is not None
            sibling = (corpus_dir / name.replace(".html", "-ref.html")).exists()
            if has_match or sibling:
                selected += 1
        selection = {
            "directory": str(corpus_dir),
            "candidate_documents": len(candidates),
            "selected_reftests": selected,
            "unselected_documents": len(candidates) - selected,
            "reference_documents": sum(
                1 for name in os.listdir(corpus_dir) if name.endswith("-ref.html")
            ),
        }

    counters = {
        "total": document.get("total"),
        "executed": document.get("executed"),
        "passed": document.get("passed"),
        "failed": document.get("failed"),
        "errors": document.get("errors"),
        "skipped": document.get("skipped"),
    }
    cross_checks = {
        "total_equals_row_count": counters["total"] == len(tests),
        "executed_equals_pass_fail_error": counters["executed"]
        == counters["passed"] + counters["failed"] + counters["errors"],
        "statuses_sum_to_total": sum(statuses.values()) == counters["total"],
        "statuses": statuses,
        "skipped_equals_zero": counters["skipped"] == 0,
    }

    return {
        "receipt": str(REFTEST_RECEIPT),
        "receipt_sha256": sha256(REFTEST_RECEIPT.read_bytes()),
        "schema": document.get("schema"),
        "suite": document.get("suite"),
        "harness": document.get("harness"),
        "counters": counters,
        "pass_rate": counters["passed"] / counters["total"],
        "policy": document.get("policy"),
        "viewport": document.get("viewport"),
        "cross_checks": cross_checks,
        "artifact_hashes": {
            "shape": hash_shapes,
            "path_entries": sum(1 for row in tests if "artifacts" in row),
            "unique_expected": len({row["artifact_hashes"]["expected"] for row in tests if "expected" in row.get("artifact_hashes", {})}),
            "unique_actual": len({row["artifact_hashes"]["actual"] for row in tests if "actual" in row.get("artifact_hashes", {})}),
            "pass_rows_with_equal_hashes": sum(
                1
                for row in tests
                if row["status"] == "pass"
                and row["artifact_hashes"].get("actual") == row["artifact_hashes"].get("expected")
            ),
            "pass_rows_total": statuses.get("pass", 0),
        },
        "errors": errors,
        "error_reasons": error_reasons,
        "fail_shapes": fail_shapes,
        "fail_max_channel_delta": sorted({row.get("max_channel_delta") for row in fails}),
        "fail_differing_pixels": {
            "min": min(row.get("differing_pixels", 0) for row in fails) if fails else None,
            "median": statistics.median(row.get("differing_pixels", 0) for row in fails) if fails else None,
            "max": max(row.get("differing_pixels", 0) for row in fails) if fails else None,
        },
        "corpus_selection": selection,
    }


def measure_e3() -> dict:
    rows = []
    by_depth: dict[int, list[float]] = {}
    for elements, depth, baseline, memo, cited in E3_TABLE:
        ratio = float(cited.rstrip("x"))
        by_depth.setdefault(depth, []).append(ratio)
        rows.append(
            {
                "elements": elements,
                "depth": depth,
                "baseline_ns_per_element": baseline,
                "memo_ns_per_element": memo,
                "cited_ratio": cited,
                "ratio": ratio,
                "baseline_over_memo_from_rounded_ns": round(baseline / memo, 4),
                "speedup_percent": round((ratio - 1.0) * 100.0, 2),
            }
        )
    summary = {
        depth: {
            "ratios": ratios,
            "min_ratio": min(ratios),
            "max_ratio": max(ratios),
            "range": round(max(ratios) - min(ratios), 4),
            "mean_ratio": round(statistics.fmean(ratios), 4),
            "mean_speedup_percent": round((statistics.fmean(ratios) - 1.0) * 100.0, 2),
        }
        for depth, ratios in sorted(by_depth.items())
    }
    return {
        "source": {
            "kind": "commit-message-table",
            "commit": E3_COMMIT,
            "commit_subject": "perf(ae-render-tree): snapshot each element's DOM facts once per build",
            "measurement": "release build, /usr/bin/time -p user CPU time, one build subtracted from K builds, median of 5",
            "re_measured": False,
            "note": (
                "ratios are the commit's rounded ratio column; the ns columns are "
                "rounded integers, so a ratio recomputed from them can differ in the "
                "second decimal"
            ),
        },
        "rows": rows,
        "depth_summary": summary,
        "flat_in_n": {
            depth: stats["range"] <= 0.05 for depth, stats in summary.items()
        },
    }


def run_cli(binary: Path, fixture: Path, label: str) -> dict:
    output = Path(f"/tmp/wave3-E2-cli-{label}.png")
    started = time.perf_counter()
    result = subprocess.run(
        [str(binary), "render", str(fixture), str(output)],
        capture_output=True,
        check=False,
    )
    wall_ms = (time.perf_counter() - started) * 1000.0
    data = output.read_bytes() if output.exists() else b""
    output.unlink(missing_ok=True)
    return {
        "exit_code": result.returncode,
        "wall_ms": round(wall_ms, 3),
        "output_bytes": len(data),
        "output_sha256": sha256(data),
        "stdout": result.stdout.decode("utf-8", "replace").strip(),
        "stderr": result.stderr.decode("utf-8", "replace").strip(),
    }


def summarize(runs: list[dict]) -> dict:
    walls = [run["wall_ms"] for run in runs]
    return {
        "runs": len(runs),
        "min_ms": min(walls),
        "median_ms": statistics.median(walls),
        "max_ms": max(walls),
        "all_ms": walls,
    }


def measure_cli(binary: Path) -> dict:
    fixture_bytes = CLI_FIXTURE.read_bytes()
    golden = GOLDEN_DIR / "inline.png"
    golden_sha = sha256(golden.read_bytes())
    # The required 3-run series, starting from a cold binary/page cache.
    cold_runs = [run_cli(binary, CLI_FIXTURE, f"cold-{index}") for index in range(CLI_RUNS)]
    # A second series after one discarded warm-up, so the warm number is not a first-touch.
    run_cli(binary, CLI_FIXTURE, "warmup")
    warm_runs = [run_cli(binary, CLI_FIXTURE, f"warm-{index}") for index in range(CLI_RUNS)]
    all_runs = cold_runs + warm_runs
    hashes = {run["output_sha256"] for run in all_runs}
    return {
        "binary": str(binary),
        "binary_bytes": binary.stat().st_size,
        "binary_sha256": sha256(binary.read_bytes()),
        "fixture": str(CLI_FIXTURE),
        "fixture_bytes": len(fixture_bytes),
        "fixture_sha256": sha256(fixture_bytes),
        "golden_sha256": golden_sha,
        "cold_series": {"summary": summarize(cold_runs), "runs": cold_runs},
        "warm_series": {"summary": summarize(warm_runs), "runs": warm_runs},
        "deterministic_bytes": len(hashes) == 1,
        "distinct_output_hashes": len(hashes),
        "matches_golden": all(run["output_sha256"] == golden_sha for run in all_runs),
    }


def measure_bundle(repo: Path, receipt: Path) -> dict:
    """Exercise the documented bundle invocation and the --check determinism gate."""
    temp_dir = Path("/tmp/wave3-E2-bundle")
    temp_dir.mkdir(parents=True, exist_ok=True)
    bundle = temp_dir / "reftest-bundle.json"
    for stale in temp_dir.glob("*"):
        stale.unlink()
    commands = []
    for args in (
        ["--input", f"reftest={receipt}", "--out", str(bundle)],
        ["--input", f"reftest={receipt}", "--check", str(bundle)],
        ["--input", f"reftest={receipt}", "--check", "evidence/roadmap-bundle.json"],
    ):
        result = subprocess.run(
            [sys.executable, "tools/evidence/bundle.py", *args],
            capture_output=True,
            text=True,
            cwd=repo,
            check=False,
        )
        commands.append(
            {
                "command": "python3 tools/evidence/bundle.py " + " ".join(args),
                "exit_code": result.returncode,
                "stdout": result.stdout.strip(),
                "stderr": result.stderr.strip(),
            }
        )
    digest = None
    if bundle.exists():
        document = json.loads(bundle.read_text(encoding="utf-8"))
        digest = {
            "bundle_bytes": bundle.stat().st_size,
            "bundle_file_sha256": sha256(bundle.read_bytes()),
            "bundle_sha256": document.get("bundle_sha256"),
            "generator_version": document.get("generator_version"),
            "commit": document.get("commit"),
            "summary": document.get("summary"),
            "roadmap_reftest": [
                row for row in document.get("roadmap", []) if row.get("suite") == "reftest"
            ],
            "inputs_sha256": document.get("inputs_sha256"),
            "artifacts_sha256": document.get("artifacts_sha256"),
        }
    return {"commands": commands, "bundle": digest}


def source_has_body_text(path: Path) -> bool:
    """Heuristic: non-whitespace text outside head/style/script/title/comments."""
    html = path.read_text(encoding="utf-8", errors="replace")
    for tag in ("head", "style", "script", "title"):
        html = re.sub(rf"(?is)<{tag}\b.*?</{tag}>", "", html)
    html = re.sub(r"(?s)<!--.*?-->", "", html)
    return bool(re.sub(r"(?s)<[^>]+>", " ", html).strip())


def measure_reftest_rerun(
    baseline_path: Path,
    rerun_path: Path,
    second_run: Path | None,
    tests_dir: Path,
) -> dict:
    """Compare a fresh runner receipt with the committed A11 baseline."""
    baseline = json.loads(baseline_path.read_text(encoding="utf-8"))
    rerun = json.loads(rerun_path.read_text(encoding="utf-8"))
    rows = {row["name"]: row for row in baseline["tests"]}
    fresh = {row["name"]: row for row in rerun["tests"]}
    common = sorted(set(rows) & set(fresh))
    status_changes = []
    reasons = []
    by_status: dict[str, dict[str, int]] = {}
    text_correlation: dict[str, dict[str, int]] = {}
    for name in common:
        old, new = rows[name], fresh[name]
        identical = old.get("artifact_hashes") == new.get("artifact_hashes")
        bucket = by_status.setdefault(
            old["status"], {"rows": 0, "hash_identical": 0, "hash_changed": 0}
        )
        bucket["rows"] += 1
        bucket["hash_identical" if identical else "hash_changed"] += 1
        if old["status"] != new["status"]:
            status_changes.append(
                {"name": name, "baseline": old["status"], "rerun": new["status"]}
            )
        if old.get("reason") != new.get("reason"):
            reasons.append(
                {
                    "name": name,
                    "baseline_reason": old.get("reason", ""),
                    "rerun_reason": new.get("reason", ""),
                }
            )
        has_text = source_has_body_text(tests_dir / name)
        status_bucket = text_correlation.setdefault(
            old["status"],
            {
                "identical_with_source_text": 0,
                "identical_without_source_text": 0,
                "changed_with_source_text": 0,
                "changed_without_source_text": 0,
            },
        )
        key = (
            f"{'identical' if identical else 'changed'}_with"
            f"{'' if has_text else 'out'}_source_text"
        )
        status_bucket[key] += 1

    counters = lambda doc: {  # noqa: E731
        key: doc.get(key) for key in ("total", "executed", "passed", "failed", "errors", "skipped")
    }
    repeat = None
    if second_run is not None:
        repeat = {
            "second_run": str(second_run),
            "second_run_sha256": sha256(second_run.read_bytes()),
            "byte_identical": rerun_path.read_bytes() == second_run.read_bytes(),
        }
    return {
        "baseline": str(baseline_path),
        "baseline_sha256": sha256(baseline_path.read_bytes()),
        "rerun": str(rerun_path),
        "rerun_sha256": sha256(rerun_path.read_bytes()),
        "baseline_counters": counters(baseline),
        "rerun_counters": counters(rerun),
        "counters_equal": counters(baseline) == counters(rerun),
        "rows_common": len(common),
        "rows_only_baseline": sorted(set(rows) - set(fresh)),
        "rows_only_rerun": sorted(set(fresh) - set(rows)),
        "status_changes": status_changes,
        "hash_by_status": by_status,
        "text_correlation": text_correlation,
        "reason_changes": reasons,
        "repeat": repeat,
    }


def git(repo: Path, *args: str) -> str:
    return subprocess.run(
        ["git", *args], cwd=repo, capture_output=True, text=True, check=True
    ).stdout.strip()


def measure_ancestry(repo: Path) -> dict:
    baseline_commit = "de2a5b0a9"
    font_commit = "72b257ce9"
    parents = git(repo, "rev-list", "-1", "--parents", baseline_commit).split()[1:]
    base = parents[0] if parents else baseline_commit
    is_ancestor_of = lambda commit, ref: (  # noqa: E731
        subprocess.run(
            ["git", "merge-base", "--is-ancestor", commit, ref],
            cwd=repo,
            check=False,
        ).returncode
        == 0
    )
    render_commits = git(
        repo,
        "log",
        "--oneline",
        f"{base}..HEAD",
        "--",
        "crates/ae-text",
        "crates/ae-raster",
        "crates/ae-paint",
        "crates/ae-layout",
        "crates/ae-shell-headless",
        "crates/ae-render-tree",
        "crates/ae-style",
    ).splitlines()
    return {
        "baseline_evidence_commit": baseline_commit,
        "baseline_parents": parents,
        "baseline_generation_base": base,
        "font_commit": font_commit,
        "font_commit_is_ancestor_of_baseline_evidence": is_ancestor_of(
            font_commit, baseline_commit
        ),
        "font_commit_is_ancestor_of_head": is_ancestor_of(font_commit, "HEAD"),
        "render_path_commits_between_base_and_head": render_commits,
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, default=None)
    parser.add_argument("--out", type=Path, default=None)
    parser.add_argument("--commit", default=None)
    parser.add_argument("--reftest-rerun", type=Path, default=None)
    parser.add_argument("--reftest-rerun-second", type=Path, default=None)
    parser.add_argument("--reftest-runner", type=Path, default=None)
    parser.add_argument("--reftest-tests", type=Path, default=Path("../corpora/wpt/css/css-color"))
    parser.add_argument("--skip-bundle", action="store_true")
    args = parser.parse_args()

    commit = args.commit or subprocess.run(
        ["git", "rev-parse", "HEAD"], capture_output=True, text=True, check=True
    ).stdout.strip()

    document = {
        "schema": SCHEMA,
        "commit": commit,
        "commit_short": commit[:10],
        "fixtures": measure_fixtures(),
        "reftest": measure_reftest(),
        "e3_resolve_cost": measure_e3(),
    }
    if not args.skip_bundle:
        document["bundle_check"] = measure_bundle(Path.cwd(), REFTEST_RECEIPT)
    if args.reftest_rerun is not None:
        document["reftest_rerun"] = measure_reftest_rerun(
            REFTEST_RECEIPT,
            args.reftest_rerun,
            args.reftest_rerun_second,
            args.reftest_tests,
        )
        document["reftest_rerun"]["command"] = (
            "wpt_reftest_runner --tests ../corpora/wpt/css/css-color "
            "--corpus-root ../corpora/wpt --suite css-color --artifact-paths none"
        )
        document["reftest_rerun"]["baseline_render_ancestry"] = measure_ancestry(Path.cwd())
        if args.reftest_runner is not None:
            document["reftest_rerun"]["runner"] = {
                "path": str(args.reftest_runner),
                "bytes": args.reftest_runner.stat().st_size,
                "sha256": sha256(args.reftest_runner.read_bytes()),
            }
    if args.binary is not None:
        load_before = os.getloadavg()
        document["cli"] = measure_cli(args.binary)
        load_after = os.getloadavg()
        document["cli"]["host"] = {
            "cpu_count": os.cpu_count(),
            "load_average_before": [round(value, 2) for value in load_before],
            "load_average_after": [round(value, 2) for value in load_after],
        }

    text = json.dumps(document, indent=2, sort_keys=True) + "\n"
    if args.out is not None:
        args.out.write_text(text, encoding="utf-8")
        print(f"wrote {args.out} ({len(text)} bytes, sha256 {sha256(text.encode())})")
    else:
        sys.stdout.write(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
