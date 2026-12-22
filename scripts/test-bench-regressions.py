#!/usr/bin/env python3
"""Regression gate checks with deterministic timings, independent of CPU load."""
from pathlib import Path
import runpy
import unittest

bench = runpy.run_path(str(Path(__file__).with_name("bench-regressions.py")))


class RegressionTests(unittest.TestCase):
    def test_check_references_and_threshold(self):
        for case in (*bench["TARGETS"], *bench["CONTROLS"]):
            with self.subTest(case=case):
                results = {name: {"median_ms": {"candidate": 100, "baseline": 100, "previous": 100}}
                           for name in (*bench["TARGETS"], *bench["CONTROLS"])}
                row = results[case]["median_ms"]
                ref = "previous" if case in ("numeric", "fixed") else "baseline"
                row["baseline" if ref == "previous" else "previous"] = 1
                row["candidate"] = 103
                violations = bench["violations"]
                self.assertEqual(violations(results, 3), [])
                row["candidate"] = 103.1
                self.assertEqual(len(violations(results, 3)), 1)
                del results[case]
                self.assertEqual(violations(results, 3), [f"{case} missing {ref}"])

    def test_rotation_and_untimed_warmup(self):
        measure = bench["measure"]
        calls = []

        def fake_run(exe, expected):
            calls.append(exe)
            return (1000 if len(calls) <= 3 else expected), ""

        old = measure.__globals__["run"]
        try:
            measure.__globals__["run"] = fake_run
            result = measure({"baseline": ("a", 20), "previous": ("b", 10),
                              "candidate": ("c", 15)}, 3)
        finally:
            measure.__globals__["run"] = old
        self.assertEqual("".join(calls), "abcabcbcacab")
        self.assertEqual(result["samples_ms"]["candidate"], [15, 15, 15])
        self.assertEqual(result["change_percent"], {"baseline": -25, "previous": 50})


if __name__ == "__main__":
    unittest.main()
