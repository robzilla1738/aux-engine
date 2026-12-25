"""Regression tests for the per-case WPT rendering gate."""

import copy
import unittest

import bundle
from reftest_ratchet import regressions


def receipt():
    return {
        "schema": bundle.REFTEST_SCHEMA,
        "suite": "example",
        "executed": 2,
        "viewport": {"width": 800, "height": 600},
        "policy": {"channel_threshold": 0, "pixel_budget": 0, "background": "#ffffff"},
        "tests": [
            {
                "name": "one.html", "status": "pass", "threshold": 0, "pixel_budget": 0,
                "differing_pixels": 0, "max_channel_delta": 0,
                "actual_size": "800x600", "expected_size": "800x600",
                "actual_non_background_pixels": 160, "expected_non_background_pixels": 160,
                "actual_script_errors": 0, "expected_script_errors": 0,
                "actual_scripts_executed": 1, "expected_scripts_executed": 0,
                "actual_unsupported_svg_elements": 0, "expected_unsupported_svg_elements": 0,
                "artifact_hashes": {"actual": "a" * 64, "expected": "a" * 64},
            },
            {"name": "two.html", "status": "error", "threshold": 0, "pixel_budget": 0},
        ],
    }


class ReftestRatchet(unittest.TestCase):
    def setUp(self):
        self.baseline = receipt()
        self.current = copy.deepcopy(self.baseline)
        self.rows = self.current["tests"]

    def test_pixel_matches_cannot_hide_script_or_svg_regressions(self):
        for role in ("actual", "expected"):
            for key in ("script_errors", "unsupported_svg_elements"):
                current = receipt()
                field = f"{role}_{key}"
                current["tests"][0][field] += 1
                self.assertEqual(regressions(self.baseline, current), [f"one.html: increased {field}"])
        self.rows[0]["actual_scripts_executed"] = 0
        self.assertEqual(regressions(self.baseline, self.current), ["one.html: decreased actual_scripts_executed"])

    def test_a_reference_that_must_differ_is_judged_the_other_way_round(self):
        def row(pixels, delta, status):
            current = receipt()
            row = current["tests"][0]
            del row["max_channel_delta"]
            row.update(comparison_kind="mismatch", differing_pixels=pixels, status=status,
                       mismatch_differing_pixels=pixels, mismatch_max_channel_delta=delta)
            row["artifact_hashes"]["expected"] = ("b" if pixels else "a") * 64
            return current

        skipped = receipt()
        skipped["tests"][0] = {"name": "one.html", "status": "skip", "threshold": 0, "pixel_budget": 0}
        skipped["executed"] = 1
        self.assertEqual(regressions(skipped, row(40, 128, "pass")), [])
        self.assertEqual(regressions(row(40, 128, "pass"), row(90, 200, "pass")), [])
        self.assertEqual(regressions(row(40, 128, "pass"), row(0, 0, "fail")), ["one.html: pass -> fail"])
        for wrong in (row(40, 128, "fail"), row(0, 0, "pass")):
            with self.assertRaisesRegex(bundle.BundleError, "status contradicts comparison"):
                regressions(skipped, wrong)

    def test_shared_omission_is_a_regression_even_with_matching_pngs(self):
        self.rows[0].update(actual_non_background_pixels=0, expected_non_background_pixels=0)
        self.rows[0]["artifact_hashes"] = {"actual": "b" * 64, "expected": "b" * 64}
        self.assertEqual(regressions(self.baseline, self.current), [
            "one.html: visible pass became blank on both sides",
        ])
        self.assertEqual(regressions(self.current, self.current), [])
        self.assertEqual(regressions(self.current, self.baseline), [])

    def test_fuzzy_pass_with_one_visible_side_cannot_become_entirely_blank(self):
        old = self.baseline["tests"][0]
        old.update(threshold=1, pixel_budget=1, max_channel_delta=1, differing_pixels=1,
                   actual_non_background_pixels=0, expected_non_background_pixels=1)
        old["artifact_hashes"]["actual"] = "b" * 64
        self.rows[0].update(actual_non_background_pixels=0, expected_non_background_pixels=0)
        self.assertEqual(regressions(self.baseline, self.current), [
            "one.html: visible pass became blank on both sides",
        ])

    def test_only_legacy_baselines_can_omit_both_pixel_counts(self):
        old = self.baseline["tests"][0]
        del old["actual_non_background_pixels"]
        with self.assertRaises(bundle.BundleError):
            regressions(self.baseline, self.current)
        del old["expected_non_background_pixels"]
        self.assertEqual(regressions(self.baseline, self.current), [])
        with self.assertRaises(bundle.BundleError):
            regressions(self.current, self.baseline)

    def test_a_single_rendered_side_still_needs_a_count_on_errors(self):
        self.rows[1].update(expected_size="800x600", expected_scripts_executed=0,
                            expected_script_errors=0, expected_unsupported_svg_elements=0)
        with self.assertRaisesRegex(bundle.BundleError, "expected_non_background_pixels"):
            regressions(self.baseline, self.current)
        self.rows[1]["expected_non_background_pixels"] = 0
        self.assertEqual(regressions(self.baseline, self.current), [])

    def test_counts_must_fit_the_canvas_and_agree_on_identical_images(self):
        for value in (-1, False, 480001):
            with self.subTest(value=value), self.assertRaises(bundle.BundleError):
                self.rows[0].update(actual_non_background_pixels=value, expected_non_background_pixels=value)
                regressions(self.baseline, self.current)
        self.rows[0].update(actual_non_background_pixels=1, expected_non_background_pixels=2)
        with self.assertRaisesRegex(bundle.BundleError, "non-background"):
            regressions(self.baseline, self.current)

    def test_only_legacy_baselines_can_omit_side_counts(self):
        for field in ("actual_script_errors", "actual_scripts_executed", "actual_unsupported_svg_elements"):
            del self.baseline["tests"][0][field]
        self.assertEqual(regressions(self.baseline, self.current), [])
        with self.assertRaises(bundle.BundleError):
            regressions(self.current, self.baseline)
        self.rows[0]["expected_script_errors"] = False
        with self.assertRaises(bundle.BundleError):
            regressions(self.baseline, self.current)

    def test_promotion_is_allowed_but_swapping_results_is_blocked(self):
        self.rows[1] = dict(self.rows[0], name="two.html")
        self.assertEqual(regressions(self.baseline, self.current), [])
        self.rows[0] = dict(self.baseline["tests"][1], name="one.html")
        self.assertEqual(regressions(self.baseline, self.current), ["one.html: pass -> error"])

    def test_lost_coverage_and_relaxed_limits_are_blocked(self):
        self.rows.pop()
        self.current["executed"] = 1
        self.rows[0]["pixel_budget"] = 100
        self.rows[0]["threshold"] = 10
        self.current["viewport"]["width"] = 1
        self.assertEqual(regressions(self.baseline, self.current), [
            "viewport changed", "one.html: increased threshold",
            "one.html: increased pixel_budget", "two.html: missing from run",
        ])

    def test_exact_match_cannot_slide_within_an_existing_fuzzy_range(self):
        for report in (self.baseline, self.current):
            report["tests"][0].update(threshold=2, pixel_budget=3)
        self.rows[0].update(max_channel_delta=1, differing_pixels=1)
        self.rows[0]["artifact_hashes"]["actual"] = "b" * 64
        self.assertEqual(regressions(self.baseline, self.current), [
            "one.html: increased max_channel_delta", "one.html: increased differing_pixels",
        ])

    def test_a_known_failure_cannot_lose_more_pixels(self):
        for document in (self.baseline, self.current):
            row = document["tests"][0]
            row.update(status="fail", max_channel_delta=10, differing_pixels=20)
            row["artifact_hashes"]["actual"] = "b" * 64
        self.rows[0]["differing_pixels"] = 21
        self.assertEqual(regressions(self.baseline, self.current), ["one.html: increased differing_pixels"])
        self.rows[0]["differing_pixels"] = 19
        self.assertEqual(regressions(self.baseline, self.current), [])

    def test_a_failure_must_report_an_actual_mismatch(self):
        self.rows[0]["status"] = "fail"
        with self.assertRaisesRegex(bundle.BundleError, "contradicts comparison"):
            regressions(self.baseline, self.current)

    def test_error_cannot_be_hidden_by_skip(self):
        self.rows[1]["status"] = "skip"
        self.current["executed"] = 1
        self.assertEqual(regressions(self.baseline, self.current), ["two.html: error -> skip"])

    def test_both_images_must_cover_the_viewport(self):
        self.rows[0].update(actual_size="1x1", expected_size="1x1")
        with self.assertRaisesRegex(bundle.BundleError, "viewport"):
            regressions(self.baseline, self.current)

    def test_executed_count_must_include_errors(self):
        self.current["executed"] = 1
        with self.assertRaisesRegex(bundle.BundleError, "executed"):
            regressions(self.baseline, self.current)

    def test_inconsistent_receipts_are_rejected(self):
        for field, value in (
            ("name", "two.html"), ("expected_size", "0x0"), ("differing_pixels", 1),
            ("artifact_hashes", {"actual": "a" * 64, "expected": "b" * 64}),
        ):
            with self.subTest(field=field), self.assertRaises(bundle.BundleError):
                current = receipt()
                current["tests"][0][field] = value
                regressions(self.baseline, current)
