"""Regression checks for the two per-treatment sections of benchmark reports."""

import json
import unittest
from pathlib import Path

from scripts.ci.check_ram_regression import evaluate_benchmark_report


class TestMatrixGate(unittest.TestCase):
    def setUp(self):
        root = Path(__file__).resolve().parents[2]
        self.budget = json.loads((root / "benches/baseline_budgets.json").read_text())
        self.report = {
            **self.budget,
            "schema_version": 1,
            "matrix_modes": ["adblock-off", "adblock-on"],
            "petal_by_matrix": {
                "adblock-off": dict(self.budget),
                "adblock-on": dict(self.budget),
            },
        }

    def test_all_workloads_and_both_treatments_pass_at_targets(self):
        self.assertTrue(evaluate_benchmark_report(self.report, self.budget).ok)

    def test_rejects_more_than_five_percent_in_one_treatment(self):
        self.report["petal_by_matrix"]["adblock-on"]["one_tab_pss_mb"] = 202.0
        result = evaluate_benchmark_report(self.report, self.budget)
        self.assertFalse(result.ok)
        self.assertTrue(any("adblock-on: one_tab_pss_mb" in v for v in result.violations))

    def test_historical_baseline_uses_matching_treatment(self):
        baseline = {
            **self.budget,
            "petal_by_matrix": {
                "adblock-off": {**self.budget, "one_tab_pss_mb": 160.0},
                "adblock-on": {**self.budget, "one_tab_pss_mb": 192.0},
            },
        }
        self.report["petal_by_matrix"]["adblock-off"]["one_tab_pss_mb"] = 168.0
        self.assertTrue(evaluate_benchmark_report(self.report, baseline).ok)
        self.report["petal_by_matrix"]["adblock-off"]["one_tab_pss_mb"] = 168.01
        result = evaluate_benchmark_report(self.report, baseline)
        self.assertFalse(result.ok)
        self.assertTrue(any("adblock-off" in v and "baseline ceiling" in v for v in result.violations))

    def test_fails_closed_on_missing_idle_network_counter(self):
        del self.report["petal_by_matrix"]["adblock-on"]["idle_network_requests"]
        result = evaluate_benchmark_report(self.report, self.budget)
        self.assertFalse(result.ok)
        self.assertTrue(any("adblock-on" in v and "idle_network_requests" in v for v in result.violations))

    def test_fails_closed_on_missing_declared_treatment(self):
        del self.report["petal_by_matrix"]["adblock-on"]
        self.assertFalse(evaluate_benchmark_report(self.report, self.budget).ok)

    def test_rejects_incomparable_historical_platform(self):
        baseline = {**self.report, "platform": "linux"}
        self.report["platform"] = "windows"
        result = evaluate_benchmark_report(self.report, baseline)
        self.assertFalse(result.ok)
        self.assertIn("Current report and historical baseline differ in platform", result.violations)
