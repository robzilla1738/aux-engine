#!/usr/bin/env python3
"""Tests for the 100-site lab preflight/runner receipt."""

from __future__ import annotations

import json
import stat
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import run_100_site_lab as lab  # noqa: E402


def write_executable(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


FAKE_CHROME = """\
#!/usr/bin/env python3
import sys
from pathlib import Path
args = sys.argv[1:]
if "--version" in args:
    print("Google Chrome for Testing 1.2.3")
    raise SystemExit(0)
for arg in args:
    if arg.startswith("--screenshot="):
        Path(arg.split("=", 1)[1]).write_bytes(b"\\x89PNG\\r\\n\\x1a\\nfake")
raise SystemExit(0)
"""

FAKE_CRASHING_CHROME = """\
#!/usr/bin/env python3
import os, signal, sys
args = sys.argv[1:]
if "--version" in args:
    print("Google Chrome for Testing 1.2.3")
    raise SystemExit(0)
os.kill(os.getpid(), signal.SIGABRT)
"""

FAKE_HEADLESS = """\
#!/usr/bin/env python3
import json, sys
from pathlib import Path
args = sys.argv[1:]
if not args or args[0] != "render":
    raise SystemExit(2)
png = Path(args[2])
png.write_bytes(b"\\x89PNG\\r\\n\\x1a\\nfake")
if "--report" in args:
    Path(args[args.index("--report") + 1]).write_text(json.dumps({"schema": 1, "error": ""}), encoding="utf-8")
print("rendered")
"""

FAKE_NODE = """\
#!/usr/bin/env python3
import json, sys
from pathlib import Path
args = sys.argv[1:]
if "--version" in args:
    print("v25.6.1")
    raise SystemExit(0)
evidence = Path(args[args.index("--save-evidence") + 1])
label = args[args.index("--label") + 1]
evidence.parent.mkdir(parents=True, exist_ok=True)
rows = [{"rank": i, "id": f"site-{i}", "url": f"https://site-{i}.example", "priority": i <= 20} for i in range(1, 101)]
evidence.write_text(json.dumps({
    "schema": "aux-engine/compat-lab-report@1",
    "runLabel": label,
    "engineSha": "a" * 40,
    "chromeVersion": "1.2.3",
    "metrics": {
        "totalSites": 100,
        "chromeNetworkAvailable": 80,
        "meaningfulRendersDesktop": 70,
        "meaningfulRendersNarrow": 71,
        "recognizablyCorrectDesktop": 60,
        "recognizablyCorrectNarrow": 61,
        "priorityMeaningfulDesktop": 15,
        "priorityRecognizableDesktop": 12,
        "crashes": 0,
        "timeouts": 1,
    },
    "sites": rows,
}, indent=2, sort_keys=True) + "\\n", encoding="utf-8")
print("fake live lab complete")
"""


class Fixture:
    def __init__(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name).resolve()
        self.repo = self.root / "repo"
        self.repo.mkdir()
        sites = [
            {"rank": index, "id": f"site-{index}", "url": f"https://site-{index}.example", "priority": index <= 20}
            for index in range(1, 101)
        ]
        evidence_dir = self.repo / "evidence" / "compat-lab"
        evidence_dir.mkdir(parents=True)
        (evidence_dir / "corpus-100.json").write_text(
            json.dumps({"version": "2026-12-15", "sites": sites}), encoding="utf-8"
        )
        (evidence_dir / "moonshot02-rc2-100-2026-12-17.json").write_text(
            json.dumps(
                {
                    "schema": "aux-engine/compat-lab-report@1",
                    "runLabel": "moonshot02-rc2-100",
                    "engineSha": "63f3e5bc8283b8e5c60413a01ddf710440bf290f",
                    "chromeVersion": "160.0.8195.7",
                    "generatedAt": "2026-12-17T11:31:00.947Z",
                    "metrics": {
                        "totalSites": 100,
                        "chromeNetworkAvailable": 87,
                        "meaningfulRendersDesktop": 80,
                        "recognizablyCorrectDesktop": 68,
                        "priorityRecognizableDesktop": 13,
                        "crashes": 0,
                        "timeouts": 1,
                    },
                },
                indent=2,
                sort_keys=True,
            ),
            encoding="utf-8",
        )
        (self.repo / "corpus-pins.toml").write_text(
            '[oracle.chrome-for-testing]\nversion = "1.2.3"\n', encoding="utf-8"
        )
        (self.repo / "tools" / "compat" / "fixtures" / "pages").mkdir(parents=True)
        (self.repo / "tools" / "compat" / "fixtures" / "pages" / "article.html").write_text(
            "<html><body>article</body></html>", encoding="utf-8"
        )
        (self.repo / "tools" / "compat" / "live-lab.ts").write_text("// fake runner\n", encoding="utf-8")
        chrome_path = lab.chrome_binary_path(self.repo, "1.2.3")
        write_executable(chrome_path, FAKE_CHROME)
        write_executable(self.repo / "target" / "debug" / "ae-shell-headless", FAKE_HEADLESS)
        self.node = self.root / "fake-node"
        write_executable(self.node, FAKE_NODE)

    def cleanup(self) -> None:
        self._tmp.cleanup()


def network_ok(_sites):
    return {
        "ok": True,
        "hosts_checked": [{"host": "site-1.example", "dns_ok": True, "tcp_443_ok": True}],
        "reason": None,
    }


def network_down(_sites):
    return {
        "ok": False,
        "hosts_checked": [{"host": "site-1.example", "dns_ok": False, "tcp_443_ok": False, "error": "dns:gaierror:offline"}],
        "reason": "no corpus host resolved and accepted TCP/443",
    }


def launch_ok(_binary, _repo):
    return {
        "ok": True,
        "timed_out": False,
        "exit": 0,
        "signal": None,
        "output_present": True,
        "stderr_tail": "",
    }


class LabRunnerTest(unittest.TestCase):
    def setUp(self) -> None:
        self.fixture = Fixture()
        self.addCleanup(self.fixture.cleanup)

    def run_lab(self, **overrides):
        params = {
            "label": "test-label",
            "out_evidence": self.fixture.repo / "evidence" / "moonshot05" / "conformance" / "100-site-lab-test.json",
            "out_dir": self.fixture.repo / "target" / "conformance" / "100-site-lab" / "test-label",
            "node_bin": str(self.fixture.node),
            "network_probe": network_ok,
            "chrome_launch_probe": launch_ok,
        }
        params.update(overrides)
        return lab.run_lab(self.fixture.repo, **params)

    def test_full_preflight_runs_live_lab_and_records_evidence(self) -> None:
        receipt, exit_code = self.run_lab()
        self.assertEqual(exit_code, 0)
        self.assertEqual(receipt["status"], "ran")
        self.assertEqual(receipt["blockers"], [])
        self.assertEqual(receipt["preflight"]["corpus"]["total_sites"], 100)
        self.assertTrue(receipt["preflight"]["chrome"]["matches_pin"])
        self.assertTrue(receipt["preflight"]["aux"]["local_fixture_smoke"]["ok"])
        self.assertEqual(receipt["preflight"]["baseline_last_measured"]["engine_sha"], "63f3e5bc8283b8e5c60413a01ddf710440bf290f")
        live_lab = receipt["live_lab"]
        self.assertTrue(live_lab["ok"])
        self.assertEqual(live_lab["command"][0], "tools/compat/live-lab.ts")
        self.assertIn("--label", live_lab["command"])
        self.assertNotIn("--timeout-ms", live_lab["command"])
        self.assertNotIn("--concurrency", live_lab["command"])
        self.assertEqual(live_lab["evidence"]["metrics"]["totalSites"], 100)
        self.assertEqual(len(live_lab["evidence"]["sha256"]), 64)
        text = json.dumps(receipt, indent=2, sort_keys=True)
        self.assertNotIn(str(self.fixture.root), text)
        # Running the same inputs twice yields a byte-identical receipt.
        receipt_again, exit_again = self.run_lab()
        self.assertEqual(exit_again, 0)
        self.assertEqual(text, json.dumps(receipt_again, indent=2, sort_keys=True))

    def test_blocked_host_emits_explicit_receipt_and_never_runs_live_lab(self) -> None:
        def crashing_launch(binary, repo):
            return {
                "ok": False,
                "timed_out": False,
                "exit": -6,
                "signal": "SIGABRT",
                "output_present": False,
                "stderr_tail": "",
            }

        receipt, exit_code = self.run_lab(
            preflight_only=True,
            network_probe=network_down,
            chrome_launch_probe=crashing_launch,
        )
        self.assertEqual(exit_code, 2)
        self.assertEqual(receipt["status"], "blocked")
        self.assertIsNone(receipt["live_lab"])
        codes = [blocker["code"] for blocker in receipt["blockers"]]
        self.assertEqual(codes, ["chrome-launch-failed", "network-unreachable"])
        self.assertEqual(receipt["preflight"]["chrome"]["launch"]["signal"], "SIGABRT")
        text = json.dumps(receipt, indent=2, sort_keys=True)
        self.assertNotIn(str(self.fixture.root), text)

    def test_missing_chrome_binary_is_a_blocker(self) -> None:
        chrome = lab.chrome_binary_path(self.fixture.repo, "1.2.3")
        chrome.unlink()
        receipt, exit_code = self.run_lab(preflight_only=True)
        self.assertEqual(exit_code, 2)
        self.assertEqual(receipt["status"], "blocked")
        codes = [blocker["code"] for blocker in receipt["blockers"]]
        self.assertIn("chrome-binary-missing", codes)
        self.assertNotIn("chrome-pin-missing", codes)

    def test_cli_blocked_receipt_exit_code(self) -> None:
        out = self.fixture.root / "receipt.json"
        # Force a deterministic blocked path without touching the host network
        # by giving an invalid repo root with no corpus/pins.
        empty_repo = self.fixture.root / "empty"
        empty_repo.mkdir()
        code = lab.main(
            [
                "--repo-root",
                str(empty_repo),
                "--out-receipt",
                str(out),
                "--preflight-only",
                "--node-bin",
                str(self.fixture.node),
            ]
        )
        self.assertEqual(code, 2)
        receipt = json.loads(out.read_text(encoding="utf-8"))
        self.assertEqual(receipt["status"], "blocked")
        codes = {blocker["code"] for blocker in receipt["blockers"]}
        self.assertIn("corpus-missing", codes)
        self.assertIn("chrome-pin-missing", codes)

    def test_count_evidence_sites_never_counts_broken_or_unattributed_sites_as_pass(self) -> None:
        sys.path.insert(0, str(HERE.parent / "evidence"))
        import receipt as receipt_v2

        doc = {
            "metrics": {"totalSites": 6, "crashes": 1, "timeouts": 1},
            "sites": [
                {"overallStatus": "recognizably-correct", "desktop": {}, "narrow": {}},
                {"overallStatus": "meaningful-degraded", "desktop": {}, "narrow": {}},
                {"overallStatus": "non-meaningful-png", "desktop": {}, "narrow": {}},
                {"overallStatus": "failed", "desktop": {}, "narrow": {}},
                {"overallStatus": "challenge-blocked", "desktop": {}, "narrow": {}},
                {
                    "overallStatus": "failed",
                    "desktop": {"auxFailureCategory": "engine-crash"},
                    "narrow": {"auxFailureCategory": "engine-timeout"},
                },
            ],
        }
        counts = lab.count_evidence_sites(doc, receipt_v2)
        self.assertEqual(counts["pass"], 1)
        self.assertEqual(counts["fail"], 3)
        self.assertEqual(counts["skip"], 1)
        self.assertEqual(counts["crash"], 1)
        self.assertEqual(counts["timeout"], 0)
        self.assertEqual(counts["total"], 6)

        no_sites = {"metrics": {"totalSites": 100, "crashes": 2, "timeouts": 3}}
        fallback = lab.count_evidence_sites(no_sites, receipt_v2)
        self.assertEqual(fallback["pass"], 0)
        self.assertEqual(fallback["crash"], 2)
        self.assertEqual(fallback["timeout"], 3)
        self.assertEqual(fallback["unrun"], 95)
        self.assertEqual(fallback["total"], 100)


if __name__ == "__main__":
    unittest.main()
