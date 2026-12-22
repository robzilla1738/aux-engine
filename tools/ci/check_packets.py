#!/usr/bin/env python3
"""Validate docs/roadmap/packets.json and docs/roadmap/wpt-owners.json.

Reads only repository files (never the external roadmap plan).
"""

from __future__ import annotations

import argparse
from functools import cache
from graphlib import CycleError, TopologicalSorter
import json
from pathlib import Path
import re
import sys
import tomllib

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_PACKETS = Path("docs/roadmap/packets.json")
DEFAULT_WPT_OWNERS = Path("docs/roadmap/wpt-owners.json")
WPT_DENOMINATOR = Path("evidence/moonshot05/conformance/wpt-denominator.json")
WPT_EXCLUSIONS = Path("wpt-exclusions.toml")
DEFAULT_WPT_ROOT = Path(".corpora/wpt")

VALID_STATUSES = {"planned", "ready", "active", "blocked", "done", "verified", "dropped"}
OPEN_OWNER_STATUSES = {"active", "blocked", "done"}
RECEIPT_REQUIRED_STATUSES = {"done", "verified", "dropped"}
REQUIRED_PACKET_FIELDS = {
    "id",
    "title",
    "needs",
    "files",
    "wave",
    "product_gate",
    "status",
    "owner",
    "branch",
    "base_commit",
    "receipt",
    "blocker",
    "old_nodes",
}
VALID_OLD_NODES = {f"N{i:02d}" for i in range(22)}
ANNEX_S_PLACEHOLDER = "as named in Annex S"
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
GATE_RE = re.compile(r"^G[1-6]$")
WILDCARDS = ("*", "?")


def _is_nonempty_str(value: object) -> bool:
    return isinstance(value, str) and bool(value.strip())


def _is_literal(pattern: str) -> bool:
    return not any(ch in pattern for ch in WILDCARDS)


def _segment_globs_overlap(left: str, right: str) -> bool:
    @cache
    def overlap(i: int, j: int) -> bool:
        if i == len(left) and j == len(right):
            return True
        if i < len(left) and left[i] == "*":
            return overlap(i + 1, j) or (j < len(right) and overlap(i, j + 1))
        if j < len(right) and right[j] == "*":
            return overlap(i, j + 1) or (i < len(left) and overlap(i + 1, j))
        if i == len(left) or j == len(right):
            return False
        if left[i] == "?" or right[j] == "?" or left[i] == right[j]:
            return overlap(i + 1, j + 1)
        return False

    return overlap(0, 0)


def _normalize_pattern(pattern: str) -> list[str]:
    cleaned = pattern.strip().removeprefix("./").strip("/")
    return [part for part in cleaned.split("/") if part]


def patterns_overlap(left: str, right: str) -> bool:
    """Return True if two POSIX glob patterns can match the same path."""
    segs_a = _normalize_pattern(left)
    segs_b = _normalize_pattern(right)

    @cache
    def overlap(i: int, j: int) -> bool:
        if i == len(segs_a) and j == len(segs_b):
            return True
        if i < len(segs_a) and segs_a[i] == "**":
            return overlap(i + 1, j) or (j < len(segs_b) and overlap(i, j + 1))
        if j < len(segs_b) and segs_b[j] == "**":
            return overlap(i, j + 1) or (i < len(segs_a) and overlap(i + 1, j))
        if i == len(segs_a) or j == len(segs_b):
            return False
        return _segment_globs_overlap(segs_a[i], segs_b[j]) and overlap(i + 1, j + 1)

    return overlap(0, 0)


def _partition_files(patterns: list[str]) -> tuple[list[str], list[str]]:
    includes: list[str] = []
    excludes: list[str] = []
    for raw in patterns:
        if raw == ANNEX_S_PLACEHOLDER:
            continue
        if raw.startswith("!"):
            excludes.append(raw[1:])
        else:
            includes.append(raw)
    return includes, excludes


def _excluded_by(pattern: str, excludes: list[str]) -> bool:
    return _is_literal(pattern) and any(patterns_overlap(pattern, ex) for ex in excludes)


