"""Check the roadmap's Mermaid graph against its outcome registry."""

import argparse
from graphlib import CycleError, TopologicalSorter
from pathlib import Path
import re
import sys


ROADMAP = Path(__file__).resolve().parents[2] / "docs" / "ROADMAP-EXECUTION-GRAPH.md"
NODES = {f"N{i:02d}" for i in range(22)}
STATES = {"planned", "ready", "active", "verified", "accepted"}
HARD = "Implementation"
EVIDENCE = "Acceptance"


def section(text, number):
    parts = re.split(rf"^## {number}\. [^\n]+$", text, flags=re.MULTILINE)
    if len(parts) != 2:
        raise ValueError(f"expected one section {number}")
    return re.split(r"^## ", parts[1], maxsplit=1, flags=re.MULTILINE)[0]


def check_nodes(source, nodes):
    if nodes != NODES:
        raise ValueError(f"{source} must list N00–N21 exactly once, "
                         f"missing {sorted(NODES - nodes)}, unexpected {sorted(nodes - NODES)}")


def diagram(text):
    blocks = re.findall(r"^```mermaid\n(.*?)^```$", text, re.MULTILINE | re.DOTALL)
    if len(blocks) != 1:
        raise ValueError("expected one Mermaid block in section 2")
    header, _, body = blocks[0].strip().partition("\n")
    if header.strip() != "flowchart TD":
        raise ValueError("expected flowchart TD in the Mermaid block")
    nodes, edges = set(), set()
    for raw in body.splitlines():
        line = raw.strip()
        if not line or line.startswith("%%"):
            continue
        node = re.fullmatch(r'(N\d+)\["(N\d+): [^"]+"\]', line)
        if node:
            key, label = node.groups()
            if key != label or key in nodes:
                raise ValueError(f"duplicate or mislabeled node {line}")
            nodes.add(key)
            continue
        edge = re.fullmatch(r"(N\d+)\s+(-->|-\.->|-\. [^<>]+ \.->)\s+(N\d+)", line)
        if not edge:
            raise ValueError(f"unrecognized Mermaid line: {line}")
        parent, arrow, child = edge.groups()
        kind = HARD if arrow == "-->" else EVIDENCE
        if (kind, parent, child) in edges:
            raise ValueError(f"duplicate edge: {line}")
        edges.add((kind, parent, child))
    check_nodes("diagram", nodes)
    return edges


def registry(text):
    states, edges = {}, set()
    for block in re.split(r"^### ", text, flags=re.MULTILINE)[1:]:
        heading = re.match(r"^(N\d+)\b", block)
        if not heading:
            raise ValueError("expected a node ID in each section 4 heading")
        node = heading[1]
        if node in states:
            raise ValueError(f"duplicate registry entry {node}")
        fields = {}
        for key, value in re.findall(r"^- \*\*([^*]+)\*\*:[ \t]*(.*)$", block, re.MULTILINE):
            if key in fields:
                raise ValueError(f"{node} has duplicate {key} fields")
            fields[key] = value
        state = re.match(r"^`([a-z]+)`(?:\s|$)", fields.get("State", ""))
        if not state or state[1] not in STATES:
            raise ValueError(f"missing or invalid state for {node}")
        states[node] = state[1]
        for kind in (HARD, EVIDENCE):
            key = f"{kind} prerequisites"
            if kind == EVIDENCE and key not in fields:
                continue
            value = fields.get(key, "")
            if value.strip() == "None":
                continue
            parents = re.findall(r"\bN\d+\b", value)
            if not parents or len(set(parents)) != len(parents) or not set(parents) <= NODES:
                raise ValueError(f"missing or invalid {key} for {node}: {value}")
            edges.update((kind, parent, node) for parent in parents)
    check_nodes("registry", set(states))
    return states, edges


def check(text):
    drawn = diagram(section(text, 2))
    states, listed = registry(section(text, 4))
    if drawn != listed:
        changes = []
        for kind, parent, child in sorted(drawn ^ listed):
            missing = "registry" if (kind, parent, child) in drawn else "diagram"
            changes.append(f"{kind} {parent} -> {child} missing from {missing}")
        raise ValueError("\n".join(changes))

    # Evidence may flow both ways, even when only one side needs code first.
    parents = {node: set() for node in NODES}
    for kind, parent, child in drawn:
        if kind == HARD:
            parents[child].add(parent)
    try:
        order = list(TopologicalSorter(parents).static_order())
    except CycleError as exc:
        raise ValueError(f"hard dependency cycle: {' -> '.join(exc.args[1])}") from exc
    needed = {"N21"}
    for node in reversed(order):
        if node in needed:
            needed.update(parents[node])
    if needed != NODES:
        raise ValueError(f"no hard path to N21 from {sorted(NODES - needed)}")

    accepted = {key for key, state in states.items() if state == "accepted"}
    if "N00" not in accepted:
        raise ValueError("N00 must be accepted")
    for node in sorted(accepted):
        required = NODES - {"N21"} if node == "N21" else parents[node]
        if required - accepted:
            raise ValueError(f"{node} accepted before {sorted(required - accepted)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("roadmap", nargs="?", type=Path, default=ROADMAP)
    args = parser.parse_args()
    try:
        check(args.roadmap.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        print(f"Roadmap check failed: {exc}", file=sys.stderr)
        return 1
    print("Roadmap: N00–N21, prerequisites, hard paths and acceptance states agree.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
