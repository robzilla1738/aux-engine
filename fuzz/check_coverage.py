#!/usr/bin/env python3
"""Verify every parser/decoder crate on main has a registered libFuzzer target."""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import sys
import tomllib

REQUIRED_ATTRS = ("#![no_main]", "#![forbid(unsafe_code)]")


def load_fuzz_bins(cargo_toml: pathlib.Path) -> dict[str, pathlib.Path]:
    data = tomllib.loads(cargo_toml.read_text(encoding="utf-8"))
    bins: dict[str, pathlib.Path] = {}
    for entry in data.get("bin", []):
        rel = pathlib.Path(entry["path"])
        if rel.parts and rel.parts[0] == "fuzz_targets":
            bins[entry["name"]] = rel
    return bins


def check_repo(repo_root: pathlib.Path) -> list[str]:
    errors: list[str] = []
    crates_dir = repo_root / "crates"
    fuzz_dir = repo_root / "fuzz"
    registry_path = fuzz_dir / "registry.json"
    cargo_toml = fuzz_dir / "Cargo.toml"
    targets_dir = fuzz_dir / "fuzz_targets"

    if not registry_path.is_file():
        return [f"missing fuzz registry: {registry_path}"]
    if not cargo_toml.is_file():
        return [f"missing fuzz Cargo.toml: {cargo_toml}"]

    registry = json.loads(registry_path.read_text(encoding="utf-8"))
    parser_crates: dict[str, list[str]] = registry.get("parser_crates", {})
    non_parser_crates: dict[str, str] = registry.get("non_parser_crates", {})

    actual_crates = {
        p.name for p in crates_dir.iterdir() if p.is_dir() and (p / "Cargo.toml").is_file()
    }
    overlap = sorted(set(parser_crates) & set(non_parser_crates))
    for crate in overlap:
        errors.append(f"crate listed in both parser_crates and non_parser_crates: {crate}")

    classified = set(parser_crates) | set(non_parser_crates)
    for crate in sorted(actual_crates - classified):
        errors.append(
            f"unclassified crate '{crate}': register a fuzz target in fuzz/registry.json "
            "or document it under non_parser_crates"
        )
    for crate in sorted(classified - actual_crates):
        errors.append(f"stale crate in fuzz/registry.json (not in crates/): {crate}")

    for crate, reason in sorted(non_parser_crates.items()):
        if not isinstance(reason, str) or not reason.strip():
            errors.append(f"non_parser_crates entry '{crate}' needs a non-empty reason")

    bins = load_fuzz_bins(cargo_toml)
    disk_targets = {p.name for p in targets_dir.glob("*.rs")} if targets_dir.is_dir() else set()
    manifest_target_files = {rel.name for rel in bins.values()}

    for orphan in sorted(disk_targets - manifest_target_files):
        errors.append(f"unregistered fuzz target file not in fuzz/Cargo.toml: fuzz_targets/{orphan}")

    referenced_targets: set[str] = set()
    for crate, targets in sorted(parser_crates.items()):
        if not targets:
            errors.append(f"parser crate '{crate}' has no registered fuzz targets")
            continue
        ident = crate.replace("-", "_")
        crate_re = re.compile(rf"\b{re.escape(ident)}\b")
        for target in targets:
            referenced_targets.add(target)
            rel = bins.get(target)
            if rel is None:
                errors.append(f"parser crate '{crate}' references unknown target '{target}'")
                continue
            target_path = fuzz_dir / rel
            if not target_path.is_file():
                errors.append(f"target '{target}' source file missing: {rel}")
                continue
            source = target_path.read_text(encoding="utf-8")
            if not crate_re.search(source):
                errors.append(
                    f"target '{target}' ({rel}) does not reference crate '{crate}' ({ident})"
                )

    for target, rel in sorted(bins.items()):
        target_path = fuzz_dir / rel
        if not target_path.is_file():
            errors.append(f"fuzz/Cargo.toml target '{target}' points to missing file: {rel}")
            continue
        source = target_path.read_text(encoding="utf-8")
        for attr in REQUIRED_ATTRS:
            if attr not in source:
                errors.append(f"target '{target}' ({rel}) is missing required attribute {attr}")
        if target not in referenced_targets:
            errors.append(f"target '{target}' is not mapped to any crate in fuzz/registry.json")

    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--repo-root",
        type=pathlib.Path,
        default=pathlib.Path(__file__).resolve().parent.parent,
        help="Repository root containing crates/ and fuzz/",
    )
    args = parser.parse_args(argv)
    errors = check_repo(args.repo_root.resolve())
    if errors:
        for error in errors:
            print(f"fuzz-coverage: FAIL: {error}", file=sys.stderr)
        return 1

    registry = json.loads((args.repo_root / "fuzz" / "registry.json").read_text(encoding="utf-8"))
    bins = load_fuzz_bins(args.repo_root / "fuzz" / "Cargo.toml")
    print(
        f"fuzz-coverage: OK ({len(registry['parser_crates'])} parser crates, "
        f"{len(registry['non_parser_crates'])} non-parser crates, "
        f"{len(bins)} registered libFuzzer targets)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
