"""Tests for the hosted perf smoke check."""

import copy
import json
import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import perf_smoke  # noqa: E402

REPORT = pathlib.Path(__file__).resolve().parents[2] / "evidence" / "perf-lab-report.json"


def report():
    document = json.loads(REPORT.read_text(encoding="utf-8"))
    rows = document["memory_lab"]["aux_rows"]
    document["memory_lab"]["aux_rows"] = [
        dict(rows[0], tabs=1, pss_bytes=400 << 20),
        dict(rows[0], tabs=10, pss_bytes=3400 << 20),
    ]
    return document


class PerfSmoke(unittest.TestCase):
    def test_a_lab_that_ran_passes_and_its_failing_targets_stay_visible(self):
        self.assertEqual(perf_smoke.problems(report()), [])
        table = perf_smoke.summary(report())
        self.assertIn("| `startup_cold_p50_lt_150ms` | fail |", table)
        self.assertIn("| memory, 10 tabs | 3400 MiB |", table)

    def test_a_lab_that_did_not_measure_fails(self):
        def broken(change):
            document = copy.deepcopy(report())
            change(document)
            return perf_smoke.problems(document)

        self.assertIn("no cold launches", broken(lambda d: d["startup_lab"].pop("cold"))[0])
        self.assertIn("3 launches", broken(lambda d: d["startup_lab"].update(launches=3))[0])
        self.assertIn("1 tab counts", broken(lambda d: d["memory_lab"]["aux_rows"].pop())[0])
        self.assertEqual(len(broken(lambda d: d.update(memory_lab=None))), 1)
        self.assertEqual(len(broken(lambda d: d.update(schema="other"))), 1)

    def test_a_host_independent_gate_that_fails_or_vanishes_fails(self):
        for name in perf_smoke.HOST_INDEPENDENT:
            for gate in ({"result": "fail", "detail": "x"}, {"result": "unmeasured"}, None):
                document = report()
                document["gates"][name] = gate
                self.assertEqual(len(perf_smoke.problems(document)), 1, (name, gate))


if __name__ == "__main__":
    unittest.main()