def check_packets(data: dict) -> dict[str, dict]:
    if not isinstance(data, dict):
        raise ValueError("packets.json root must be an object")
    sha = data.get("roadmap_sha256")
    if not isinstance(sha, str) or not SHA256_RE.fullmatch(sha):
        raise ValueError("packets.json missing valid 64-hex roadmap_sha256")
    packets_list = data.get("packets")
    if not isinstance(packets_list, list) or not packets_list:
        raise ValueError("packets.json must contain a non-empty 'packets' list")
    if data.get("packet_count") != len(packets_list):
        raise ValueError(
            f"packet_count ({data.get('packet_count')}) does not match len(packets) ({len(packets_list)})"
        )

    by_id: dict[str, dict] = {}
    for entry in packets_list:
        if not isinstance(entry, dict):
            raise ValueError("each packet entry must be an object")
        if "scope" in entry:
            raise ValueError(f"{entry.get('id', '<unknown>')} must not include 'scope' text")
        missing = REQUIRED_PACKET_FIELDS - set(entry)
        if missing:
            raise ValueError(f"{entry.get('id', '<unknown>')} missing fields: {sorted(missing)}")
        pid = entry["id"]
        if not _is_nonempty_str(pid):
            raise ValueError("packet id must be a non-empty string")
        if pid in by_id:
            raise ValueError(f"duplicate packet id: {pid}")
        if not _is_nonempty_str(entry["title"]):
            raise ValueError(f"{pid} title must be a non-empty string")
        if not isinstance(entry["wave"], int) or isinstance(entry["wave"], bool) or entry["wave"] < 0:
            raise ValueError(f"{pid} wave must be a non-negative integer")
        if not isinstance(entry["product_gate"], str) or not GATE_RE.fullmatch(entry["product_gate"]):
            raise ValueError(f"{pid} invalid product_gate: {entry['product_gate']!r}")
        status = entry["status"]
        if status not in VALID_STATUSES:
            raise ValueError(f"{pid} invalid status: {status!r}")
        if status in RECEIPT_REQUIRED_STATUSES and not _is_nonempty_str(entry["receipt"]):
            raise ValueError(f"{pid} status {status!r} requires a receipt")
        if status == "blocked" and not _is_nonempty_str(entry["blocker"]):
            raise ValueError(f"{pid} status 'blocked' requires a blocker")
        if status == "active" and (not _is_nonempty_str(entry["owner"]) or not _is_nonempty_str(entry["branch"])):
            raise ValueError(f"{pid} status 'active' requires owner and branch")
        if not isinstance(entry["files"], list) or not all(_is_nonempty_str(f) for f in entry["files"]):
            raise ValueError(f"{pid} files must be a list of non-empty strings")
        old_nodes = entry["old_nodes"]
        if not isinstance(old_nodes, list) or not old_nodes or not set(old_nodes) <= VALID_OLD_NODES:
            raise ValueError(f"{pid} invalid old_nodes: {old_nodes!r}")
        by_id[pid] = entry

    graph: dict[str, set[str]] = {}
    for pid, entry in by_id.items():
        needs = entry["needs"]
        if not isinstance(needs, list) or not all(_is_nonempty_str(n) for n in needs):
            raise ValueError(f"{pid} needs must be a list of packet ids")
        if len(set(needs)) != len(needs):
            raise ValueError(f"{pid} has duplicate needs: {needs}")
        if pid in needs:
            raise ValueError(f"{pid} has self-dependency")
        unknown = [dep for dep in needs if dep not in by_id]
        if unknown:
            raise ValueError(f"{pid} has unknown prerequisite(s): {unknown}")
        graph[pid] = set(needs)

    try:
        list(TopologicalSorter(graph).static_order())
    except CycleError as exc:
        raise ValueError(f"dependency cycle: {' -> '.join(exc.args[1])}") from exc

    verified = {pid for pid, entry in by_id.items() if entry["status"] == "verified"}
    for pid in sorted(verified):
        unverified = sorted(graph[pid] - verified)
        if unverified:
            raise ValueError(f"{pid} verified before prerequisites: {unverified}")

    open_packets = [
        (pid, *_partition_files(entry["files"]))
        for pid, entry in sorted(by_id.items())
        if entry["status"] in OPEN_OWNER_STATUSES
    ]
    for idx, (pid_a, inc_a, exc_a) in enumerate(open_packets):
        for pid_b, inc_b, exc_b in open_packets[idx + 1 :]:
            for pat_a in inc_a:
                if _excluded_by(pat_a, exc_b):
                    continue
                for pat_b in inc_b:
                    if _excluded_by(pat_b, exc_a):
                        continue
                    if patterns_overlap(pat_a, pat_b):
                        raise ValueError(
                            f"overlapping file ownership between {pid_a} ({pat_a}) and {pid_b} ({pat_b})"
                        )

    return by_id


