#!/usr/bin/env python3
"""Unit and self-verification tests for the Node T / Q Preview CPU qualification harness."""

from __future__ import annotations

import json
import sys
import unittest
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import fixture_server  # noqa: E402
import qualify  # noqa: E402


class PreviewCpuQualificationTests(unittest.TestCase):
    def setUp(self) -> None:
        self.manifest = json.loads((HERE / "journeys-manifest.json").read_text(encoding="utf-8"))

    def test_manifest_covers_all_required_node_t_and_q_scenarios(self) -> None:
        self.assertEqual(self.manifest["schema"], "aux-engine/preview-cpu-journeys@1")
        self.assertEqual(
            self.manifest["baselineNodeBSha"],
            "d234bc14e96ea97393f27375b158c25908fd2c9b",
        )
        proto = self.manifest["qualificationProtocol"]
        self.assertEqual(proto["warmupSecs"], 15)
        self.assertEqual(proto["trialSecs"], 60)
        self.assertEqual(proto["trialsPerCondition"], 3)
        self.assertEqual(proto["soakDurationSecs"], 600)
        self.assertTrue(proto["alternatingOrder"])

        by_id = {s["id"]: s for s in self.manifest["scenarios"]}
        required_ids = [
            "static-new-tab",
            "settled-image-heavy-http",
            "static-unchanged-control",
            "live-withaux-home",
            "reduced-aux-trigger-fixture",
            "hidden-tab-behind-quiet-control",
            "minimized-window-quiet",
            "delayed-resources-and-finite-timer",
            "noop-raf-idle-check",
            "mutating-raf-animation",
            "finite-css-animation-settles",
            "infinite-css-scroll-and-sticky",
            "caret-typing-spa-zoom-resize",
            "unrelated-live-rust-lang",
        ]
        for sid in required_ids:
            self.assertIn(sid, by_id, f"Missing required scenario {sid}")

        # Verify live and reduced fixture are explicitly reported separately
        self.assertTrue(by_id["live-withaux-home"]["reportedSeparatelyFromFixture"])
        self.assertTrue(by_id["reduced-aux-trigger-fixture"]["reportedSeparatelyFromLive"])

        # Verify strict thresholds are preserved verbatim
        self.assertEqual(by_id["static-new-tab"]["gates"]["maxTreeCpuPct"], 1.0)
        self.assertEqual(by_id["settled-image-heavy-http"]["gates"]["maxTreeCpuPct"], 1.0)
        self.assertEqual(by_id["hidden-tab-behind-quiet-control"]["gates"]["maxTreeCpuPct"], 0.5)
        self.assertEqual(by_id["minimized-window-quiet"]["gates"]["maxTreeCpuPct"], 0.5)
        self.assertEqual(by_id["live-withaux-home"]["gates"]["maxTreeCpuPctIfActive"], 10.0)
        self.assertEqual(by_id["live-withaux-home"]["gates"]["minReductionVsBaselinePct"], 90.0)
        self.assertEqual(by_id["infinite-css-scroll-and-sticky"]["gates"]["min60HzOnTimePct"], 99.0)
        self.assertEqual(by_id["infinite-css-scroll-and-sticky"]["gates"]["maxInputP95Ms"], 50.0)

    def test_self_verify_catches_redundant_redraws_and_frozen_animations(self) -> None:
        res = qualify.run_self_verification(self.manifest)
        self.assertTrue(res["passed"])
        self.assertTrue(any("redundant-redraw-detected" in r for r in res["redundant_redraw_detected"]))
        self.assertTrue(any("frozen-animation-detected" in r for r in res["frozen_animation_detected"]))
        self.assertAlmostEqual(res["exited_worker_cpu_secs"], 7.0, places=5)

    def test_alternating_schedule_and_cputime_parser(self) -> None:
        sched = qualify.build_alternating_schedule(3)
        self.assertEqual(
            sched,
            [
                ("baseline", 1),
                ("candidate", 1),
                ("baseline", 2),
                ("candidate", 2),
                ("baseline", 3),
                ("candidate", 3),
            ],
        )
        self.assertAlmostEqual(qualify.parse_ps_cputime_secs("01:02.50"), 62.5, places=3)
        self.assertAlmostEqual(qualify.parse_ps_cputime_secs("1:02:03"), 3723.0, places=3)
        self.assertAlmostEqual(qualify.parse_ps_cputime_secs("1-00:00:10"), 86410.0, places=3)

    def test_hidden_tab_and_active_flagship_gates(self) -> None:
        by_id = {s["id"]: s for s in self.manifest["scenarios"]}

        hidden_fail = qualify.evaluate_trial_gate(
            by_id["hidden-tab-behind-quiet-control"],
            {"tree_cpu_pct": 0.9, "hidden_page_paints": 2, "restore_first_frame_ok": False},
        )
        self.assertFalse(hidden_fail["passed"])
        self.assertTrue(any("hidden_page_paints" in r for r in hidden_fail["reasons"]))
        self.assertIn("missing-immediate-restore-frame", hidden_fail["reasons"])

        hidden_pass = qualify.evaluate_trial_gate(
            by_id["hidden-tab-behind-quiet-control"],
            {"tree_cpu_pct": 0.15, "hidden_page_paints": 0, "restore_first_frame_ok": True},
        )
        self.assertTrue(hidden_pass["passed"])

        # Flagship active reduction gate: 100% baseline -> 6.5% candidate passes (>=90% reduction, <=10%)
        live_pass = qualify.evaluate_trial_gate(
            by_id["live-withaux-home"],
            {"tree_cpu_pct": 6.5, "visual_diff_detected": True, "active_frames_delta": 120},
            baseline_tree_cpu_pct=99.5,
        )
        self.assertTrue(live_pass["passed"])
        self.assertEqual(live_pass["motion_class"], "active-motion")

        # Flagship active reduction gate: 100% baseline -> 12.0% candidate FAILS
        live_fail = qualify.evaluate_trial_gate(
            by_id["live-withaux-home"],
            {"tree_cpu_pct": 12.0, "visual_diff_detected": True, "active_frames_delta": 120},
            baseline_tree_cpu_pct=99.5,
        )
        self.assertFalse(live_fail["passed"])

    def test_extract_cpu_trace_metrics_consumes_frozen_node_p_schema(self) -> None:
        self.assertEqual(qualify.CPU_TRACE_ENV_VAR, "AUX_CPU_TRACE_JSON")
        self.assertEqual(qualify.CPU_TRACE_SCHEMA, "aux-engine/cpu-trace@2")
        self.assertIn("aux-engine/cpu-trace@1", qualify.CPU_TRACE_SCHEMAS)
        frozen_sample = {
            "schema": "aux-engine/cpu-trace@1",
            "final_url": "https://withaux.com/",
            "viewport_pts": [1120, 760],
            "backing_scale": 2.0,
            "duration_ms": 60000,
            "wakeups": 64,
            "wake_reasons": {"animation": 60, "navigation": 4},
            "ticks_run": 64,
            "ticks_mutated": 2,
            "page_renders": 25,
            "incremental_renders": 0,
            "compositor_only_frames": 0,
            "full_fallbacks": 25,
            "fallback_reasons": {"external_image": 24, "first_frame": 1},
            "presents": 25,
            "hidden_paints": 3,
            "pixels_rasterized": 76384000,
            "pixels_uploaded": 76384000,
            "render_ms_p50": 680.0,
            "render_ms_p95": 740.0,
            "present_ms_p50": 4.2,
            "present_ms_p95": 6.1,
            "max_queue_depth": 1,
        }
        extracted = qualify.extract_cpu_trace_metrics(frozen_sample, {"frames_presented": 25})
        self.assertEqual(extracted["trace_schema"], "aux-engine/cpu-trace@1")
        self.assertEqual(extracted["settled_page_renders"], 22)
        self.assertEqual(extracted["settled_presents"], 22)
        self.assertEqual(extracted["hidden_page_paints"], 3)
        self.assertEqual(extracted["full_fallbacks"], 25)
        self.assertEqual(extracted["wakeups"], 64)

        # Default non-trace timing run must still derive settled_presents from receipt frames_presented.
        non_traced = qualify.extract_cpu_trace_metrics({}, {"frames_presented": 25})
        self.assertEqual(non_traced["settled_presents"], 22)

    def _cadence_trial(self, **overrides: object) -> dict:
        """One candidate trial shaped like the @2 producer output."""
        trial = {
            "tree_cpu_pct": 4.0,
            "settled_page_renders": 0,
            "settled_presents": 0,
            "hidden_page_paints": 0,
            "active_frames_delta": 120,
            "visual_diff_detected": True,
            "restore_first_frame_ok": True,
            "refresh_hz": 120,
            "presented_frames": 120,
            "present_intervals": 119,
            "on_time_frames": 118,
            "on_time_60hz_pct": 99.16,
            "input_samples": 40,
            "input_latency_ms_p50": 11.2,
            "input_latency_ms_p95": 18.4,
            "input_p95_ms": 18.4,
        }
        trial.update(overrides)
        return trial

    def _animation_scenario(self) -> dict:
        """Whole scenario (the gate function reads `gates` and `expectedMotion` from it)."""
        scenarios = {s["id"]: s for s in self.manifest["scenarios"]}
        return scenarios["infinite-css-scroll-and-sticky"]

    def test_cadence_and_input_gates_are_measured_when_present(self) -> None:
        res = qualify.evaluate_trial_gate(self._animation_scenario(), self._cadence_trial())
        self.assertTrue(res["passed"], res["reasons"])

        slow = qualify.evaluate_trial_gate(
            self._animation_scenario(), self._cadence_trial(on_time_60hz_pct=97.5)
        )
        self.assertFalse(slow["passed"])
        self.assertTrue(any(r.startswith("60hz_on_time_pct=97.50<99.00") for r in slow["reasons"]), slow)

        laggy = qualify.evaluate_trial_gate(
            self._animation_scenario(), self._cadence_trial(input_p95_ms=63.2)
        )
        self.assertFalse(laggy["passed"])
        self.assertTrue(any(r.startswith("input_p95_ms=63.20>50.00") for r in laggy["reasons"]), laggy)

    def test_legacy_producer_without_cadence_keys_stays_unmeasured(self) -> None:
        legacy = {
            "tree_cpu_pct": 4.0,
            "active_frames_delta": 120,
            "visual_diff_detected": True,
        }
        res = qualify.evaluate_trial_gate(self._animation_scenario(), legacy)
        self.assertTrue(res["passed"], res["reasons"])
        self.assertEqual(qualify.validate_produced_metrics(legacy), [])

        extracted = qualify.extract_cpu_trace_metrics(
            {"schema": "aux-engine/cpu-trace@1", "presents": 25}, {}
        )
        self.assertNotIn("present_intervals", extracted)
        self.assertNotIn("on_time_60hz_pct", extracted)

    def test_contradictory_producer_output_fails_loudly(self) -> None:
        # Intervals counted, percentage missing: the old silent `null`.
        missing_pct = self._cadence_trial()
        del missing_pct["on_time_60hz_pct"]
        res = qualify.evaluate_trial_gate(self._animation_scenario(), missing_pct)
        self.assertFalse(res["passed"])
        self.assertIn(
            "60hz_on_time_unmeasured:intervals-present-without-percentage", res["reasons"]
        )

        # More on-time frames than intervals.
        impossible = self._cadence_trial(on_time_frames=200, present_intervals=119)
        res = qualify.evaluate_trial_gate(self._animation_scenario(), impossible)
        self.assertFalse(res["passed"])
        self.assertTrue(
            any(r.startswith("producer-consumer-mismatch:on_time_frames=200>") for r in res["reasons"]),
            res["reasons"],
        )

        # Percentage outside 0..100.
        res = qualify.evaluate_trial_gate(
            self._animation_scenario(), self._cadence_trial(on_time_60hz_pct=140.0)
        )
        self.assertFalse(res["passed"])

        # Input samples counted, percentiles missing.
        no_pct = self._cadence_trial()
        del no_pct["input_latency_ms_p95"]
        del no_pct["input_p95_ms"]
        res = qualify.evaluate_trial_gate(self._animation_scenario(), no_pct)
        self.assertFalse(res["passed"])
        self.assertIn("input_p95_unmeasured:samples-present-without-percentile", res["reasons"])
        self.assertIn(
            "producer-consumer-mismatch:input_latency_ms_p95-missing-with-input_samples",
            res["reasons"],
        )

        # Expected frames without a usable refresh rate.
        res = qualify.evaluate_trial_gate(
            self._animation_scenario(), self._cadence_trial(refresh_hz=0, expected_frames=7200)
        )
        self.assertFalse(res["passed"])
        self.assertIn(
            "producer-consumer-mismatch:expected_frames-without-refresh_hz", res["reasons"]
        )

    def test_gate_declared_but_frame_population_present_without_percentage(self) -> None:
        trial = {
            "tree_cpu_pct": 4.0,
            "active_frames_delta": 120,
            "visual_diff_detected": True,
            "present_intervals": 119,
            "on_time_frames": 119,
            "refresh_hz": 120,
        }
        res = qualify.evaluate_trial_gate(self._animation_scenario(), trial)
        self.assertFalse(res["passed"])
        self.assertIn("60hz_on_time_unmeasured:intervals-present-without-percentage", res["reasons"])

    def test_new_keys_are_copied_only_when_the_producer_emits_them(self) -> None:
        full = {
            "schema": "aux-engine/cpu-trace@2",
            "presents": 2,
            "present_intervals": 1,
            "on_time_frames": 1,
            "on_time_60hz_pct": 100.0,
            "refresh_hz": 120,
            "input_samples": 1,
            "input_latency_ms_p50": 4.0,
            "input_latency_ms_p95": 9.5,
        }
        extracted = qualify.extract_cpu_trace_metrics(full, {"frames_presented": 2})
        self.assertEqual(extracted["present_intervals"], 1)
        self.assertEqual(extracted["input_latency_ms_p95"], 9.5)
        self.assertEqual(qualify.validate_produced_metrics(extracted), [])

    def test_refresh_probe_is_plausible_or_absent(self) -> None:
        hz = qualify.display_refresh_hz()
        self.assertTrue(hz is None or 24 <= hz <= 480, hz)

    def test_refresh_probe_is_passed_to_the_traced_child(self) -> None:
        self.assertEqual(qualify.CPU_TRACE_REFRESH_ENV_VAR, "AUX_CPU_TRACE_REFRESH_HZ")

    def test_evaluate_scenario_trials_fails_when_lower_cpu_trial_crashes_or_freezes(self) -> None:
        by_id = {s["id"]: s for s in self.manifest["scenarios"]}

        # Trial 1 passes at 0.4% CPU; Trial 2 crashes early at 0.0% CPU -> scenario MUST fail.
        crashed_eval = qualify.evaluate_scenario_trials(
            by_id["settled-image-heavy-http"],
            [
                {"trial": 1, "tree_cpu_pct": 0.4, "settled_page_renders": 0, "settled_presents": 0, "crashed": False},
                {"trial": 2, "tree_cpu_pct": 0.0, "settled_page_renders": 0, "settled_presents": 0, "crashed": True},
            ],
        )
        self.assertFalse(crashed_eval["passed"])
        self.assertIn("trial-2:process-crashed", crashed_eval["reasons"])

        # Trial 1 passes active animation at 4.0% CPU; Trial 2 freezes at 0.05% CPU -> scenario MUST fail.
        frozen_eval = qualify.evaluate_scenario_trials(
            by_id["mutating-raf-animation"],
            [
                {"trial": 1, "tree_cpu_pct": 4.0, "active_frames_delta": 3500, "visual_diff_detected": True, "on_time_60hz_pct": 99.5},
                {"trial": 2, "tree_cpu_pct": 0.05, "active_frames_delta": 0, "visual_diff_detected": False, "on_time_60hz_pct": 100.0},
            ],
        )
        self.assertFalse(frozen_eval["passed"])
        self.assertTrue(any(r.startswith("trial-2:frozen-animation-detected") for r in frozen_eval["reasons"]))

    def test_minimized_window_script_skips_miniaturized_screenshots_and_requires_restore(self) -> None:
        by_id = {s["id"]: s for s in self.manifest["scenarios"]}
        min_scen = by_id["minimized-window-quiet"]
        lines = qualify.build_journey_script(min_scen, "http://127.0.0.1:9999", 15, 60, Path("/tmp/shots"))
        joined = "\n".join(lines)
        self.assertIn("key cmd+m", joined)
        self.assertNotIn("post-warmup.png", joined)
        self.assertNotIn("post-trial.png", joined)
        self.assertIn("restored.png", joined)

        min_fail = qualify.evaluate_trial_gate(
            min_scen,
            {"tree_cpu_pct": 0.1, "hidden_page_paints": 0, "restore_first_frame_ok": False},
        )
        self.assertFalse(min_fail["passed"])
        self.assertIn("missing-immediate-restore-frame", min_fail["reasons"])

    def test_saved_node_q_qualification_report_integrity(self) -> None:
        report_path = HERE / "node-q-qualification-714cf8c91-2026-12-16.json"
        self.assertTrue(report_path.is_file())
        report = json.loads(report_path.read_text(encoding="utf-8"))
        self.assertEqual(report["schema"], "aux-engine/preview-cpu-qualification@1")
        self.assertEqual(report["baselineSha"], "d234bc14e96ea97393f27375b158c25908fd2c9b")
        self.assertEqual(report["candidateSha"], "714cf8c91d2b994a34e4fe91362358938e259ccd")
        self.assertEqual(report["scenariosTotal"], 14)
        self.assertEqual(len(report["scenarios"]), 14)
        self.assertTrue(report["soakPassed"])
        self.assertGreaterEqual(report["soak"]["elapsed_secs"], 600.0)
        self.assertFalse(report["soak"]["crashed"])

        by_id = {s["id"]: s for s in report["scenarios"]}
        self.assertLessEqual(by_id["live-withaux-home"]["candidate_summary"]["worst_tree_cpu_pct"], 1.0)
        self.assertLessEqual(
            by_id["reduced-aux-trigger-fixture"]["candidate_summary"]["worst_tree_cpu_pct"], 10.0
        )
        self.assertGreaterEqual(by_id["reduced-aux-trigger-fixture"]["cpu_reduction_pct"], 90.0)
        self.assertLessEqual(
            by_id["hidden-tab-behind-quiet-control"]["candidate_summary"]["worst_tree_cpu_pct"], 0.5
        )
        self.assertLessEqual(
            by_id["minimized-window-quiet"]["candidate_summary"]["worst_tree_cpu_pct"], 0.5
        )

    def test_fixture_server_serves_all_routes_and_valid_png(self) -> None:
        server, origin = fixture_server.start_fixture_server("127.0.0.1", 0)
        try:
            for route in [
                "/static-unchanged",
                "/static-images",
                "/aux-trigger-reduced?mode=css-infinite",
                "/aux-trigger-reduced?mode=static",
                "/aux-trigger-reduced?mode=no-image",
                "/delayed-resources",
                "/raf-noop",
                "/raf-mutating",
                "/css-finite",
                "/css-infinite",
                "/caret-input",
                "/spa-nav",
            ]:
                with urllib.request.urlopen(f"{origin}{route}", timeout=5) as resp:
                    self.assertEqual(resp.status, 200)
                    body = resp.read().decode("utf-8")
                    self.assertIn("<!doctype html>", body.lower())

            with urllib.request.urlopen(f"{origin}/img/card-1.png", timeout=5) as resp:
                self.assertEqual(resp.status, 200)
                png = resp.read()
                self.assertTrue(png.startswith(b"\x89PNG\r\n\x1a\n"))

            with urllib.request.urlopen(f"{origin}/assets/delayed.css?delay_ms=10", timeout=5) as resp:
                self.assertEqual(resp.status, 200)
                css = resp.read().decode("utf-8")
                self.assertIn("#timer-state", css)
        finally:
            server.shutdown()
            server.server_close()


if __name__ == "__main__":
    unittest.main()
