"""Mutation tests for roadmap packet state and WPT ownership checks."""

from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

if __package__:
    from .check_packets import check_all, check_repo, patterns_overlap
else:
    from check_packets import check_all, check_repo, patterns_overlap

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT = Path(__file__).resolve().parent / "check_packets.py"


def make_packets(overrides: dict[str, dict] | None = None, *, extra: list[dict] | None = None) -> dict:
    base = [
        {
            "id": "CONF-LOOP",
            "title": "Standing conformance loop",
            "needs": [],
            "files": [],
            "wave": 3,
            "product_gate": "G6",
            "status": "planned",
            "owner": None,
            "branch": None,
            "base_commit": None,
            "receipt": None,
            "blocker": None,
            "old_nodes": ["N01", "N21"],
        },
        {
            "id": "PKT-A",
            "title": "Packet A",
            "needs": [],
            "files": ["crates/ae-demo/src/a.rs"],
            "wave": 0,
            "product_gate": "G1",
            "status": "ready",
            "owner": None,
            "branch": None,
            "base_commit": None,
            "receipt": None,
            "blocker": None,
            "old_nodes": ["N00"],
        },
        {
            "id": "PKT-B",
            "title": "Packet B",
            "needs": ["PKT-A"],
            "files": ["crates/ae-demo/src/b.rs"],
            "wave": 1,
            "product_gate": "G1",
            "status": "planned",
            "owner": None,
            "branch": None,
            "base_commit": None,
            "receipt": None,
            "blocker": None,
            "old_nodes": ["N00"],
        },
    ]
    if extra:
        base.extend(extra)
    if overrides:
        for packet in base:
            if packet["id"] in overrides:
                packet.update(overrides[packet["id"]])
    return {
        "schema": "aux-engine/roadmap/packets/1",
        "roadmap_sha256": "0" * 64,
        "packet_count": len(base),
        "old_node_mapping": {"PKT": ["N00"]},
        "old_ids": {},
        "packets": base,
    }


def make_owners(
    *,
    included: dict[str, str] | None = None,
    css: dict[str, str] | None = None,
    excluded: list[str] | None = None,
) -> dict:
    return {
        "schema": "aux-engine/roadmap/wpt-owners/1",
        "wpt_revision": "a" * 40,
        "excluded_directories": excluded if excluded is not None else ["topics"],
        "included_directories": included if included is not None else {"dom": "PKT-A", "css": "CONF-LOOP"},
        "css_directories": css if css is not None else {"css/css-grid": "PKT-B"},
    }


def validate(
    packets: dict | None = None,
    owners: dict | None = None,
    *,
    expected_included: set[str] | None = None,
    expected_excluded: set[str] | None = None,
    expected_css: set[str] | None = None,
) -> None:
    check_all(
        packets if packets is not None else make_packets(),
        owners if owners is not None else make_owners(),
        expected_included=expected_included if expected_included is not None else {"dom", "css"},
        expected_excluded=expected_excluded if expected_excluded is not None else {"topics"},
        expected_css=expected_css,
    )


