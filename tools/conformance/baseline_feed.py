#!/usr/bin/env python3
"""Compute Interop and Baseline (row D2) conformance scores from pinned feeds and receipts.

Spec: Aux Engine SPEC §1 (Interop and Baseline 100% gate) and §24 (pinned corpora).

Reads:
- `corpus-pins.toml` (`corpus.wpt`, `corpus.web-features`, `corpus.interop`)
- `web-features/features/*.yml` + `*.yml.dist` (Baseline statuses and redirects)
- `interop/web-features.json` (Interop year focus areas -> WebDX feature IDs)
- `wpt/**/WEB_FEATURES.yml` (WPT test patterns -> WebDX feature IDs)
- Optional Chrome (`TRUTH-30`) and Aux (`TRUTH-05`) WPT receipts; missing receipts
  produce explicit `null` scores instead of zeros or placeholders.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import json
import os
import re
import subprocess
import sys
import tomllib
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import wpt_inventory  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
FEED_SCHEMA = "aux-engine/conformance/interop-baseline-feed/1"
DEFAULT_CHROME_REPORT = Path("evidence/conformance/chrome/run1.wptreport.json.gz")
DEFAULT_AUX_RECEIPT_GLOB = "evidence/conformance/wpt-full-suite-*.receipt.json"
RECEIPT_V2_SCHEMA = "aux-engine/receipt/2"
REQUIRED_CORPORA = ("wpt", "web-features", "interop")
HEX40_RE = re.compile(r"^[0-9a-f]{40}$")
ANCHOR_RE = re.compile(r"^&([A-Za-z0-9_-]+)\s+(.*)$")
# Manifest-typed result IDs such as "testharness:/dom/nodes/x.html".
TYPE_PREFIX_RE = re.compile(r"^[a-z][a-z0-9_-]*:(?=/)")


class FeedError(Exception):
    """Invalid pin, revision mismatch, malformed feed, or failed check."""


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def _load_json(path: Path) -> Any:
    opener = gzip.open if path.suffix == ".gz" else open
    try:
        with opener(path, "rt", encoding="utf-8") as stream:
            return json.load(stream)
    except (OSError, json.JSONDecodeError) as error:
        raise FeedError(f"cannot read JSON {path}: {error}") from error


def _strip_comment(line: str) -> str:
    quote: str | None = None
    escaped = False
    for index, ch in enumerate(line):
        if escaped:
            escaped = False
            continue
        if quote is not None:
            if ch == "\\" and quote == '"':
                escaped = True
            elif ch == quote:
                quote = None
            continue
        if ch in ('"', "'"):
            quote = ch
        elif ch == "#":
            return line[:index].rstrip()
    return line.rstrip()


def _unquote(token: str) -> str:
    value = token.strip()
    if len(value) >= 2 and value[0] == value[-1] and value[0] in ('"', "'"):
        inner = value[1:-1]
        if value[0] == '"':
            return inner.replace('\\"', '"').replace("\\\\", "\\")
        return inner.replace("''", "'")
    return value


def _split_key_value(entry: str) -> tuple[str, str] | None:
    quote: str | None = None
    escaped = False
    for index, ch in enumerate(entry):
        if escaped:
            escaped = False
            continue
        if quote is not None:
            if ch == "\\" and quote == '"':
                escaped = True
            elif ch == quote:
                quote = None
            continue
        if ch in ('"', "'"):
            quote = ch
        elif ch == ":":
            return entry[:index].strip(), entry[index + 1 :].strip()
    return None


def _parse_inline_list(raw: str, source_label: str, line_no: int) -> list[str]:
    text = raw.strip()
    if not (text.startswith("[") and text.endswith("]")):
        raise FeedError(f"{source_label}:{line_no}: expected inline list '[...]', got {raw!r}")
    body = text[1:-1].strip()
    if not body:
        return []
    items: list[str] = []
    start = 0
    quote: str | None = None
    escaped = False
    for index, ch in enumerate(body):
        if escaped:
            escaped = False
            continue
        if quote is not None:
            if ch == "\\" and quote == '"':
                escaped = True
            elif ch == quote:
                quote = None
            continue
        if ch in ('"', "'"):
            quote = ch
        elif ch == ",":
            item = _unquote(body[start:index])
            if not item:
                raise FeedError(f"{source_label}:{line_no}: empty feature ID in {raw!r}")
            items.append(item)
            start = index + 1
    tail = _unquote(body[start:])
    if tail:
        items.append(tail)
    elif body.endswith(","):
        raise FeedError(f"{source_label}:{line_no}: trailing empty item in {raw!r}")
    return items


def parse_web_features_yml(text: str, source_label: str) -> list[tuple[str, list[str]]]:
    """Parse WPT `WEB_FEATURES.yml` rules without external YAML dependencies."""
    rules: list[tuple[str, list[str]]] = []
    anchors: dict[str, list[str]] = {}
    saw_rules = False
    pending_pattern: str | None = None
    pending_anchor: str | None = None
    pending_list = ""
    pending_line = 0

    for line_no, raw_line in enumerate(text.splitlines(), 1):
        line = _strip_comment(raw_line).strip()
        if not line:
            continue
        if pending_pattern is not None:
            pending_list = f"{pending_list} {line}".strip()
            if "]" in line:
                features = _parse_inline_list(pending_list, source_label, pending_line)
                if pending_anchor is not None:
                    anchors[pending_anchor] = list(features)
                rules.append((pending_pattern, features))
                pending_pattern = None
                pending_anchor = None
                pending_list = ""
            continue
        if line == "rules:":
            saw_rules = True
            continue
        if not saw_rules or not line.startswith("- "):
            raise FeedError(f"{source_label}:{line_no}: unsupported WEB_FEATURES.yml line: {line!r}")
        pair = _split_key_value(line[2:])
        if pair is None:
            raise FeedError(f"{source_label}:{line_no}: missing ':' in rule: {line!r}")
        pattern = _unquote(pair[0])
        value = pair[1]
        if not pattern:
            raise FeedError(f"{source_label}:{line_no}: empty pattern in rule")
        if value.startswith("*"):
            alias = value[1:].strip()
            if alias not in anchors:
                raise FeedError(f"{source_label}:{line_no}: unknown YAML alias '*{alias}'")
            rules.append((pattern, list(anchors[alias])))
            continue
        anchor_name: str | None = None
        anchor_match = ANCHOR_RE.match(value)
        if anchor_match:
            anchor_name = anchor_match.group(1)
            value = anchor_match.group(2).strip()
        if value.startswith("[") and not value.endswith("]"):
            pending_pattern = pattern
            pending_anchor = anchor_name
            pending_list = value
            pending_line = line_no
            continue
        features = _parse_inline_list(value, source_label, line_no)
        if anchor_name is not None:
            anchors[anchor_name] = list(features)
        rules.append((pattern, features))

    if pending_pattern is not None:
        raise FeedError(f"{source_label}:{pending_line}: unterminated inline feature list")
    if not saw_rules:
        raise FeedError(f"{source_label}: missing top-level 'rules:' section")
    return rules


def compile_wpt_glob(pattern: str) -> re.Pattern[str]:
    """Compile a WPT `WEB_FEATURES.yml` glob where `*` stays within one path segment."""
    out = ["^"]
    index = 0
    length = len(pattern)
    while index < length:
        if pattern.startswith("**/", index):
            out.append("(?:.*/)?")
            index += 3
        elif pattern.startswith("**", index):
            out.append(".*")
            index += 2
        elif pattern[index] == "*":
            out.append("[^/]*")
            index += 1
        elif pattern[index] == "?":
            out.append("[^/]")
            index += 1
        else:
            out.append(re.escape(pattern[index]))
            index += 1
    out.append("$")
    return re.compile("".join(out))


def load_pins(repo_root: Path) -> dict[str, dict[str, str]]:
    """Read and validate pinned corpus entries required for D2."""
    pins_path = repo_root / "corpus-pins.toml"
    if not pins_path.is_file():
        raise FeedError(f"missing {pins_path}")
    with pins_path.open("rb") as stream:
        data = tomllib.load(stream)
    corpora = data.get("corpus")
    if not isinstance(corpora, dict):
        raise FeedError("corpus-pins.toml missing [corpus.*] entries")
    pins: dict[str, dict[str, str]] = {}
    for name in REQUIRED_CORPORA:
        entry = corpora.get(name)
        if not isinstance(entry, dict):
            raise FeedError(f"corpus-pins.toml missing [corpus.{name}]")
        url = str(entry.get("url", "")).strip()
        revision = str(entry.get("revision", "")).strip()
        if not url or not HEX40_RE.match(revision):
            raise FeedError(f"corpus.{name} must specify url and 40-hex revision")
        pins[name] = {"url": url, "revision": revision}
    return pins


def verify_corpus_pin(name: str, corpus_dir: Path, expected_rev: str) -> None:
    if not corpus_dir.is_dir():
        raise FeedError(f"missing pinned corpus '{name}' at {corpus_dir}")
    if not (corpus_dir / ".git").exists():
        return
    proc = subprocess.run(
        ["git", "-C", str(corpus_dir), "rev-parse", "HEAD"],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise FeedError(f"cannot read git HEAD for corpus '{name}' at {corpus_dir}: {proc.stderr.strip()}")
    actual = proc.stdout.strip()
    if actual != expected_rev:
        raise FeedError(f"corpus '{name}' HEAD {actual} does not match pinned revision {expected_rev}")


def resolve_corpora_root(repo_root: Path) -> Path:
    local = repo_root / ".corpora"
    if local.exists():
        return local
    env_dir = os.environ.get("AUX_CORPORA_DIR", "")
    if env_dir:
        return Path(env_dir)
    return local


def _parse_feature_source_redirect(text: str) -> tuple[str | None, list[str]]:
    kind: str | None = None
    targets: list[str] = []
    in_targets = False
    for raw_line in text.splitlines():
        line = _strip_comment(raw_line)
        if not line.strip():
            continue
        if in_targets:
            if not line.startswith(" "):
                in_targets = False
            else:
                stripped = line.strip()
                if stripped.startswith("- "):
                    targets.append(_unquote(stripped[2:]))
                continue
        if line.startswith("kind:"):
            kind = _unquote(line.split(":", 1)[1])
        elif line.startswith("redirect_target:"):
            target = _unquote(line.split(":", 1)[1])
            if target:
                targets.append(target)
        elif line.startswith("redirect_targets:"):
            rest = line.split(":", 1)[1].strip()
            if rest.startswith("[") and rest.endswith("]"):
                targets.extend(_parse_inline_list(rest, "feature.yml", 1))
            else:
                in_targets = True
    return kind, targets


def _parse_dist_status(text: str) -> tuple[str | None, str | None, str | None]:
    baseline: str | None = None
    low_date: str | None = None
    high_date: str | None = None
    in_status = False
    for raw_line in text.splitlines():
        line = _strip_comment(raw_line)
        if not line.strip():
            continue
        if line == "status:":
            in_status = True
            continue
        if in_status:
            if not line.startswith(" "):
                break
            stripped = line.strip()
            if stripped.startswith("baseline:"):
                raw = _unquote(stripped.split(":", 1)[1])
                baseline = raw if raw in ("high", "low", "false") else None
            elif stripped.startswith("baseline_low_date:"):
                low_date = _unquote(stripped.split(":", 1)[1])
            elif stripped.startswith("baseline_high_date:"):
                high_date = _unquote(stripped.split(":", 1)[1])
    return baseline, low_date, high_date


def load_web_features(wf_root: Path) -> tuple[dict[str, dict[str, Any]], dict[str, list[str]]]:
    """Load active WebDX features and moved/split redirects from `web-features/features/`."""
    features_dir = wf_root / "features"
    if not features_dir.is_dir():
        raise FeedError(f"missing web-features features directory: {features_dir}")
    active: dict[str, dict[str, Any]] = {}
    redirects: dict[str, list[str]] = {}
    for src_path in sorted(features_dir.glob("*.yml")):
        fid = src_path.stem
        kind, targets = _parse_feature_source_redirect(src_path.read_text(encoding="utf-8"))
        if kind in ("moved", "split"):
            redirects[fid] = targets
            continue
        dist_path = features_dir / f"{fid}.yml.dist"
        baseline: str | None = None
        low_date: str | None = None
        high_date: str | None = None
        if dist_path.is_file():
            baseline, low_date, high_date = _parse_dist_status(dist_path.read_text(encoding="utf-8"))
        active[fid] = {
            "baseline": baseline,
            "baseline_low_date": low_date,
            "baseline_high_date": high_date,
        }
    return active, redirects


def resolve_feature_id(
    fid: str,
    active: dict[str, dict[str, Any]],
    redirects: dict[str, list[str]],
    seen: frozenset[str] = frozenset(),
) -> list[str]:
    if fid in seen:
        raise FeedError(f"cycle detected in web-features redirects at '{fid}'")
    if fid in active:
        return [fid]
    if fid not in redirects:
        return []
    resolved: list[str] = []
    next_seen = seen | {fid}
    for target in redirects[fid]:
        resolved.extend(resolve_feature_id(target, active, redirects, next_seen))
    return sorted(set(resolved))


def load_interop_areas(interop_root: Path) -> dict[str, dict[str, list[str]]]:
    path = interop_root / "web-features.json"
    data = _load_json(path)
    if not isinstance(data, dict) or not data:
        raise FeedError(f"{path} must be a non-empty JSON object of years")
    years: dict[str, dict[str, list[str]]] = {}
    for year, areas in sorted(data.items()):
        if not isinstance(areas, dict):
            raise FeedError(f"{path}: year '{year}' must map to an object of focus areas")
        parsed_areas: dict[str, list[str]] = {}
        for area, fids in sorted(areas.items()):
            if not isinstance(fids, list) or not all(isinstance(item, str) for item in fids):
                raise FeedError(f"{path}: {year}/{area} must be a list of feature ID strings")
            parsed_areas[area] = list(fids)
        years[str(year)] = parsed_areas
    return years


def map_wpt_features(
    wpt_root: Path,
    exclusions_path: Path,
    active: dict[str, dict[str, Any]],
    redirects: dict[str, list[str]],
) -> tuple[dict[str, list[str]], list[str], int, int]:
    """Map active WebDX feature IDs to included WPT test source paths."""
    exclusions = wpt_inventory.parse_exclusions(exclusions_path)
    excluded_dirs = {entry["directory"] for entry in exclusions["entries"]}

    rules_by_dir: dict[str, list[tuple[re.Pattern[str], list[str]]]] = {}
    for dirpath, dirnames, filenames in os.walk(wpt_root):
        rel_dir = os.path.relpath(dirpath, wpt_root).replace(os.sep, "/")
        if rel_dir == ".":
            dirnames[:] = sorted(
                name
                for name in dirnames
                if name != ".git" and not name.startswith(".") and name not in excluded_dirs
            )
            rel_dir = ""
        else:
            dirnames[:] = sorted(name for name in dirnames if name != ".git" and not name.startswith("."))
        if "WEB_FEATURES.yml" not in filenames:
            continue
        yml_path = Path(dirpath) / "WEB_FEATURES.yml"
        label = str(yml_path.relative_to(wpt_root))
        parsed = parse_web_features_yml(yml_path.read_text(encoding="utf-8"), label)
        rules_by_dir[rel_dir] = [(compile_wpt_glob(pat), fids) for pat, fids in parsed]

    feature_to_tests: dict[str, set[str]] = {fid: set() for fid in active}
    unknown_wpt: set[str] = set()
    included_total = 0

    for rel_path in wpt_inventory._candidate_paths(wpt_root):  # noqa: SLF001
        top_dir = rel_path.split("/", 1)[0]
        if top_dir in excluded_dirs or wpt_inventory._name_is_reference(rel_path):  # noqa: SLF001
            continue
        included_total += 1
        matched_ids: list[str] | None = None
        cursor = os.path.dirname(rel_path)
        while True:
            rules = rules_by_dir.get(cursor)
            if rules is not None:
                rel_to_dir = rel_path if not cursor else rel_path[len(cursor) + 1 :]
                for regex, fids in rules:
                    if regex.match(rel_to_dir):
                        matched_ids = fids
                        break
                if matched_ids is not None:
                    break
            if not cursor:
                break
            cursor = os.path.dirname(cursor)
        if not matched_ids:
            continue
        for raw_fid in matched_ids:
            resolved = resolve_feature_id(raw_fid, active, redirects)
            if not resolved:
                unknown_wpt.add(raw_fid)
            else:
                for fid in resolved:
                    feature_to_tests[fid].add(rel_path)

    return (
        {fid: sorted(paths) for fid, paths in feature_to_tests.items()},
        sorted(unknown_wpt),
        len(rules_by_dir),
        included_total,
    )


def canonical_wpt_source(test_url: str, known_sources: set[str]) -> str:
    """Resolve a WPT report URL (including `.any.html` variants) back to its source path."""
    cleaned = test_url.split("#", 1)[0].split("?", 1)[0].lstrip("/")
    if cleaned in known_sources:
        return cleaned
    if ".any." in cleaned:
        candidate = cleaned.split(".any.", 1)[0] + ".any.js"
        if candidate in known_sources:
            return candidate
    for rendered_ext, source_ext in (
        (".window.html", ".window.js"),
        (".worker.html", ".worker.js"),
    ):
        if cleaned.endswith(rendered_ext):
            candidate = cleaned[: -len(rendered_ext)] + source_ext
            if candidate in known_sources:
                return candidate
    return cleaned


def _row_passed_wptreport(row: dict[str, Any]) -> bool:
    status = str(row.get("status", "")).upper()
    subtests = row.get("subtests") if isinstance(row.get("subtests"), list) else []
    if subtests:
        return status in ("PASS", "OK") and all(
            isinstance(sub, dict) and str(sub.get("status", "")).upper() == "PASS" for sub in subtests
        )
    return status == "PASS"


def load_report_outcomes(path: Path, known_sources: set[str]) -> dict[str, Any]:
    """Load Chrome wptreport or Aux wpt-full-suite/wpt-item-results receipt outcomes."""
    doc = _load_json(path)
    if not isinstance(doc, dict):
        raise FeedError(f"{path}: report root must be a JSON object")
    by_source: dict[str, dict[str, bool]] = {}
    wpt_revision: str | None = None

    if isinstance(doc.get("results"), list) and "run" not in doc:
        run_info = doc.get("run_info")
        if isinstance(run_info, dict) and run_info.get("revision"):
            wpt_revision = str(run_info["revision"])
        for row in doc["results"]:
            if not isinstance(row, dict) or row.get("subsuite"):
                continue
            raw_test = row.get("test")
            if raw_test is not None:
                url = str(raw_test)
                source = canonical_wpt_source(url, known_sources)
                by_source.setdefault(source, {})[url] = _row_passed_wptreport(row)
                continue
            raw_id = row.get("id") or row.get("source")
            if raw_id is None:
                raise FeedError(f"{path}: result row missing 'test'/'id'/'source'")
            key = str(raw_id)
            source = canonical_wpt_source(key, known_sources)
            passed = str(row.get("status", "")).lower() == "pass"
            by_source.setdefault(source, {})[key] = passed
    elif isinstance(doc.get("run"), dict) and isinstance(doc["run"].get("results"), list):
        corpus = doc.get("corpus")
        if isinstance(corpus, dict) and corpus.get("revision"):
            wpt_revision = str(corpus["revision"])
        for row in doc["run"]["results"]:
            if not isinstance(row, dict):
                raise FeedError(f"{path}: invalid row in run.results")
            raw_source = row.get("source")
            raw_id = row.get("id") or row.get("test")
            if raw_id is None and raw_source is None:
                raise FeedError(f"{path}: run.results row missing 'id'/'source'/'test'")
            # The variant key is the run item ID (one row per rendered variant,
            # e.g. `testharness:/a/b.any.html` and `.any.worker.html`); the
            # grouping key is the manifest source path the run itself recorded.
            key = TYPE_PREFIX_RE.sub("", str(raw_id if raw_id is not None else raw_source)).lstrip("/")
            source = str(raw_source) if raw_source is not None else canonical_wpt_source(key, known_sources)
            passed = str(row.get("status", "")).lower() == "pass"
            by_source.setdefault(source, {})[key] = passed
    else:
        raise FeedError(f"{path}: unsupported report format (expected wptreport or wpt-full-suite/1)")

    if known_sources and by_source and not (known_sources & by_source.keys()):
        raise FeedError(
            f"{path}: no result row matches any mapped WPT source path; "
            "the report's URL-key scheme does not line up with the WPT corpus, "
            "and scoring it would misreport missing data as 0"
        )

    return {
        "path": str(path),
        "sha256": _sha256_file(path),
        "wpt_revision": wpt_revision,
        "by_source": by_source,
    }


def _score_bucket(
    feature_ids: list[str],
    feature_to_tests: dict[str, list[str]],
    report: dict[str, Any] | None,
) -> tuple[dict[str, Any] | None, int | None]:
    if report is None:
        return None, None
    by_source: dict[str, dict[str, bool]] = report["by_source"]
    seen_sources = sorted({src for fid in feature_ids for src in feature_to_tests.get(fid, ())})
    total = 0
    passed = 0
    for src in seen_sources:
        outcomes = by_source.get(src)
        if not outcomes:
            total += 1
            continue
        for ok in outcomes.values():
            total += 1
            if ok:
                passed += 1
    passing_features = 0
    for fid in feature_ids:
        tests = feature_to_tests.get(fid, [])
        if tests and all(by_source.get(src) and all(by_source[src].values()) for src in tests):
            passing_features += 1
    rate = round(passed / total, 6) if total else None
    return {"passed": passed, "total": total, "rate": rate}, passing_features


def _summarize_feature_set(
    feature_ids: list[str],
    feature_to_tests: dict[str, list[str]],
    chrome_report: dict[str, Any] | None,
    aux_report: dict[str, Any] | None,
) -> dict[str, Any]:
    ordered = sorted(set(feature_ids))
    unmapped = [fid for fid in ordered if not feature_to_tests.get(fid)]
    all_tests = sorted({src for fid in ordered for src in feature_to_tests.get(fid, ())})
    chrome_score, chrome_100 = _score_bucket(ordered, feature_to_tests, chrome_report)
    aux_score, aux_100 = _score_bucket(ordered, feature_to_tests, aux_report)
    return {
        "features_total": len(ordered),
        "features_mapped": len(ordered) - len(unmapped),
        "features_unmapped": len(unmapped),
        "unmapped_features": unmapped,
        "tests_total": len(all_tests),
        "chrome": chrome_score,
        "chrome_features_passing_100": chrome_100,
        "aux": aux_score,
        "aux_features_passing_100": aux_100,
    }


def _resolve_receipt_path(repo_root: Path, explicit: Path | None, default_rel: Path) -> Path | None:
    if explicit is not None:
        if not explicit.is_file():
            raise FeedError(f"receipt file does not exist: {explicit}")
        return explicit
    candidate = repo_root / default_rel
    return candidate if candidate.is_file() else None


def deref_receipt_v2(path: Path) -> Path:
    """Resolve an `aux-engine/receipt/2` receipt to its raw-samples report.

    A non-receipt report is returned unchanged. A receipt whose raw samples
    are missing or do not match the recorded SHA-256 is an error: missing or
    unreadable data must never be scored as 0.
    """
    doc = _load_json(path)
    if not isinstance(doc, dict) or doc.get("schema") != RECEIPT_V2_SCHEMA:
        return path
    raw = doc.get("rawSamples")
    if not isinstance(raw, dict) or not raw.get("path"):
        raise FeedError(f"{path}: receipt has no rawSamples.path to load run results from")
    samples = (path.parent / str(raw["path"])).resolve()
    if not samples.is_file():
        raise FeedError(f"{path}: rawSamples file does not exist: {samples}")
    expected = str(raw.get("sha256") or "")
    if expected:
        actual = _sha256_file(samples)
        if actual != expected:
            raise FeedError(
                f"{path}: rawSamples sha256 mismatch for {samples}: receipt says {expected}, file is {actual}"
            )
    return samples


def _resolve_aux_report(repo_root: Path, explicit: Path | None) -> Path | None:
    """Resolve the Aux full-suite report: explicit path, else the newest TRUTH-05 receipt."""
    if explicit is not None:
        if not explicit.is_file():
            raise FeedError(f"receipt file does not exist: {explicit}")
        return deref_receipt_v2(explicit)
    receipts = sorted(repo_root.glob(DEFAULT_AUX_RECEIPT_GLOB))
    if not receipts:
        return None
    return deref_receipt_v2(receipts[-1])


def _receipt_meta(repo_root: Path, report: dict[str, Any] | None) -> dict[str, Any] | None:
    if report is None:
        return None
    raw_path = Path(report["path"])
    try:
        display_path = str(raw_path.resolve().relative_to(repo_root.resolve()))
    except ValueError:
        display_path = str(raw_path)
    return {
        "path": display_path,
        "sha256": report["sha256"],
        "wpt_revision": report["wpt_revision"],
    }


def build_feed(
    *,
    repo_root: Path,
    corpora_root: Path,
    chrome_path: Path | None = None,
    aux_path: Path | None = None,
    require_chrome: bool = False,
    require_aux: bool = False,
) -> dict[str, Any]:
    pins = load_pins(repo_root)
    for name in REQUIRED_CORPORA:
        verify_corpus_pin(name, corpora_root / name, pins[name]["revision"])

    exclusions_path = repo_root / "wpt-exclusions.toml"
    active, redirects = load_web_features(corpora_root / "web-features")
    interop_raw = load_interop_areas(corpora_root / "interop")
    feature_to_tests, unknown_wpt, wpt_yml_count, included_tests = map_wpt_features(
        corpora_root / "wpt", exclusions_path, active, redirects
    )

    known_sources = {src for paths in feature_to_tests.values() for src in paths}
    resolved_chrome = _resolve_receipt_path(repo_root, chrome_path, DEFAULT_CHROME_REPORT)
    resolved_aux = _resolve_aux_report(repo_root, aux_path)
    if require_chrome and resolved_chrome is None:
        raise FeedError(f"missing required Chrome WPT receipt ({DEFAULT_CHROME_REPORT})")
    if require_aux and resolved_aux is None:
        raise FeedError(f"missing required Aux WPT receipt ({DEFAULT_AUX_RECEIPT_GLOB})")

    chrome_report = load_report_outcomes(resolved_chrome, known_sources) if resolved_chrome else None
    aux_report = load_report_outcomes(resolved_aux, known_sources) if resolved_aux else None
    for label, report in (("chrome", chrome_report), ("aux", aux_report)):
        if report is not None and report["wpt_revision"] is not None and report["wpt_revision"] != pins["wpt"]["revision"]:
            raise FeedError(
                f"{label} receipt wpt_revision {report['wpt_revision']} does not match pinned wpt {pins['wpt']['revision']}"
            )

    unknown_interop: set[str] = set()
    interop_years: dict[str, Any] = {}
    all_interop_features: set[str] = set()
    all_areas_total = 0
    all_areas_unmapped = 0

    for year, areas in sorted(interop_raw.items()):
        area_rows: list[dict[str, Any]] = []
        year_features: set[str] = set()
        unmapped_areas: list[str] = []
        for area, raw_fids in sorted(areas.items()):
            resolved_fids: list[str] = []
            missing_ids: list[str] = []
            for raw_fid in raw_fids:
                targets = resolve_feature_id(raw_fid, active, redirects)
                if not targets:
                    missing_ids.append(raw_fid)
                    unknown_interop.add(raw_fid)
                else:
                    resolved_fids.extend(targets)
            unique_fids = sorted(set(resolved_fids))
            year_features.update(unique_fids)
            all_interop_features.update(unique_fids)
            stats = _summarize_feature_set(unique_fids, feature_to_tests, chrome_report, aux_report)
            is_unmapped_area = not unique_fids or stats["tests_total"] == 0
            if is_unmapped_area:
                unmapped_areas.append(area)
            area_rows.append(
                {
                    "area": area,
                    "raw_features": raw_fids,
                    "features": unique_fids,
                    "unknown_features": sorted(missing_ids),
                    "unmapped_area": is_unmapped_area,
                    **stats,
                }
            )
        year_summary = _summarize_feature_set(sorted(year_features), feature_to_tests, chrome_report, aux_report)
        all_areas_total += len(area_rows)
        all_areas_unmapped += len(unmapped_areas)
        interop_years[year] = {
            "areas_total": len(area_rows),
            "areas_unmapped": unmapped_areas,
            **year_summary,
            "areas": area_rows,
        }

    baseline_high = sorted(fid for fid, info in active.items() if info["baseline"] == "high")
    baseline_low = sorted(fid for fid, info in active.items() if info["baseline"] == "low")
    baseline_limited = sorted(fid for fid, info in active.items() if info["baseline"] == "false")
    baseline_uncomputed = sorted(fid for fid, info in active.items() if info["baseline"] is None)
    baseline_all = sorted(baseline_high + baseline_low)

    baseline_summary = {
        "high": _summarize_feature_set(baseline_high, feature_to_tests, chrome_report, aux_report),
        "low": _summarize_feature_set(baseline_low, feature_to_tests, chrome_report, aux_report),
        "all_baseline": _summarize_feature_set(baseline_all, feature_to_tests, chrome_report, aux_report),
        "limited": _summarize_feature_set(baseline_limited, feature_to_tests, chrome_report, aux_report),
        "uncomputed": _summarize_feature_set(baseline_uncomputed, feature_to_tests, chrome_report, aux_report),
    }
    interop_all = _summarize_feature_set(sorted(all_interop_features), feature_to_tests, chrome_report, aux_report)
    unmapped_all = sorted(fid for fid in active if not feature_to_tests.get(fid))

    if aux_report is None:
        d2_status = "unmeasured"
    else:
        interop_aux = interop_all["aux"]
        base_aux = baseline_summary["all_baseline"]["aux"]
        has_failure = (
            interop_aux is not None and interop_aux["passed"] < interop_aux["total"]
        ) or (base_aux is not None and base_aux["passed"] < base_aux["total"])
        has_unmapped = (
            all_areas_unmapped > 0
            or interop_all["features_unmapped"] > 0
            or baseline_summary["all_baseline"]["features_unmapped"] > 0
        )
        if has_failure:
            d2_status = "fail"
        elif has_unmapped:
            d2_status = "incomplete"
        else:
            d2_status = "pass"

    return {
        "schema": FEED_SCHEMA,
        "pins": pins,
        "corpus_stats": {
            "web_features_active": len(active),
            "web_features_redirects": len(redirects),
            "wpt_web_features_yml_files": wpt_yml_count,
            "wpt_included_non_ref_tests": included_tests,
            "unknown_wpt_feature_ids": unknown_wpt,
            "unknown_interop_feature_ids": sorted(unknown_interop),
        },
        "receipts": {
            "chrome": _receipt_meta(repo_root, chrome_report),
            "aux": _receipt_meta(repo_root, aux_report),
        },
        "d2": {
            "status": d2_status,
            "interop": {
                "areas_total": all_areas_total,
                "areas_unmapped_count": all_areas_unmapped,
                "all_years": interop_all,
                "years": interop_years,
            },
            "baseline": baseline_summary,
            "unmapped_wpt_features": unmapped_all,
        },
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Compute Interop and Baseline (D2) feed.")
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    parser.add_argument("--corpora-root", type=Path, default=None)
    parser.add_argument("--chrome-report", type=Path, default=None)
    parser.add_argument("--aux-report", type=Path, default=None)
    parser.add_argument("--out", type=Path, default=None)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--require-chrome", action="store_true")
    parser.add_argument("--require-aux", action="store_true")
    args = parser.parse_args(argv)

    repo_root = args.repo_root.resolve()
    corpora_root = args.corpora_root.resolve() if args.corpora_root else resolve_corpora_root(repo_root)

    try:
        feed = build_feed(
            repo_root=repo_root,
            corpora_root=corpora_root,
            chrome_path=args.chrome_report,
            aux_path=args.aux_report,
            require_chrome=args.require_chrome,
            require_aux=args.require_aux,
        )
        if feed["corpus_stats"]["unknown_interop_feature_ids"]:
            raise FeedError(
                "unknown Interop feature IDs: " + ", ".join(feed["corpus_stats"]["unknown_interop_feature_ids"])
            )
        rendered = json.dumps(feed, indent=2, sort_keys=True) + "\n"
        if args.check:
            if args.out is not None and args.out.is_file():
                existing = args.out.read_text(encoding="utf-8")
                if existing != rendered:
                    raise FeedError(f"feed output at {args.out} is out of date")
        elif args.out is not None:
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text(rendered, encoding="utf-8")
    except FeedError as error:
        print(f"baseline_feed: ERROR: {error}", file=sys.stderr)
        return 1

    d2 = feed["d2"]
    interop = d2["interop"]["all_years"]
    base = d2["baseline"]["all_baseline"]
    print(
        "baseline_feed: ok "
        f"status={d2['status']} "
        f"features={feed['corpus_stats']['web_features_active']} "
        f"interop={interop['features_mapped']}/{interop['features_total']} mapped "
        f"(areas_unmapped={d2['interop']['areas_unmapped_count']}) "
        f"baseline={base['features_mapped']}/{base['features_total']} mapped "
        f"unmapped_all={len(d2['unmapped_wpt_features'])} "
        f"chrome={'null' if feed['receipts']['chrome'] is None else 'present'} "
        f"aux={'null' if feed['receipts']['aux'] is None else 'present'}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