def check_wpt_owners(
    owners: dict,
    packet_ids: set[str],
    *,
    expected_included: set[str],
    expected_excluded: set[str],
    expected_css: set[str] | None,
) -> None:
    if not isinstance(owners, dict):
        raise ValueError("wpt-owners.json root must be an object")
    excluded_list = owners.get("excluded_directories")
    if not isinstance(excluded_list, list) or set(excluded_list) != expected_excluded:
        raise ValueError(
            f"wpt-owners excluded_directories mismatch: got {sorted(excluded_list or [])}, "
            f"expected {sorted(expected_excluded)}"
        )

    included = owners.get("included_directories")
    if not isinstance(included, dict):
        raise ValueError("wpt-owners.json missing 'included_directories' object")
    included_keys = set(included)
    missing_inc = sorted(expected_included - included_keys)
    if missing_inc:
        raise ValueError(f"unowned WPT directories: {missing_inc}")
    extra_inc = sorted(included_keys - expected_included)
    if extra_inc:
        raise ValueError(f"unexpected WPT directories in included_directories: {extra_inc}")
    for directory, owner in sorted(included.items()):
        if not isinstance(owner, str) or owner not in packet_ids:
            raise ValueError(f"WPT directory {directory!r} mapped to unknown packet {owner!r}")

    css_map = owners.get("css_directories")
    if not isinstance(css_map, dict):
        raise ValueError("wpt-owners.json missing 'css_directories' object")
    for directory, owner in sorted(css_map.items()):
        if not directory.startswith("css/") or "/" in directory[4:] or not directory[4:]:
            raise ValueError(f"invalid css/* key in wpt-owners.json: {directory!r}")
        if not isinstance(owner, str) or owner not in packet_ids:
            raise ValueError(f"WPT directory {directory!r} mapped to unknown packet {owner!r}")
    if expected_css is not None:
        css_keys = set(css_map)
        missing_css = sorted(expected_css - css_keys)
        if missing_css:
            raise ValueError(f"unowned css/* directories: {missing_css}")
        extra_css = sorted(css_keys - expected_css)
        if extra_css:
            raise ValueError(f"unexpected css/* directories in wpt-owners.json: {extra_css}")


def check_all(
    packets: dict,
    owners: dict,
    *,
    expected_included: set[str],
    expected_excluded: set[str],
    expected_css: set[str] | None = None,
) -> None:
    by_id = check_packets(packets)
    check_wpt_owners(
        owners,
        set(by_id),
        expected_included=expected_included,
        expected_excluded=expected_excluded,
        expected_css=expected_css,
    )


def _read_json(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def check_repo(
    repo_root: Path = REPO_ROOT,
    *,
    packets_path: Path | None = None,
    wpt_owners_path: Path | None = None,
    wpt_root: Path | None = None,
    require_wpt_css: bool = False,
) -> tuple[int, int, int]:
    packets = _read_json(packets_path or (repo_root / DEFAULT_PACKETS))
    owners = _read_json(wpt_owners_path or (repo_root / DEFAULT_WPT_OWNERS))
    denominator = _read_json(repo_root / WPT_DENOMINATOR)
    exclusions_toml = tomllib.loads((repo_root / WPT_EXCLUSIONS).read_text(encoding="utf-8"))

    toml_excluded = {entry["directory"] for entry in exclusions_toml.get("exclusion", [])}
    denom_excluded = set(denominator["exclusions"]["excluded_directories"])
    if toml_excluded != denom_excluded:
        raise ValueError(
            f"wpt-exclusions.toml ({sorted(toml_excluded)}) disagrees with "
            f"wpt-denominator.json ({sorted(denom_excluded)})"
        )
    expected_included = set(denominator["included"]["directories"])

    css_dir = (wpt_root or (repo_root / DEFAULT_WPT_ROOT)) / "css"
    expected_css: set[str] | None = None
    if css_dir.is_dir():
        expected_css = {
            f"css/{entry.name}"
            for entry in css_dir.iterdir()
            if entry.is_dir() and not entry.name.startswith(".")
        }
    elif require_wpt_css:
        raise ValueError(f"--require-wpt-css set but directory does not exist: {css_dir}")

    check_all(
        packets,
        owners,
        expected_included=expected_included,
        expected_excluded=toml_excluded,
        expected_css=expected_css,
    )
    return (
        len(packets["packets"]),
        len(owners["included_directories"]),
        len(owners["css_directories"]),
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    parser.add_argument("--packets", type=Path, default=None)
    parser.add_argument("--wpt-owners", type=Path, default=None)
    parser.add_argument("--wpt-root", type=Path, default=None)
    parser.add_argument("--require-wpt-css", action="store_true")
    args = parser.parse_args(argv)
    try:
        packet_count, inc_count, css_count = check_repo(
            args.repo_root,
            packets_path=args.packets,
            wpt_owners_path=args.wpt_owners,
            wpt_root=args.wpt_root,
            require_wpt_css=args.require_wpt_css,
        )
    except (OSError, ValueError, KeyError, json.JSONDecodeError, tomllib.TOMLDecodeError) as exc:
        print(f"Packet check failed: {exc}", file=sys.stderr)
        return 1
    print(
        f"Packets: {packet_count} valid, no cycles or overlapping active owners; "
        f"WPT owners: {inc_count} included, {css_count} css/* mapped."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
