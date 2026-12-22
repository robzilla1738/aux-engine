"""Mutation tests for the execution graph and milestone registry."""

import unittest

if __package__:
    from .check_roadmap import check
else:
    from check_roadmap import check


def roadmap(*, extra=(), omit=(), accepted=("N00",)):
    nodes = [f"N{i:02d}" for i in range(22)]
    hard = [(a, b) for a, b in zip(nodes, nodes[1:]) if (a, b) not in omit]
    hard.extend([("N01", "N03"), ("N01", "N04"), *extra])
    evidence = [("N01", "N03"), ("N01", "N04"), ("N05", "N06"), ("N06", "N05")]
    lines = ["## 2. Graph", "```mermaid", "flowchart TD"]
    lines.extend(f'  {node}["{node}: task"]' for node in nodes)
    lines.extend(f"  {a} --> {b}" for a, b in hard)
    lines.extend(f"  {a} -. evidence .-> {b}" for a, b in evidence)
    lines.extend(["```", "## 3. Requirements", "## 4. Registry"])
    for node in nodes:
        state = "accepted" if node in accepted else "verified"
        lines.extend([f"### {node} — task", f"- **State**: `{state}` (checkpoint)"])
        if state == "verified":
            lines.append("- **Live caller**: `crates/ae-embed/src/lib.rs`")
        for kind, edges in [("Implementation", hard), ("Acceptance", evidence)]:
            names = ", ".join(f"`{a}`" for a, b in edges if b == node)
            if kind == "Implementation" or names:
                lines.append(f"- **{kind} prerequisites**: {names or 'None'}")
    return "\n".join(lines)


class RoadmapTests(unittest.TestCase):
    def mutation(self, old, new, error):
        source = roadmap()
        self.assertIn(old, source)
        with self.assertRaisesRegex(ValueError, error):
            check(source.replace(old, new, 1))

    def test_mutual_evidence_does_not_block_acceptance(self):
        check(roadmap(accepted=[f"N{i:02d}" for i in range(6)]))

    def test_all_accepted(self):
        check(roadmap(accepted=[f"N{i:02d}" for i in range(22)]))

    def test_missing_and_extra_edges(self):
        self.mutation("N01 --> N03", "", "Implementation N01 -> N03 missing from diagram")
        self.mutation("N06 -. evidence .-> N05", "", "Acceptance N06 -> N05 missing from diagram")
        self.mutation("N00 --> N01", "N00 --> N01\nN00 --> N02", "missing from registry")

    def test_changing_edge_kind_is_a_mismatch(self):
        self.mutation("N18 --> N19", "N18 -.-> N19", "Acceptance N18 -> N19")

    def test_missing_duplicate_and_unknown_nodes(self):
        self.mutation('N08["N08: task"]', "", "diagram must list")
        self.mutation('N08["N08: task"]', 'N07["N07: task"]', "duplicate")
        self.mutation("### N08", "### N07", "duplicate registry")
        self.mutation("### N08", "### N99", "registry must list")

    def test_malformed_diagram_cannot_silently_drop_an_edge(self):
        self.mutation("N00 --> N01", "N00 => N01", "unrecognized Mermaid line")
        self.mutation("N00 --> N01", "N00 --> N01\nN00 --> N01", "duplicate edge")

    def test_registry_cannot_repeat_or_misclassify_evidence(self):
        field = "Acceptance prerequisites**: `N01`"
        self.mutation(field, field + ", `N01`", "invalid Acceptance")
        self.mutation(field, "Notes**: `N01`", "Acceptance N01 -> N03 missing from registry")
        self.mutation(field, "Acceptance prerequisites**: `N99`", "invalid Acceptance")

    def test_state_and_prerequisite_fields(self):
        self.mutation("`accepted`", "accepted", "invalid state for N00")
        self.mutation("`accepted`", "`active`", "N00 must be accepted")
        self.mutation("`verified`", "`finished`", "invalid state for N01")
        self.mutation("Implementation prerequisites**: None", "Notes**: None",
                      "invalid Implementation")

    def test_consistent_hard_cycle(self):
        with self.assertRaisesRegex(ValueError, "hard dependency cycle"):
            check(roadmap(extra=[("N08", "N07")]))

    def test_evidence_is_not_a_hard_path_to_graduation(self):
        with self.assertRaisesRegex(ValueError, "no hard path to N21"):
            check(roadmap(omit=[("N05", "N06")]))

    def test_unaccepted_hard_parent(self):
        with self.assertRaisesRegex(ValueError, "N03 accepted before"):
            check(roadmap(accepted=["N00", "N01", "N03"]))

    def test_graduation_requires_every_prior_acceptance(self):
        with self.assertRaisesRegex(ValueError, "N21 accepted before"):
            check(roadmap(accepted=["N00", "N21"]))

    def test_verified_requires_non_test_live_caller(self):
        self.mutation("- **Live caller**: `crates/ae-embed/src/lib.rs`\n", "", "requires a Live caller field")
        self.mutation(
            "- **Live caller**: `crates/ae-embed/src/lib.rs`",
            "- **Live caller**: none — library, not integrated",
            "no Live caller path",
        )
        for test_path in (
            "crates/ae-layout/tests/geometry.rs",
            "crates/ae-testing/src/perf.rs",
            "crates/ae-js-vm/src/exec/media_extra_tests.rs",
        ):
            with self.subTest(test_path=test_path):
                self.mutation(
                    "- **Live caller**: `crates/ae-embed/src/lib.rs`",
                    f"- **Live caller**: `{test_path}`",
                    "only test caller",
                )

    def test_active_node_may_be_library_not_integrated(self):
        source = roadmap().replace(
            "### N01 — task\n- **State**: `verified` (checkpoint)\n- **Live caller**: `crates/ae-embed/src/lib.rs`",
            "### N01 — task\n- **State**: `active` (library, not integrated)\n- **Live caller**: none — library, not integrated",
            1,
        )
        check(source)


if __name__ == "__main__":
    unittest.main()
