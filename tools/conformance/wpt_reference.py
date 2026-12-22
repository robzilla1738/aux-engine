#!/usr/bin/env python3
"""Pinned Chrome WPT reference generator, stability comparator, and checker.

Spec: Aux Engine SPEC §1 (per-directory WPT gates vs pinned Chrome) and §24
(differential oracles and pinned corpora).
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import json
import os
import platform
import subprocess
import sys
import tomllib
from collections import Counter
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import wpt_inventory  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
SUMMARY_SCHEMA = "aux-engine/conformance/chrome-wpt-reference/1"
STABILITY_SCHEMA = "aux-engine/conformance/chrome-wpt-stability/1"
UNSTABLE_SCHEMA = "aux-engine/conformance/chrome-wpt-unstable/1"
DEFAULT_TEST_TYPES = ("testharness", "reftest", "crashtest", "print-reftest", "wdspec", "aamtest")


class ReferenceError(Exception):
    """Invalid pin, missing artifact, corrupt report, or failed check."""


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def load_json(path: Path) -> Any:
    opener = gzip.open if path.suffix == ".gz" else open
    try:
        with opener(path, "rt", encoding="utf-8") as stream:
            return json.load(stream)
    except (OSError, json.JSONDecodeError) as error:
        raise ReferenceError(f"cannot read JSON {path}: {error}") from error


def write_json(path: Path, data: Any, *, compress: bool = False) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps(data, indent=2, sort_keys=True) + "\n"
    if compress:
        with gzip.GzipFile(path, mode="wb", mtime=0) as stream:
            stream.write(text.encode("utf-8"))
    else:
        path.write_text(text, encoding="utf-8")


def platform_key() -> str:
    if sys.platform == "darwin" and platform.machine() == "arm64":
        return "darwin-arm64"
    if sys.platform.startswith("linux") and platform.machine() in ("x86_64", "AMD64"):
        return "linux-x64"
    if sys.platform.startswith("linux") and platform.machine() in ("aarch64", "arm64"):
        return "linux-arm64"
    return f"{sys.platform}-{platform.machine()}"


def load_pins(repo_root: Path, platform_override: str | None = None) -> dict[str, Any]:
    pins_path = repo_root / "corpus-pins.toml"
    if not pins_path.is_file():
        raise ReferenceError(f"missing {pins_path}")
    with pins_path.open("rb") as stream:
        data = tomllib.load(stream)
    wpt = data.get("corpus", {}).get("wpt")
    chrome = data.get("oracle", {}).get("chrome-for-testing")
    driver = data.get("oracle", {}).get("chromedriver")
    if not isinstance(wpt, dict) or not isinstance(chrome, dict) or not isinstance(driver, dict):
        raise ReferenceError("corpus-pins.toml must declare corpus.wpt, oracle.chrome-for-testing, oracle.chromedriver")
    chrome_version = str(chrome.get("version", ""))
    driver_version = str(driver.get("version", ""))
    if not chrome_version or chrome_version != driver_version:
        raise ReferenceError(
            f"chromedriver version ({driver_version!r}) does not match chrome-for-testing ({chrome_version!r})"
        )
    key = platform_override or platform_key()
    return {
        "wpt_revision": str(wpt.get("revision", "")),
        "chrome_version": chrome_version,
        "chromedriver_version": driver_version,
        "platform_key": key,
        "chrome_sha256": str(chrome.get(f"sha256-{key}", "")),
        "chromedriver_sha256": str(driver.get(f"sha256-{key}", "")),
    }


def resolve_corpora_root(repo_root: Path) -> Path:
    local = repo_root / ".corpora"
    if local.exists():
        return local
    env_dir = os.environ.get("AUX_CORPORA_DIR", "")
    if env_dir:
        return Path(env_dir)
    return local


def _normalize_subtests(entries: Any) -> dict[str, str]:
    if not isinstance(entries, list):
        return {}
    result: dict[str, str] = {}
    seen: Counter[str] = Counter()
    for entry in entries:
        if not isinstance(entry, dict):
            continue
        raw_name = str(entry.get("name", ""))
        seen[raw_name] += 1
        key = raw_name if seen[raw_name] == 1 else f"{raw_name}#{seen[raw_name]}"
        result[key] = str(entry.get("status", "")).upper()
    return result


def _report_files(source: Path) -> list[Path]:
    if source.is_file():
        return [source]
    if source.is_dir():
        files = sorted(
            path
            for path in source.rglob("*.json*")
            if path.is_file() and (path.name.endswith(".json") or path.name.endswith(".json.gz"))
        )
        if not files:
            raise ReferenceError(f"no wptreport JSON files found under {source}")
        return files
    raise ReferenceError(f"wptreport path does not exist: {source}")


def _strip_report_row(row: dict[str, Any]) -> dict[str, Any]:
    """Keep fields needed for per-subtest comparison without verbose stack traces."""
    compact: dict[str, Any] = {
        "test": str(row["test"]),
        "subsuite": str(row.get("subsuite", "") or ""),
        "status": str(row.get("status", "")).upper(),
    }
    subtests = row.get("subtests")
    if isinstance(subtests, list) and subtests:
        compact["subtests"] = [
            {"name": str(sub.get("name", "")), "status": str(sub.get("status", "")).upper()}
            for sub in subtests
            if isinstance(sub, dict)
        ]
    return compact


def merge_wptreports(source: Path) -> dict[str, Any]:
    """Load one wptreport or merge sharded wptreports into a canonical document."""
    files = _report_files(source)
    run_info: dict[str, Any] = {}
    subsuites: dict[str, Any] = {}
    merged: dict[tuple[str, str], dict[str, Any]] = {}
    for path in files:
        doc = load_json(path)
        if not isinstance(doc, dict) or not isinstance(doc.get("results"), list):
            raise ReferenceError(f"{path} is not a valid wptreport (missing 'results' list)")
        if not run_info and isinstance(doc.get("run_info"), dict):
            run_info = doc["run_info"]
        if isinstance(doc.get("subsuites"), dict):
            subsuites.update(doc["subsuites"])
        for row in doc["results"]:
            if not isinstance(row, dict) or "test" not in row:
                raise ReferenceError(f"{path} contains a result entry missing 'test'")
            key = (str(row["test"]), str(row.get("subsuite", "") or ""))
            if key in merged:
                raise ReferenceError(f"duplicate test entry {key!r} while merging {path}")
            merged[key] = _strip_report_row(row)
    results = [merged[key] for key in sorted(merged)]
    return {
        "run_info": run_info,
        "subsuites": subsuites,
        "results": results,
    }


def _index_default_subsuite(report: dict[str, Any]) -> dict[str, dict[str, Any]]:
    indexed: dict[str, dict[str, Any]] = {}
    for row in report["results"]:
        if row.get("subsuite"):
            continue
        indexed[str(row["test"])] = {
            "status": str(row.get("status", "")).upper(),
            "subtests": _normalize_subtests(row.get("subtests")),
        }
    return indexed


def compare_wptreports(run1: dict[str, Any], run2: dict[str, Any]) -> tuple[dict[str, Any], dict[str, Any]]:
    """Compare two merged wptreports per test and per subtest."""
    first = _index_default_subsuite(run1)
    second = _index_default_subsuite(run2)
    all_tests = sorted(set(first) | set(second))

    tests_compared = 0
    tests_agreed = 0
    only_in_run1 = 0
    only_in_run2 = 0
    subtests_compared = 0
    subtests_agreed = 0
    unstable_entries: list[dict[str, Any]] = []
    unstable_tests: set[str] = set()
    unstable_subtests = 0

    for test_url in all_tests:
        row1 = first.get(test_url)
        row2 = second.get(test_url)
        if row1 is None:
            only_in_run2 += 1
            unstable_tests.add(test_url)
            unstable_entries.append({"test": test_url, "subtest": None, "run1": "MISSING", "run2": row2["status"]})
            continue
        if row2 is None:
            only_in_run1 += 1
            unstable_tests.add(test_url)
            unstable_entries.append({"test": test_url, "subtest": None, "run1": row1["status"], "run2": "MISSING"})
            continue

        tests_compared += 1
        if row1["status"] == row2["status"]:
            tests_agreed += 1
        else:
            unstable_tests.add(test_url)
            unstable_entries.append({"test": test_url, "subtest": None, "run1": row1["status"], "run2": row2["status"]})

        sub1 = row1["subtests"]
        sub2 = row2["subtests"]
        for name in sorted(set(sub1) | set(sub2)):
            status1 = sub1.get(name, "MISSING")
            status2 = sub2.get(name, "MISSING")
            subtests_compared += 1
            if status1 == status2:
                subtests_agreed += 1
            else:
                unstable_tests.add(test_url)
                unstable_subtests += 1
                unstable_entries.append({"test": test_url, "subtest": name, "run1": status1, "run2": status2})

    tests_differed = tests_compared - tests_agreed
    subtests_differed = subtests_compared - subtests_agreed
    stability = {
        "schema": STABILITY_SCHEMA,
        "tests_in_run1": len(first),
        "tests_in_run2": len(second),
        "tests_compared": tests_compared,
        "tests_agreed": tests_agreed,
        "tests_differed": tests_differed,
        "test_agreement_rate": (tests_agreed / tests_compared) if tests_compared else 0.0,
        "only_in_run1": only_in_run1,
        "only_in_run2": only_in_run2,
        "subtests_compared": subtests_compared,
        "subtests_agreed": subtests_agreed,
        "subtests_differed": subtests_differed,
        "subtest_agreement_rate": (subtests_agreed / subtests_compared) if subtests_compared else 0.0,
        "unstable_tests_count": len(unstable_tests),
        "unstable_subtests_count": unstable_subtests,
    }
    unstable = {
        "schema": UNSTABLE_SCHEMA,
        "count": len(unstable_entries),
        "unstable_tests_count": len(unstable_tests),
        "entries": unstable_entries,
    }
    return stability, unstable


def _directory_for_url(test_url: str) -> str:
    stripped = test_url.lstrip("/")
    return stripped.split("/", 1)[0] if "/" in stripped else "."


def _summarize_report(report: dict[str, Any], included_dirs: list[str]) -> tuple[dict[str, Any], dict[str, Any]]:
    by_dir: dict[str, dict[str, Any]] = {
        directory: {
            "total_tests": 0,
            "passing_tests": 0,
            "statuses": Counter(),
            "subtests": Counter(),
        }
        for directory in sorted(included_dirs)
    }
    total_statuses: Counter[str] = Counter()
    total_subtests: Counter[str] = Counter()
    total_tests = 0
    total_passing_tests = 0

    for row in report["results"]:
        if row.get("subsuite"):
            continue
        directory = _directory_for_url(str(row["test"]))
        bucket = by_dir.setdefault(
            directory,
            {"total_tests": 0, "passing_tests": 0, "statuses": Counter(), "subtests": Counter()},
        )
        status = str(row.get("status", "")).upper()
        subtests = row.get("subtests") if isinstance(row.get("subtests"), list) else []
        bucket["total_tests"] += 1
        bucket["statuses"][status] += 1
        total_tests += 1
        total_statuses[status] += 1

        if subtests:
            all_pass = status in ("PASS", "OK")
            for sub in subtests:
                sub_status = str(sub.get("status", "")).upper()
                bucket["subtests"][sub_status] += 1
                total_subtests[sub_status] += 1
                if sub_status != "PASS":
                    all_pass = False
            if all_pass:
                bucket["passing_tests"] += 1
                total_passing_tests += 1
        elif status == "PASS":
            bucket["passing_tests"] += 1
            total_passing_tests += 1

    rendered_dirs = {}
    for directory, bucket in sorted(by_dir.items()):
        rendered_dirs[directory] = {
            "total_tests": bucket["total_tests"],
            "passing_tests": bucket["passing_tests"],
            "statuses": dict(sorted(bucket["statuses"].items())),
            "subtests": {
                "total": sum(bucket["subtests"].values()),
                "statuses": dict(sorted(bucket["subtests"].items())),
            },
        }
    totals = {
        "total_tests": total_tests,
        "passing_tests": total_passing_tests,
        "statuses": dict(sorted(total_statuses.items())),
        "subtests": {
            "total": sum(total_subtests.values()),
            "statuses": dict(sorted(total_subtests.items())),
        },
    }
    return totals, rendered_dirs


def _included_directories(corpus_root: Path, exclusions_path: Path, manifest_path: Path | None = None) -> tuple[list[str], list[str]]:
    exclusions = wpt_inventory.parse_exclusions(exclusions_path)
    excluded = sorted(entry["directory"] for entry in exclusions["entries"])
    excluded_set = set(excluded)
    if manifest_path is not None and manifest_path.is_file():
        manifest = load_json(manifest_path)
        standard_dirs: set[str] = set()
        for test_type, bucket in manifest.get("items", {}).items():
            if test_type == "support" or not isinstance(bucket, dict):
                continue
            for top, subtree in bucket.items():
                if isinstance(subtree, dict) and top and not str(top).startswith("."):
                    standard_dirs.add(str(top))
        return sorted(directory for directory in standard_dirs if directory not in excluded_set), excluded
    inventory = wpt_inventory.discover(corpus_root, exclusions_path, classifier="auto")
    included = sorted(
        directory
        for directory in inventory["whole_corpus"]["standard_directories"]
        if directory not in excluded_set
    )
    return included, excluded


def build_reference_bundle(
    *,
    run1_source: Path,
    run2_source: Path,
    out_dir: Path,
    repo_root: Path,
    corpus_root: Path,
    exclusions_path: Path,
    test_types: list[str],
    manifest_path: Path | None = None,
    command_note: str = "",
    platform_override: str | None = None,
    manifest_sha256: str = "",
    host_info: dict[str, Any] | None = None,
) -> dict[str, Any]:
    pins = load_pins(repo_root, platform_override=platform_override)
    run1 = merge_wptreports(run1_source)
    run2 = merge_wptreports(run2_source)
    stability, unstable = compare_wptreports(run1, run2)
    included_dirs, excluded_dirs = _included_directories(corpus_root, exclusions_path, manifest_path)
    totals, by_directory = _summarize_report(run1, included_dirs)

    out_dir.mkdir(parents=True, exist_ok=True)
    run1_path = out_dir / "run1.wptreport.json.gz"
    run2_path = out_dir / "run2.wptreport.json.gz"
    stability_path = out_dir / "stability.json"
    unstable_path = out_dir / "unstable.json"
    summary_path = out_dir / "summary.json"

    write_json(run1_path, run1, compress=True)
    write_json(run2_path, run2, compress=True)
    write_json(stability_path, stability)
    write_json(unstable_path, unstable)

    lock_path = repo_root / "tools" / "conformance" / "wpt-runner-requirements.lock"
    computed_manifest_sha = manifest_sha256 or (
        sha256_file(manifest_path) if manifest_path is not None and manifest_path.is_file() else ""
    )
    summary: dict[str, Any] = {
        "schema": SUMMARY_SCHEMA,
        "wpt_revision": pins["wpt_revision"],
        "chrome_version": pins["chrome_version"],
        "chromedriver_version": pins["chromedriver_version"],
        "platform": pins["platform_key"],
        "chrome_sha256": pins["chrome_sha256"],
        "chromedriver_sha256": pins["chromedriver_sha256"],
        "wpt_requirements_lock_sha256": sha256_file(lock_path) if lock_path.is_file() else "",
        "manifest_sha256": computed_manifest_sha,
        "test_types": sorted(test_types),
        "excluded_directories": excluded_dirs,
        "included_directories_count": len(included_dirs),
        "command": command_note,
        "totals": totals,
        "by_directory": by_directory,
        "artifacts": {
            "run1_report": {"path": run1_path.name, "sha256": sha256_file(run1_path)},
            "run2_report": {"path": run2_path.name, "sha256": sha256_file(run2_path)},
            "stability": {"path": stability_path.name, "sha256": sha256_file(stability_path)},
            "unstable": {"path": unstable_path.name, "sha256": sha256_file(unstable_path)},
        },
    }
    if host_info is not None:
        summary["host"] = host_info
    write_json(summary_path, summary)
    return summary


def check_reference_bundle(
    *,
    evidence_dir: Path,
    repo_root: Path,
    corpus_root: Path | None,
    exclusions_path: Path,
    manifest_path: Path | None = None,
) -> dict[str, Any]:
    summary_path = evidence_dir / "summary.json"
    if not summary_path.is_file():
        raise ReferenceError(f"missing {summary_path}")
    summary = load_json(summary_path)
    if summary.get("schema") != SUMMARY_SCHEMA:
        raise ReferenceError(f"unexpected summary schema: {summary.get('schema')!r}")
    recorded_platform = str(summary.get("platform", ""))
    pins = load_pins(repo_root, platform_override=recorded_platform or None)
    for field in ("wpt_revision", "chrome_version", "chromedriver_version"):
        if summary.get(field) != pins[field]:
            raise ReferenceError(f"{field} mismatch: summary={summary.get(field)!r} pin={pins[field]!r}")
    for field in ("chrome_sha256", "chromedriver_sha256"):
        if pins[field] and summary.get(field) != pins[field]:
            raise ReferenceError(f"{field} mismatch ({recorded_platform}): summary={summary.get(field)!r} pin={pins[field]!r}")
    lock_path = repo_root / "tools" / "conformance" / "wpt-runner-requirements.lock"
    if lock_path.is_file():
        expected_lock = sha256_file(lock_path)
        if summary.get("wpt_requirements_lock_sha256") != expected_lock:
            raise ReferenceError(
                f"wpt_requirements_lock_sha256 mismatch: "
                f"summary={summary.get('wpt_requirements_lock_sha256')!r} lock={expected_lock!r}"
            )

    artifacts = summary.get("artifacts")
    if not isinstance(artifacts, dict):
        raise ReferenceError("summary.json missing 'artifacts'")
    for key in ("run1_report", "run2_report", "stability", "unstable"):
        entry = artifacts.get(key)
        if not isinstance(entry, dict) or "path" not in entry or "sha256" not in entry:
            raise ReferenceError(f"summary.json missing artifact record for {key}")
        artifact_path = evidence_dir / str(entry["path"])
        if not artifact_path.is_file():
            raise ReferenceError(f"missing artifact {artifact_path}")
        actual_sha = sha256_file(artifact_path)
        if actual_sha != entry["sha256"]:
            raise ReferenceError(f"SHA-256 mismatch for {artifact_path}: {actual_sha} != {entry['sha256']}")

    run1 = load_json(evidence_dir / str(artifacts["run1_report"]["path"]))
    run2 = load_json(evidence_dir / str(artifacts["run2_report"]["path"]))
    expected_stability, expected_unstable = compare_wptreports(run1, run2)
    stored_stability = load_json(evidence_dir / str(artifacts["stability"]["path"]))
    stored_unstable = load_json(evidence_dir / str(artifacts["unstable"]["path"]))
    if stored_stability != expected_stability:
        raise ReferenceError("stability.json does not match recomputed comparison of run1 and run2")
    if stored_unstable != expected_unstable:
        raise ReferenceError("unstable.json does not match recomputed comparison of run1 and run2")

    by_directory = summary.get("by_directory")
    if not isinstance(by_directory, dict):
        raise ReferenceError("summary.json missing 'by_directory'")
    if corpus_root is not None and corpus_root.is_dir():
        included_dirs, _ = _included_directories(corpus_root, exclusions_path, manifest_path)
        missing_dirs = sorted(set(included_dirs) - set(by_directory))
        if missing_dirs:
            raise ReferenceError(f"missing Chrome counts for included directories: {', '.join(missing_dirs[:10])}")
        expected_totals, expected_by_dir = _summarize_report(run1, included_dirs)
        if summary.get("totals") != expected_totals:
            raise ReferenceError("summary.json totals do not match run1 report")
        if by_directory != expected_by_dir:
            raise ReferenceError("summary.json by_directory does not match run1 report")
    else:
        expected_totals, expected_by_dir = _summarize_report(run1, list(by_directory))
        if summary.get("totals") != expected_totals or by_directory != expected_by_dir:
            raise ReferenceError("summary.json counts do not match run1 report")

    return {
        "directories": len(by_directory),
        "total_tests": summary["totals"]["total_tests"],
        "passing_tests": summary["totals"]["passing_tests"],
        "subtests": summary["totals"]["subtests"]["total"],
        "test_agreement_rate": stored_stability["test_agreement_rate"],
        "subtest_agreement_rate": stored_stability["subtest_agreement_rate"],
        "unstable_entries": stored_unstable["count"],
    }


def _find_chrome(corpora_root: Path, version: str) -> Path:
    base = corpora_root / "oracles" / "chrome-for-testing" / version
    if sys.platform == "darwin":
        return base / "chrome-mac-arm64" / "Google Chrome for Testing.app" / "Contents" / "MacOS" / "Google Chrome for Testing"
    return base / "chrome-linux64" / "chrome"


def _find_chromedriver(corpora_root: Path, version: str) -> Path:
    base = corpora_root / "oracles" / "chromedriver" / version
    for rel in (
        "chromedriver-mac-arm64/chromedriver",
        "chromedriver-linux64/chromedriver",
        "chromedriver-linux-arm64/chromedriver",
    ):
        candidate = base / rel
        if candidate.is_file():
            return candidate
    raise ReferenceError(f"chromedriver {version} not provisioned under {base}")


def run_chrome_wpt(
    *,
    repo_root: Path,
    corpus_root: Path,
    out_report: Path,
    manifest_path: Path,
    python_bin: Path,
    venv_dir: Path,
    processes: int,
    test_types: list[str],
    targets: list[str],
    channel: str = "stable",
    this_chunk: int | None = None,
    total_chunks: int | None = None,
    chunk_type: str = "hash",
    timeout_multiplier: int = 1,
) -> None:
    pins = load_pins(repo_root)
    corpora_root = corpus_root.parent
    chrome = _find_chrome(corpora_root, pins["chrome_version"])
    driver = _find_chromedriver(corpora_root, pins["chromedriver_version"])
    if not chrome.is_file():
        raise ReferenceError(f"Chrome binary missing: {chrome}")
    out_report.parent.mkdir(parents=True, exist_ok=True)
    command = [
        str(python_bin),
        "-B",
        str(corpus_root / "wpt"),
        "--venv",
        str(venv_dir),
        "--skip-venv-setup",
        "run",
        "chrome",
        *targets,
        "--channel",
        channel,
        "--headless",
        "--yes",
        "--no-manifest-update",
        "--manifest",
        str(manifest_path),
        "--binary",
        str(chrome),
        "--webdriver-binary",
        str(driver),
        "--processes",
        str(processes),
        "--no-pause-after-test",
        "--no-restart-on-unexpected",
        "--timeout-multiplier",
        str(timeout_multiplier),
    ]
    if this_chunk is not None and total_chunks is not None:
        command.extend(["--this-chunk", str(this_chunk), "--total-chunks", str(total_chunks), "--chunk-type", chunk_type])
    if test_types:
        command.append("--test-types")
        command.extend(test_types)
    command.extend(["--log-wptreport", str(out_report)])
    result = subprocess.run(command, cwd=str(corpus_root), check=False)
    # wpt run exits non-zero when tests fail unexpectedly; the report file is the artifact.
    if not out_report.is_file():
        raise ReferenceError(f"wpt run chrome produced no report (exit {result.returncode})")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Verify evidence/conformance/chrome against pins and reports")
    parser.add_argument("--repo-root", default=str(REPO_ROOT))
    parser.add_argument("--corpus-root", default="")
    parser.add_argument("--exclusions", default="wpt-exclusions.toml")
    parser.add_argument("--evidence-dir", default="evidence/conformance/chrome")
    parser.add_argument("--manifest", default="")

    sub = parser.add_subparsers(dest="command")

    cmp_parser = sub.add_parser("compare", help="Compare two wptreport files per test and subtest")
    cmp_parser.add_argument("--run1", required=True)
    cmp_parser.add_argument("--run2", required=True)
    cmp_parser.add_argument("--out-stability", required=True)
    cmp_parser.add_argument("--out-unstable", required=True)

    build_parser = sub.add_parser("build", help="Merge two runs into evidence/conformance/chrome")
    build_parser.add_argument("--run1", required=True)
    build_parser.add_argument("--run2", required=True)
    build_parser.add_argument("--out-dir", default="evidence/conformance/chrome")
    build_parser.add_argument("--manifest", default="")
    build_parser.add_argument("--test-types", nargs="*", default=list(DEFAULT_TEST_TYPES))
    build_parser.add_argument("--command-note", default="")
    build_parser.add_argument("--platform", default="")
    build_parser.add_argument("--manifest-sha256", default="")
    build_parser.add_argument("--host-json", default="")

    run_parser = sub.add_parser("run", help="Run upstream wpt run chrome with pinned binaries")
    run_parser.add_argument("--out-report", required=True)
    run_parser.add_argument("--manifest", required=True)
    run_parser.add_argument("--venv", default="")
    run_parser.add_argument("--python", default="")
    run_parser.add_argument("--channel", default="stable")
    run_parser.add_argument("--processes", type=int, default=4)
    run_parser.add_argument("--test-types", nargs="*", default=list(DEFAULT_TEST_TYPES))
    run_parser.add_argument("--this-chunk", type=int, default=None)
    run_parser.add_argument("--total-chunks", type=int, default=None)
    run_parser.add_argument("--chunk-type", default="hash")
    run_parser.add_argument("--timeout-multiplier", type=int, default=1)
    run_parser.add_argument("targets", nargs="*")

    args = parser.parse_args(argv)
    repo_root = Path(args.repo_root).resolve()
    corpora_root = resolve_corpora_root(repo_root)
    corpus_root = Path(args.corpus_root).resolve() if args.corpus_root else (corpora_root / "wpt")
    exclusions_path = Path(args.exclusions)
    if not exclusions_path.is_absolute():
        exclusions_path = repo_root / exclusions_path

    try:
        manifest_opt = Path(args.manifest).resolve() if args.manifest else None
        if args.check:
            evidence_dir = Path(args.evidence_dir)
            if not evidence_dir.is_absolute():
                evidence_dir = repo_root / evidence_dir
            default_manifest = corpora_root / "tools" / "MANIFEST.json"
            fallback_manifest = (
                default_manifest if (not args.corpus_root and default_manifest.is_file()) else None
            )
            stats = check_reference_bundle(
                evidence_dir=evidence_dir,
                repo_root=repo_root,
                corpus_root=corpus_root if corpus_root.is_dir() else None,
                exclusions_path=exclusions_path,
                manifest_path=manifest_opt or fallback_manifest,
            )
            print(
                f"wpt-reference check OK: {stats['directories']} directories, "
                f"{stats['total_tests']} tests ({stats['passing_tests']} passing), "
                f"{stats['subtests']} subtests, "
                f"test_agreement={stats['test_agreement_rate']:.4f}, "
                f"subtest_agreement={stats['subtest_agreement_rate']:.4f}, "
                f"unstable={stats['unstable_entries']}"
            )
            return 0
        if args.command == "compare":
            run1 = merge_wptreports(Path(args.run1))
            run2 = merge_wptreports(Path(args.run2))
            stability, unstable = compare_wptreports(run1, run2)
            write_json(Path(args.out_stability), stability)
            write_json(Path(args.out_unstable), unstable)
            print(
                f"wpt-reference compare: tests={stability['tests_agreed']}/{stability['tests_compared']}, "
                f"subtests={stability['subtests_agreed']}/{stability['subtests_compared']}, "
                f"unstable={unstable['count']}"
            )
            return 0
        if args.command == "build":
            out_dir = Path(args.out_dir)
            if not out_dir.is_absolute():
                out_dir = repo_root / out_dir
            host_info = load_json(Path(args.host_json)) if args.host_json else None
            summary = build_reference_bundle(
                run1_source=Path(args.run1),
                run2_source=Path(args.run2),
                out_dir=out_dir,
                repo_root=repo_root,
                corpus_root=corpus_root,
                exclusions_path=exclusions_path,
                test_types=list(args.test_types),
                manifest_path=manifest_opt,
                command_note=args.command_note,
                platform_override=args.platform or None,
                manifest_sha256=args.manifest_sha256,
                host_info=host_info,
            )
            print(
                f"wpt-reference build: {summary['included_directories_count']} included dirs, "
                f"{summary['totals']['total_tests']} tests, "
                f"{summary['totals']['subtests']['total']} subtests -> {out_dir}"
            )
            return 0
        if args.command == "run":
            venv_dir = Path(args.venv) if args.venv else (corpora_root / "tools" / "wpt-venv")
            py_bin = Path(args.python) if args.python else (venv_dir / "bin" / "python")
            if not py_bin.is_file():
                raise ReferenceError(f"WPT Python venv missing: {py_bin}")
            run_chrome_wpt(
                repo_root=repo_root,
                corpus_root=corpus_root,
                out_report=Path(args.out_report),
                manifest_path=Path(args.manifest),
                python_bin=py_bin,
                venv_dir=venv_dir,
                processes=max(1, args.processes),
                test_types=list(args.test_types),
                targets=list(args.targets),
                channel=args.channel,
                this_chunk=args.this_chunk,
                total_chunks=args.total_chunks,
                chunk_type=args.chunk_type,
                timeout_multiplier=max(1, args.timeout_multiplier),
            )
            return 0
        parser.error("specify --check or a subcommand (compare, build, run)")
    except (ReferenceError, wpt_inventory.InventoryError, OSError, ValueError) as error:
        print(f"wpt-reference: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
