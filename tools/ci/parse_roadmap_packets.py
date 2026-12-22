#!/usr/bin/env python3
"""Parse packet metadata from the external Aux Engine roadmap into packets.json.

Only repository-safe metadata (section 0.5 fields and section 15.1 old-node
mappings) is emitted; Scope, Gate, and Verify prose is never copied.
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_OUT = REPO_ROOT / "docs" / "roadmap" / "packets.json"

PACKET_HEADING_RE = re.compile(r"^#### ([A-Z0-9-]+[a-z]?) · (.+)$")
BULLET_RE = re.compile(r"^- \*\*([^:*]+):\*\*\s*(.*)$")
NEEDS_RE = re.compile(
    r"^(.*?) · \*\*Unlocks:\*\* (.*?) · \*\*Wave:\*\* (\d+) · \*\*Product gate:\*\* (G\d+)$"
)
BACKTICK_RE = re.compile(r"`([^`]+)`")
BARE_CRATE_RE = re.compile(r"\bae-[a-z0-9-]+(?:\*)?\b")

# Section 15.1 mappings (verbatim) plus closest ROADMAP-EXECUTION-GRAPH.md nodes
# for prefixes not enumerated in section 15.1.
OLD_NODE_MAPPING: dict[str, list[str]] = {
    "JS": ["N08", "N09"],
    "R": ["N05", "N06", "N07", "N10", "N11"],
    "NET": ["N12"],
    "STO": ["N12"],
    "WRK": ["N12"],
    "HOST": ["N13", "N14", "N15", "N17"],
    "DOM": ["N13", "N14", "N15", "N17"],
    "API": ["N13", "N14", "N15", "N17"],
    "MEDIA": ["N13", "N14", "N15", "N17"],
    "GFX": ["N13", "N14", "N15", "N17"],
    "A11Y": ["N16", "N18", "N19", "N20", "N21"],
    "AGENT": ["N16", "N18", "N19", "N20", "N21"],
    "UI": ["N16", "N18", "N19", "N20", "N21"],
    "EXT": ["N16", "N18", "N19", "N20", "N21"],
    "DEV": ["N16", "N18", "N19", "N20", "N21"],
    "SEC": ["N16", "N18", "N19", "N20", "N21"],
    "PLAT": ["N16", "N18", "N19", "N20", "N21"],
    "TRUTH": ["N16", "N18", "N19", "N20", "N21"],
    # Prefixes not listed in section 15.1, mapped to ROADMAP-EXECUTION-GRAPH.md.
    "PROG": ["N00"],
    "CONF-LOOP": ["N01", "N21"],
    "PERF-LOOP": ["N20", "N21"],
    "LOOP": ["N09"],
    "INPUT": ["N10"],
    "HTML": ["N03", "N10"],
    "IMG": ["N15"],
    "PDF": ["N15"],
    "RTC": ["N15"],
    "ML": ["N15"],
    "RUNE": ["N18"],
}

# Explicit pattern overrides where prose cannot be mechanically turned into
# exact non-overlapping path globs without risking false conflicts or loss.
FILE_PATTERN_OVERRIDES: dict[str, list[str]] = {
    "CONF-LOOP": [],
    "PERF-LOOP": [],
    "SEC-03": ["as named in Annex S"],
    "SEC-04": ["as named in Annex S"],
    "HOST-00": [
        "crates/ae-sandbox/**",
        "crates/ae-renderer/**",
        "!crates/ae-renderer/src/page.rs",
        "crates/ae-ipc/**",
        "crates/ae-kernel/src/inbound.rs",
        "crates/ae-devtools/**",
        "crates/ae-shell/src/main.rs",
        "crates/ae-shell/src/interactive/mod.rs",
    ],
    # HOST-10 coordinates fuzz/ registration with TRUTH-23 (which owns fuzz/**).
    "HOST-10": [
        "crates/ae-ipc-schema/**",
        "idl/*.aeidl",
        "crates/ae-idl/**",
    ],
    "HOST-10b": [
        "crates/ae-ipc-schema/**",
        "fuzz/**",
    ],
    "HOST-11b": ["crates/ae-embed/**", "crates/ae-browser/**"],
    "HOST-11c": ["crates/ae-embed-ffi/**", "bindings/**"],
    "DOM-01": [
        "crates/ae-specgen/**",
        "crates/ae-webidl/**",
        "crates/ae-js-vm/src/bindings/**",
    ],
    "DOM-03": ["crates/ae-gc/**", "crates/ae-dom/src/storage.rs"],
    "DOM-04": [
        "crates/ae-dom/src/storage.rs",
        "crates/ae-dom/src/attrs.rs",
        "crates/ae-runtime/src/dom/selectors.rs",
        "crates/ae-style/**",
    ],
    "DOM-05": [
        "crates/ae-runtime/src/dom.rs",
        "crates/ae-style/**",
        "crates/ae-layout/**",
    ],
    "INPUT-02": [
        "crates/ae-dom/src/editing/**",
        "crates/ae-dom/src/ime/**",
    ],
    "JS-12a": ["crates/ae-js-vm/src/cell.rs", "crates/ae-js-vm/src/**"],
    "JS-26": ["crates/ae-js-vm/src/native/**"],
    "NET-07": [
        "crates/ae-net/src/security.rs",
        "crates/ae-net/src/policy/**",
        "crates/ae-runtime/src/policy/**",
    ],
    "NET-19": [
        "crates/ae-ipc*/**",
        "crates/ae-sandbox/**",
        "crates/ae-renderer/src/page.rs",
        "crates/ae-shell/src/interactive/broker.rs",
    ],
    "NET-20": [
        "crates/ae-kernel/src/history.rs",
        "crates/ae-runtime/**",
        "crates/ae-js-vm/src/exec/navigation.rs",
    ],
    "R00": [
        "crates/ae-layout/**",
        "crates/ae-runtime/src/dom/layout_tree.rs",
        "crates/ae-paint/src/builder.rs",
        "crates/ae-html/src/dom.rs",
        "crates/ae-html/src/serializer.rs",
    ],
    "R09": ["crates/ae-shell-headless/src/render.rs"],
    "R12": ["crates/ae-layout/**"],
    "R16": ["crates/ae-paint/src/properties.rs", "crates/ae-paint/src/builder/effects*"],
    "R17": ["crates/ae-runtime/src/dom/svg*", "crates/ae-layout/src/svg*"],
    "R28": ["crates/ae-layout/**", "crates/ae-paint/**"],
    "R32": [
        "crates/ae-layout/src/block*",
        "crates/ae-layout/src/flex*",
        "crates/ae-layout/src/table*",
        "crates/ae-layout/src/multicol*",
    ],
    "R33": ["crates/ae-css/**", "crates/ae-style/**"],
    "API-06": ["crates/ae-js-vm/src/exec/**"],
    "API-09": ["crates/ae-js-vm/src/exec/**"],
    "EXT-01": ["crates/ae-extensions/src/gate.rs"],
    "RUNE-02": [
        "apps/aux-rune/src/engine.rs",
        "apps/aux-rune/src/host.rs",
        "apps/aux-rune/src/page_view.rs",
        "apps/aux-rune/src/pages.rs",
        "tools/compat/rune-journeys.ts",
    ],
    "RUNE-04": ["apps/aux-rune/src/page_view.rs", "apps/aux-rune/src/field.rs"],
    "PLAT-02": ["apps/aux-rune/**"],
    "PLAT-03": [],
    "SEC-01": ["SECURITY.md", "docs/security/**", ".github/workflows/**"],
    "TRUTH-21": ["proofs/**", "tools/proofs/**", ".github/workflows/proofs.yml"],
    "TRUTH-22": ["proofs/lean/**", "crates/ae-ipc-schema/**"],
    "TRUTH-26": ["xtask/src/**", ".github/workflows/ci.yml"],
    "TRUTH-27": ["crates/ae-specgen/**"],
    "TRUTH-06": ["crates/ae-devtools/**"],
    "UI-10": ["packaging/**", ".github/workflows/**", "crates/ae-browser/src/update/**"],
    "A11Y-01": ["crates/ae-a11y/**", "crates/ae-renderer/**"],
    "A11Y-02": ["crates/ae-a11y/src/platform_*.rs"],
    "AGENT-01": ["crates/ae-agent/**", "crates/ae-embed/src/sdk.rs", "bindings/**"],
    "AGENT-02": ["crates/ae-agent/**", "crates/ae-gc/**", "crates/ae-storage/**"],
    "AGENT-03": ["crates/ae-agent/**", "crates/ae-embed/src/sdk.rs"],
}


def expand_braces(pattern: str) -> list[str]:
    match = re.search(r"\{([^{}]+)\}", pattern)
    if not match:
        return [pattern]
    prefix = pattern[: match.start()]
    suffix = pattern[match.end() :]
    results: list[str] = []
    for option in match.group(1).split(","):
        results.extend(expand_braces(f"{prefix}{option.strip()}{suffix}"))
    return results


def normalize_token(token: str) -> list[str]:
    cleaned = token.strip().rstrip(",;.")
    cleaned = re.sub(r":\d+(?:-\d+)?(?:,\s*\d+(?:-\d+)?)*$", "", cleaned)
    if not cleaned or cleaned in {
        "packets.json",
        "trait DomHost",
        "SharedDocuments",
        "control_edits",
        "dispatch_input",
        "WebStorageRuntime::new",
        "Storage",
    }:
        return []
    if cleaned.startswith("ae-") and "/" not in cleaned:
        cleaned = f"crates/{cleaned}/**"
    elif cleaned.endswith("/"):
        cleaned = cleaned + "**"
    elif (
        "/" in cleaned
        and "*" not in cleaned
        and "{" not in cleaned
        and "." not in Path(cleaned).name
    ):
        # Directory path without trailing slash (e.g. crates/ae-ipc-schema, crates/ae-dom/src/ime).
        cleaned = cleaned + "/**"
    return expand_braces(cleaned)


def parse_files(packet_id: str, raw: str) -> list[str]:
    if packet_id in FILE_PATTERN_OVERRIDES:
        return list(FILE_PATTERN_OVERRIDES[packet_id])
    patterns: list[str] = []
    seen: set[str] = set()
    for token in BACKTICK_RE.findall(raw):
        for pat in normalize_token(token):
            if pat not in seen:
                seen.add(pat)
                patterns.append(pat)
    if not patterns:
        for match in BARE_CRATE_RE.findall(raw):
            for pat in normalize_token(match):
                if pat not in seen:
                    seen.add(pat)
                    patterns.append(pat)
    return patterns


def old_nodes_for(packet_id: str) -> list[str]:
    if packet_id in OLD_NODE_MAPPING:
        return list(OLD_NODE_MAPPING[packet_id])
    prefix = re.match(r"^([A-Z0-9]+)-", packet_id)
    if prefix:
        key = prefix.group(1)
        if key in OLD_NODE_MAPPING:
            return list(OLD_NODE_MAPPING[key])
    if re.fullmatch(r"R\d+[a-z]?", packet_id):
        return list(OLD_NODE_MAPPING["R"])
    raise ValueError(f"no old-node mapping for packet {packet_id}")


def parse_old_ids(section6: str) -> dict[str, str]:
    marker = "### Old ids\n"
    if marker not in section6:
        raise ValueError("missing ### Old ids table in section 6")
    table_text = section6.split(marker, 1)[1]
    old_ids: dict[str, str] = {}
    for line in table_text.splitlines():
        if not line.startswith("|") or line.startswith("| Old |") or line.startswith("|---"):
            continue
        cells = [cell.strip() for cell in line.strip("|").split("|")]
        if len(cells) == 2 and cells[0]:
            old_ids[cells[0]] = cells[1]
    return old_ids


def git_output(repo_root: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", "-C", str(repo_root), *args],
        check=True,
        capture_output=True,
        text=True,
    )
    return proc.stdout.strip()


def discover_claims(repo_root: Path) -> dict[str, dict[str, str]]:
    refs = git_output(
        repo_root, "for-each-ref", "--format=%(refname:short) %(objectname)", "refs/heads/packet/"
    )
    claims: dict[str, dict[str, str]] = {}
    for line in refs.splitlines():
        if not line.strip():
            continue
        branch, _sha = line.split(" ", 1)
        suffix = branch.removeprefix("packet/")
        base = git_output(repo_root, "merge-base", "main", branch)
        claims[suffix.lower()] = {"branch": branch, "base_commit": base}
    return claims


def parse_roadmap(text: str, roadmap_sha256: str, claims: dict[str, dict[str, str]]) -> dict:
    if "## 6. All work packets\n" not in text or "\n## 7. " not in text:
        raise ValueError("expected section 6 bounded by section 7")
    section6 = text.split("## 6. All work packets\n", 1)[1].split("\n## 7. ", 1)[0]
    blocks = re.split(r"(?=^#### [A-Z0-9-]+[a-z]? · )", section6, flags=re.MULTILINE)[1:]
    if not blocks:
        raise ValueError("no packet blocks found in section 6")

    packets: list[dict] = []
    seen_ids: set[str] = set()
    for block in blocks:
        lines = block.strip().splitlines()
        head = PACKET_HEADING_RE.match(lines[0])
        if not head:
            raise ValueError(f"malformed packet heading: {lines[0]}")
        packet_id, title = head.group(1), head.group(2).strip()
        if packet_id in seen_ids:
            raise ValueError(f"duplicate packet id: {packet_id}")
        seen_ids.add(packet_id)

        bullets: dict[str, str] = {}
        for line in lines[1:]:
            if line.startswith("### "):
                break
            bullet = BULLET_RE.match(line)
            if bullet:
                bullets[bullet.group(1)] = bullet.group(2).strip()

        needs_match = NEEDS_RE.match(bullets.get("Needs", ""))
        if not needs_match:
            raise ValueError(f"malformed Needs line for {packet_id}: {bullets.get('Needs')}")
        needs_raw, _unlocks, wave_str, product_gate = needs_match.groups()
        needs = [] if needs_raw == "nothing" else [item.strip() for item in needs_raw.split(",")]
        files = parse_files(packet_id, bullets.get("Files", ""))
        claim = claims.get(packet_id.lower())
        if claim is not None:
            status = "active"
            owner = packet_id.lower()
            branch = claim["branch"]
            base_commit = claim["base_commit"]
        else:
            status = "ready" if not needs else "planned"
            owner = None
            branch = None
            base_commit = None

        packets.append(
            {
                "id": packet_id,
                "title": title,
                "needs": needs,
                "files": files,
                "wave": int(wave_str),
                "product_gate": product_gate,
                "status": status,
                "owner": owner,
                "branch": branch,
                "base_commit": base_commit,
                "receipt": None,
                "blocker": None,
                "old_nodes": old_nodes_for(packet_id),
            }
        )

    return {
        "schema": "aux-engine/roadmap/packets/1",
        "roadmap_sha256": roadmap_sha256,
        "packet_count": len(packets),
        "old_node_mapping": OLD_NODE_MAPPING,
        "old_ids": parse_old_ids(section6),
        "packets": packets,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--roadmap", required=True, type=Path, help="Path to external AUX-ENGINE-ROADMAP.md")
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    parser.add_argument("--no-claims", action="store_true", help="Do not read local packet/* git branches")
    args = parser.parse_args(argv)

    raw_bytes = args.roadmap.read_bytes()
    digest = hashlib.sha256(raw_bytes).hexdigest()
    claims = {} if args.no_claims else discover_claims(args.repo_root)
    data = parse_roadmap(raw_bytes.decode("utf-8"), digest, claims)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
    print(f"Wrote {data['packet_count']} packets ({len(claims)} active claims) to {args.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