class PacketChecksTests(unittest.TestCase):
    def test_repo_files_pass(self):
        check_repo(REPO_ROOT)

    def test_valid_fixture_passes(self):
        validate(expected_css={"css/css-grid"})

    def test_unknown_need_fails(self):
        packets = make_packets({"PKT-B": {"needs": ["NO-SUCH-ID"]}})
        with self.assertRaisesRegex(ValueError, "unknown prerequisite"):
            validate(packets=packets)

    def test_cycle_fails(self):
        packets = make_packets({"PKT-A": {"needs": ["PKT-B"]}, "PKT-B": {"needs": ["PKT-A"]}})
        with self.assertRaisesRegex(ValueError, "dependency cycle"):
            validate(packets=packets)

    def test_three_node_cycle_fails(self):
        packets = make_packets(
            {"PKT-A": {"needs": ["PKT-C"]}},
            extra=[
                {
                    "id": "PKT-C",
                    "title": "Packet C",
                    "needs": ["PKT-B"],
                    "files": ["crates/ae-demo/src/c.rs"],
                    "wave": 2,
                    "product_gate": "G1",
                    "status": "planned",
                    "owner": None,
                    "branch": None,
                    "base_commit": None,
                    "receipt": None,
                    "blocker": None,
                    "old_nodes": ["N00"],
                }
            ],
        )
        with self.assertRaisesRegex(ValueError, "dependency cycle"):
            validate(packets=packets)

    def test_double_owner_exact_and_glob_fail(self):
        for files_b in (
            ["crates/ae-demo/src/a.rs"],
            ["crates/ae-demo/**"],
            ["crates/ae-demo/src/*"],
            ["crates/ae-demo/src/a*.rs"],
        ):
            with self.subTest(files_b=files_b):
                packets = make_packets(
                    {
                        "PKT-A": {"status": "active", "owner": "alice", "branch": "packet/pkt-a"},
                        "PKT-B": {
                            "status": "active",
                            "owner": "bob",
                            "branch": "packet/pkt-b",
                            "files": files_b,
                        },
                    }
                )
                with self.assertRaisesRegex(ValueError, "overlapping file ownership"):
                    validate(packets=packets)

    def test_done_owner_conflicts_with_active_owner(self):
        packets = make_packets(
            {
                "PKT-A": {
                    "status": "done",
                    "owner": "alice",
                    "branch": "packet/pkt-a",
                    "receipt": "evidence/a.json",
                },
                "PKT-B": {
                    "status": "active",
                    "owner": "bob",
                    "branch": "packet/pkt-b",
                    "files": ["crates/ae-demo/src/a.rs"],
                },
            }
        )
        with self.assertRaisesRegex(ValueError, "overlapping file ownership"):
            validate(packets=packets)

    def test_non_overlapping_and_exempt_owners_pass(self):
        packets = make_packets(
            {
                "PKT-A": {
                    "status": "active",
                    "owner": "alice",
                    "branch": "packet/pkt-a",
                    "files": ["crates/ae-renderer/**", "!crates/ae-renderer/src/page.rs"],
                },
                "PKT-B": {
                    "status": "active",
                    "owner": "bob",
                    "branch": "packet/pkt-b",
                    "files": ["crates/ae-renderer/src/page.rs"],
                },
            },
            extra=[
                {
                    "id": "SEC-03",
                    "title": "S3",
                    "needs": [],
                    "files": ["as named in Annex S"],
                    "wave": 0,
                    "product_gate": "G1",
                    "status": "active",
                    "owner": "s3",
                    "branch": "packet/sec-03",
                    "base_commit": "abc",
                    "receipt": None,
                    "blocker": None,
                    "old_nodes": ["N20"],
                },
                {
                    "id": "SEC-04",
                    "title": "S4",
                    "needs": [],
                    "files": ["as named in Annex S"],
                    "wave": 0,
                    "product_gate": "G1",
                    "status": "active",
                    "owner": "s4",
                    "branch": "packet/sec-04",
                    "base_commit": "abc",
                    "receipt": None,
                    "blocker": None,
                    "old_nodes": ["N20"],
                },
            ],
        )
        validate(packets=packets)

    def test_glob_semantics(self):
        self.assertTrue(patterns_overlap("tools/ci/**", "tools/ci/check_packets.py"))
        self.assertFalse(patterns_overlap("crates/ae-demo/src/*", "crates/ae-demo/src/sub/a.rs"))
        self.assertFalse(patterns_overlap("crates/ae-net/client.rs", "crates/ae-net-foo/client.rs"))
        self.assertTrue(patterns_overlap("tools/conformance/wpt_compare.*", "tools/conformance/wpt_compare.py"))

    def test_done_verified_dropped_without_receipt_fail(self):
        for status in ("done", "verified", "dropped"):
            with self.subTest(status=status):
                packets = make_packets({"PKT-A": {"status": status, "receipt": None}})
                with self.assertRaisesRegex(ValueError, "requires a receipt"):
                    validate(packets=packets)

    def test_blocked_without_blocker_and_active_without_claim_fail(self):
        with self.assertRaisesRegex(ValueError, "requires a blocker"):
            validate(packets=make_packets({"PKT-A": {"status": "blocked", "blocker": None}}))
        with self.assertRaisesRegex(ValueError, "requires owner and branch"):
            validate(packets=make_packets({"PKT-A": {"status": "active", "owner": None, "branch": None}}))

    def test_verified_before_dependency_fails(self):
        packets = make_packets({"PKT-B": {"status": "verified", "receipt": "evidence/b.json"}})
        with self.assertRaisesRegex(ValueError, "verified before"):
            validate(packets=packets)

    def test_scope_field_rejected(self):
        packets = make_packets()
        packets["packets"][0]["scope"] = "must not be stored"
        with self.assertRaisesRegex(ValueError, "must not include 'scope'"):
            validate(packets=packets)

    def test_unowned_included_wpt_dir_fails(self):
        with self.assertRaisesRegex(ValueError, "unowned WPT directories"):
            validate(owners=make_owners(included={"dom": "PKT-A"}))

    def test_excluded_dir_in_included_owners_fails(self):
        with self.assertRaisesRegex(ValueError, "unexpected WPT directories"):
            validate(owners=make_owners(included={"dom": "PKT-A", "css": "CONF-LOOP", "topics": "PKT-A"}))

    def test_unknown_owner_packet_in_wpt_owners_fails(self):
        with self.assertRaisesRegex(ValueError, "unknown packet"):
            validate(owners=make_owners(included={"dom": "NO-PKT", "css": "CONF-LOOP"}))

    def test_unowned_css_dir_fails(self):
        with self.assertRaisesRegex(ValueError, "unowned css/\\* directories"):
            validate(
                owners=make_owners(css={}),
                expected_css={"css/css-grid"},
            )

    def test_cli_fails_on_missing_css_dir_when_required(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "docs" / "roadmap").mkdir(parents=True)
            (root / "evidence" / "moonshot05" / "conformance").mkdir(parents=True)
            (root / ".corpora" / "wpt" / "css" / "css-grid").mkdir(parents=True)
            (root / ".corpora" / "wpt" / "css" / "css-flexbox").mkdir(parents=True)
            (root / "wpt-exclusions.toml").write_text(
                'schema_version = 1\n\n[[exclusion]]\ndirectory = "topics"\nreason = "ad-tech"\n',
                encoding="utf-8",
            )
            (root / "evidence" / "moonshot05" / "conformance" / "wpt-denominator.json").write_text(
                json.dumps(
                    {
                        "included": {"directories": ["css", "dom"]},
                        "exclusions": {"excluded_directories": ["topics"]},
                    }
                ),
                encoding="utf-8",
            )
            (root / "docs" / "roadmap" / "packets.json").write_text(
                json.dumps(make_packets()), encoding="utf-8"
            )
            (root / "docs" / "roadmap" / "wpt-owners.json").write_text(
                json.dumps(make_owners()), encoding="utf-8"
            )
            proc = subprocess.run(
                [sys.executable, "-B", str(SCRIPT), "--repo-root", str(root), "--require-wpt-css"],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("css/css-flexbox", proc.stderr)

    def test_cli_fails_on_seeded_cycle_double_owner_and_missing_receipt(self):
        real_packets = json.loads((REPO_ROOT / "docs" / "roadmap" / "packets.json").read_text(encoding="utf-8"))
        real_owners = json.loads((REPO_ROOT / "docs" / "roadmap" / "wpt-owners.json").read_text(encoding="utf-8"))

        def reset_states(packets: dict) -> None:
            for packet in packets["packets"]:
                packet.update({"status": "planned", "owner": None, "branch": None, "receipt": None, "blocker": None})

        cases = [
            (
                "cycle",
                lambda p, o: (
                    reset_states(p),
                    p["packets"][0].__setitem__("needs", [p["packets"][1]["id"]]),
                    p["packets"][1].__setitem__("needs", [p["packets"][0]["id"]]),
                ),
                "dependency cycle",
            ),
            (
                "double-owner",
                lambda p, o: (
                    reset_states(p),
                    p["packets"][1].update({"status": "active", "owner": "x", "branch": "packet/x", "files": ["a.rs"]}),
                    p["packets"][2].update({"status": "active", "owner": "y", "branch": "packet/y", "files": ["a.rs"]}),
                ),
                "overlapping file ownership",
            ),
            (
                "done-no-receipt",
                lambda p, o: (
                    reset_states(p),
                    p["packets"][0].update({"status": "done", "receipt": None}),
                ),
                "requires a receipt",
            ),
            (
                "unowned-wpt",
                lambda p, o: o["included_directories"].pop("dom"),
                "unowned WPT directories",
            ),
        ]
        for name, mutate, expected in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                packets = deepcopy(real_packets)
                for packet in packets["packets"]:
                    if packet["id"] in ("PROG-01", "PROG-02"):
                        packet.update({"status": "verified", "receipt": f"verified:{packet['id'].lower()}"})
                owners = deepcopy(real_owners)
                mutate(packets, owners)
                packets_path = root / "packets.json"
                owners_path = root / "wpt-owners.json"
                packets_path.write_text(json.dumps(packets), encoding="utf-8")
                owners_path.write_text(json.dumps(owners), encoding="utf-8")
                proc = subprocess.run(
                    [
                        sys.executable,
                        "-B",
                        str(SCRIPT),
                        "--repo-root",
                        str(REPO_ROOT),
                        "--packets",
                        str(packets_path),
                        "--wpt-owners",
                        str(owners_path),
                    ],
                    capture_output=True,
                    text=True,
                )
                self.assertNotEqual(proc.returncode, 0, msg=f"{name} unexpectedly passed")
                self.assertIn(expected, proc.stderr)

    def test_prog_01_and_prog_02_verified_passes(self):
        real_packets = json.loads((REPO_ROOT / "docs" / "roadmap" / "packets.json").read_text(encoding="utf-8"))
        real_owners = json.loads((REPO_ROOT / "docs" / "roadmap" / "wpt-owners.json").read_text(encoding="utf-8"))
        denominator = json.loads(
            (REPO_ROOT / "evidence" / "moonshot05" / "conformance" / "wpt-denominator.json").read_text(encoding="utf-8")
        )
        for packet in real_packets["packets"]:
            if packet["id"] in ("PROG-01", "PROG-02"):
                packet.update({"status": "verified", "receipt": f"verified:{packet['id'].lower()}"})
        check_all(
            real_packets,
            real_owners,
            expected_included=set(denominator["included"]["directories"]),
            expected_excluded=set(denominator["exclusions"]["excluded_directories"]),
        )


if __name__ == "__main__":
    unittest.main()
