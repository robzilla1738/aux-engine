"""Test per-case compiler coverage gates."""

import copy
import unittest

import bundle
from test262_ratchet import TIERS, regressions


def receipt():
    rows = {
        "first.js": dict(zip(TIERS, ("interpreted", "osr", "deoptimized", "unavailable"))),
        "second.js": dict(zip(TIERS, ("interpreted", "deoptimized", "emitted", "unavailable"))),
    }
    tiers = {}
    for tier in TIERS:
        states = [row[tier] for row in rows.values()]
        tiers[tier] = {
            "total": 2,
            "passed": sum(state in {"interpreted", "emitted", "osr"} for state in states),
            "harness_errors": 0,
            **{state: states.count(state) for state in ("emitted", "osr", "unavailable", "deoptimized")},
        }
        if tier != TIERS[0]:
            for state in ("emitted", "osr"):
                tiers[tier][f"{state}_passed"] = states.count(state)
                tiers[tier][f"{state}_not_passed"] = 0
    osr = {
        "cases_with_compiled_entries": 1,
        "compiled_loops": 1,
        "compiled_entries": 2,
        "compiled_iterations": 2,
        "emulated_iterations": 0,
    }
    return {"case_count": 2, "case_results": rows, "tiers": tiers, "osr": osr}


class NativeTiers(unittest.TestCase):
    def setUp(self):
        self.baseline = receipt()
        self.current = copy.deepcopy(self.baseline)

    def test_equal_counts_do_not_hide_lost_native_results(self):
        rows = self.current["case_results"]
        rows["first.js"], rows["second.js"] = rows["second.js"], rows["first.js"]
        self.assertEqual(regressions(self.baseline, self.current), [
            f"first.js: lost native pass in {TIERS[1]}",
            f"second.js: lost native pass in {TIERS[2]}",
        ])

    def test_newly_emitted_code_is_allowed(self):
        self.current["case_results"]["first.js"][TIERS[3]] = "emitted"
        self.current["tiers"][TIERS[3]].update(passed=1, emitted=1, emitted_passed=1, unavailable=1)
        self.assertEqual(regressions(self.baseline, self.current), [])

    def test_native_passes_require_consistent_expectation_counters(self):
        for tier, state in [(TIERS[1], "osr"), (TIERS[2], "emitted")]:
            for field in (f"{state}_passed", f"{state}_not_passed"):
                for missing in (True, False):
                    with self.subTest(tier=tier, field=field, missing=missing):
                        current = receipt()
                        summary = current["tiers"][tier]
                        if missing:
                            del summary[field]
                        else:
                            summary[field] = 1 - summary[field]
                        with self.assertRaises(bundle.BundleError):
                            regressions(self.baseline, current)

    def test_osr_requires_native_execution_evidence(self):
        for field in self.current["osr"]:
            current = receipt()
            current["osr"][field] = 1 if field == "emulated_iterations" else 0
            with self.subTest(field=field), self.assertRaises(bundle.BundleError):
                regressions(self.baseline, current)

    def test_two_tiers_cannot_claim_one_compiled_loop(self):
        self.current["case_results"]["first.js"][TIERS[3]] = "osr"
        self.current["tiers"][TIERS[3]].update(passed=1, osr=1, osr_passed=1, unavailable=1)
        with self.assertRaises(bundle.BundleError):
            regressions(self.baseline, self.current)
        self.current["osr"].update(cases_with_compiled_entries=2, compiled_loops=2)
        self.assertEqual(regressions(self.baseline, self.current), [])

    def test_missing_case_is_reported(self):
        rows = self.current["case_results"]
        rows["third.js"] = rows.pop("first.js")
        self.assertEqual(regressions(self.baseline, self.current), ["first.js: missing from run"])

    def test_incomplete_or_unverified_results_cannot_pass(self):
        for state in ["failed", "error", "interpreted", "osr", "unavailable"]:
            with self.subTest(state=state), self.assertRaises(bundle.BundleError):
                current = receipt()
                current["case_results"]["second.js"][TIERS[2]] = state
                regressions(self.baseline, current)
        self.current["case_results"]["second.js"].pop(TIERS[0])
        with self.assertRaises(bundle.BundleError):
            regressions(self.baseline, self.current)
