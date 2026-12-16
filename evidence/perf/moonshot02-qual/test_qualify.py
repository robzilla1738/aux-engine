#!/usr/bin/env python3
"""Unit tests for Moonshot 02 Node Q timing and 1-hour 12-tab soak harness."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from fixture_server import LocalFixtureContext, ServerRequestRecord
import qualify


class Moonshot02QualTests(unittest.TestCase):
    def test_local_fixture_server_serves_routes_and_records_server_ms(self) -> None:
        with LocalFixtureContext() as fx:
            for route in ["/", "/page-2", "/page-3", "/forms", "/progressive", "/warm?trial=0&total=3", "/warm-end", "/style.css", "/app.js", "/pixel.png"]:
                with urllib.request.urlopen(f"{fx.base_url}{route}", timeout=5) as resp:
                    self.assertEqual(resp.status, 200)
                    body = resp.read()
                    self.assertGreater(len(body), 0)
            records = fx.server.get_records_since(0.0)
            self.assertEqual(len(records), 10)
            self.assertTrue(all(r.server_ms >= 0.0 for r in records))

    def test_warm_chain_script_and_timing_extraction_separate_dns_server_engine(self) -> None:
        script = qualify.build_warm_local_chain_script("http://127.0.0.1:9999", 30)
        self.assertIn("type http://127.0.0.1:9999/warm?trial=0&total=30", script)
        self.assertIn("click_link WarmNext1", script)
        self.assertIn("click_link WarmNext29", script)
        self.assertIn("click_link WarmDone", script)
        self.assertTrue(script.endswith("close\n"))

        records = [
            ServerRequestRecord(path=f"/warm?trial={i}&total=30", started_mono_s=100.0 + i * 0.05, server_ms=2.0, status=200)
            for i in range(30)
        ]
        records.append(ServerRequestRecord(path="/warm-end", started_mono_s=100.0 + 30 * 0.05, server_ms=1.0, status=200))

        trials = qualify.extract_warm_chain_trials(records, 30, dns_ms=0.5)
        self.assertEqual(len(trials), 30)
        self.assertTrue(all(t["ok"] for t in trials))
        summary = qualify.summarize_timings(trials)
        self.assertEqual(summary["passedCount"], 30)
        self.assertAlmostEqual(summary["totalMs"]["p50"], 50.0, places=1)
        self.assertAlmostEqual(summary["dnsMs"]["p50"], 0.5, places=1)
        self.assertAlmostEqual(summary["serverMs"]["p50"], 2.0, places=1)
        self.assertAlmostEqual(summary["engineMs"]["p50"], 47.5, places=1)

    def test_soak_script_opens_12_tabs_and_schedules_100_plus_ops(self) -> None:
        script, ops = qualify.build_soak_script("http://127.0.0.1:9999", duration_secs=3600, target_tabs=12, min_ops=100)
        self.assertGreaterEqual(ops, 100)
        self.assertEqual(script.count("key Cmd+t"), 11)
        self.assertIn("click_back", script)
        self.assertTrue(script.endswith("close\n"))

        with self.assertRaises(ValueError):
            qualify.build_soak_script("http://127.0.0.1:9999", 3600, target_tabs=4, min_ops=100)
        with self.assertRaises(ValueError):
            qualify.build_soak_script("http://127.0.0.1:9999", 3600, target_tabs=12, min_ops=50)

    def test_soak_drift_gate_passes_stable_footprint_and_catches_leak_and_short_runs(self) -> None:
        # 1. Stable 1-hour (3600s) soak: RSS stays ~310 MB -> PASS.
        stable_samples = [
            {"t_mono_s": float(t), "rss_mb": 310.0 + (t % 5), "renderer_procs": 2, "cum_cpu_secs": t * 0.05}
            for t in range(0, 3601, 10)
        ]
        ok = qualify.compute_soak_drift(
            stable_samples,
            crashes=0,
            returncode=0,
            close_reason="user-closed",
            tabs_opened=12,
            operations_executed=140,
        )
        self.assertTrue(ok["passed"], ok)
        self.assertEqual(ok["comparisonWindowSecs"], 600.0)
        self.assertLess(ok["rssDriftPct"], 5.0)

        # 2. Leaking 1-hour soak: RSS climbs from 300 MB -> 450 MB (+50%) -> FAIL.
        leaking_samples = [
            {"t_mono_s": float(t), "rss_mb": 300.0 + (t / 3600.0) * 150.0, "renderer_procs": 3, "cum_cpu_secs": t * 0.1}
            for t in range(0, 3601, 10)
        ]
        leak = qualify.compute_soak_drift(
            leaking_samples,
            crashes=0,
            returncode=0,
            close_reason="user-closed",
            tabs_opened=12,
            operations_executed=140,
        )
        self.assertFalse(leak["passed"])
        self.assertTrue(any(r.startswith("rss-drift-exceeded:") for r in leak["failureReasons"]))

        # 3. Rejects crash, timeout close_reason, <12 tabs, and <100 ops.
        bad = qualify.compute_soak_drift(
            stable_samples,
            crashes=1,
            returncode=1,
            close_reason="timeout",
            tabs_opened=8,
            operations_executed=40,
        )
        self.assertFalse(bad["passed"])
        self.assertIn("crashes:1", bad["failureReasons"])
        self.assertIn("bad-close-reason:timeout", bad["failureReasons"])
        self.assertIn("tabs-below-12:8", bad["failureReasons"])
        self.assertIn("ops-below-100:40", bad["failureReasons"])

    def test_resolve_binary_and_strip_private_paths(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            app_dir = Path(td) / "Aux Engine Preview.app"
            exe = app_dir / "Contents" / "MacOS" / "Aux Engine Preview"
            exe.parent.mkdir(parents=True)
            exe.write_text("#!/bin/sh\n", encoding="utf-8")
            self.assertEqual(qualify.resolve_binary(str(app_dir)), exe.resolve())

        users_prefix = "/" + "Users" + "/"
        volumes_prefix = "/" + "Volumes" + "/"
        dirty = {
            "path": f"{users_prefix}alice/work/file.png",
            "nested": [f"{volumes_prefix}Disk/build/app"],
        }
        cleaned = json.dumps(qualify.strip_private_paths(dirty))
        self.assertNotIn(users_prefix, cleaned)
        self.assertNotIn(volumes_prefix, cleaned)


if __name__ == "__main__":
    unittest.main()
