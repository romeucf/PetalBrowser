"""Tests for `.agents/skills/audit-memory-budget/scripts/check_memory_budget.py`."""

from __future__ import annotations

import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT_PATH = (
    REPO_ROOT
    / ".agents"
    / "skills"
    / "audit-memory-budget"
    / "scripts"
    / "check_memory_budget.py"
)


def _load_module():
    spec = importlib.util.spec_from_file_location("check_memory_budget", SCRIPT_PATH)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class TestMemoryBudgetAudit(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.mod = _load_module()

    def test_workspace_static_invariants_pass(self) -> None:
        violations = self.mod.run_audit(REPO_ROOT)
        self.assertEqual(violations, [])

    def test_benchmark_report_within_5_percent_passes(self) -> None:
        report = {
            "idle_pss_mb": 121.8,
            "idle_uss_mb": 64.0,
            "idle_renderers": 0,
            "idle_network_requests": 0,
            "one_tab_pss_mb": 201.6,
            "ten_tabs_pss_mb": 448.35,
            "thirty_tabs_pss_mb": 458.85,
            "chrome_ui_uss_mb": 5.5,
        }
        self.assertEqual(self.mod.evaluate_benchmark_report(report), [])

    def test_benchmark_report_rejects_over_5_percent_pss_regression(self) -> None:
        report = {
            "idle_pss_mb": 121.81,
            "one_tab_pss_mb": 202.0,
            "ten_tabs_pss_mb": 449.0,
            "thirty_tabs_pss_mb": 459.0,
        }
        violations = self.mod.evaluate_benchmark_report(report)
        self.assertEqual(len(violations), 4)

    def test_benchmark_report_rejects_idle_renderers_network_and_uss(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            report_path = Path(tmp) / "bench.json"
            report_path.write_text(
                json.dumps(
                    {
                        "idle_pss_mb": 115.0,
                        "idle_uss_mb": 65.5,
                        "idle_renderers": 1,
                        "idle_network_requests": 2,
                        "chrome_ui_uss_mb": 7.2,
                    }
                ),
                encoding="utf-8",
            )
            violations = self.mod.run_audit(REPO_ROOT, report_path)
            self.assertEqual(len(violations), 4)


if __name__ == "__main__":
    unittest.main()
