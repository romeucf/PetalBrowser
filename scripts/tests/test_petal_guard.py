"""Tests for `.agents/hooks/petal_guard.py` and `.agents/hooks.json`."""

from __future__ import annotations

import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
GUARD_SCRIPT = REPO_ROOT / ".agents" / "hooks" / "petal_guard.py"
HOOKS_JSON = REPO_ROOT / ".agents" / "hooks.json"


def _load_guard():
    spec = importlib.util.spec_from_file_location("petal_guard", GUARD_SCRIPT)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class TestPetalGuardHook(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.guard = _load_guard()

    def test_hooks_json_is_valid_and_registers_pre_tool_and_stop(self) -> None:
        data = json.loads(HOOKS_JSON.read_text(encoding="utf-8"))
        self.assertIn("petal-guard", data)
        self.assertIn("PreToolUse", data["petal-guard"])
        self.assertIn("Stop", data["petal-guard"])

    def test_pre_tool_cli_blocks_wgpu_cargo_addition(self) -> None:
        payload = {
            "toolCall": {
                "name": "write_file",
                "args": {
                    "path": "crates/petal-ui/Cargo.toml",
                    "content": 'wgpu = "24"',
                },
            }
        }
        proc = subprocess.run(
            [sys.executable, str(GUARD_SCRIPT), "pre_tool"],
            input=json.dumps(payload),
            text=True,
            capture_output=True,
            check=True,
            timeout=10,
        )
        out = json.loads(proc.stdout)
        self.assertEqual(out["decision"], "deny")
        self.assertIn("wgpu", out["reason"])

    def test_pre_tool_blocks_chrome_include_and_blink_fork(self) -> None:
        chrome_payload = {
            "toolCall": {
                "name": "edit_file",
                "args": {
                    "Path": "chromium/petal/browser_client.cc",
                    "Replacement": '#include "chrome/browser/browser_process.h"',
                },
            }
        }
        res = self.guard.evaluate_pre_tool(chrome_payload, REPO_ROOT)
        self.assertEqual(res["decision"], "deny")
        self.assertIn("//chrome", res["reason"])

        blink_payload = {
            "toolCall": {
                "name": "write_file",
                "args": {
                    "Path": "chromium/third_party/blink/renderer/core/foo.cc",
                    "Content": "int x = 1;",
                },
            }
        }
        res_blink = self.guard.evaluate_pre_tool(blink_payload, REPO_ROOT)
        self.assertEqual(res_blink["decision"], "deny")
        self.assertIn("Blink or V8", res_blink["reason"])

    def test_windows_engine_com_boundary(self) -> None:
        for crate, expected in (("petal-engine-webview2", "allow"), ("petal-ui", "deny")):
            args = {"Path": f"crates/{crate}/Cargo.toml", "Replacement": 'webview2-com = "0.39"'}
            result = self.guard.evaluate_pre_tool({"toolCall": {"name": "edit_file", "args": args}}, REPO_ROOT)
            self.assertEqual(result["decision"], expected)

    def test_pre_tool_protects_acceptance_and_budget_files_until_unlocked(self) -> None:
        payload = {
            "toolCall": {
                "name": "edit_file",
                "args": {
                    "Path": str(REPO_ROOT / "crates" / "petal-core" / "src" / "budget.rs"),
                    "Replacement": "pub const CI_PSS_REGRESSION_MAX_RATIO: f64 = 0.50;",
                },
            }
        }
        old_env = os.environ.pop("PETAL_UNLOCK_PROTECTED", None)
        try:
            denied = self.guard.evaluate_pre_tool(payload, REPO_ROOT)
            self.assertEqual(denied["decision"], "deny")
            self.assertIn("Protected acceptance/benchmark", denied["reason"])

            os.environ["PETAL_UNLOCK_PROTECTED"] = "1"
            allowed = self.guard.evaluate_pre_tool(payload, REPO_ROOT)
            self.assertEqual(allowed["decision"], "allow")
        finally:
            if old_env is None:
                os.environ.pop("PETAL_UNLOCK_PROTECTED", None)
            else:
                os.environ["PETAL_UNLOCK_PROTECTED"] = old_env

    def test_pre_tool_fails_closed_on_malformed_json(self) -> None:
        proc = subprocess.run(
            [sys.executable, str(GUARD_SCRIPT), "pre_tool"],
            input="{not-valid-json",
            text=True,
            capture_output=True,
            check=True,
            timeout=10,
        )
        out = json.loads(proc.stdout)
        self.assertEqual(out["decision"], "deny")
        self.assertIn("fail-closed", out["reason"])

    def test_stop_allows_clean_repo_and_blocks_bloated_repo_without_failing_open(self) -> None:
        clean_res = self.guard.evaluate_stop({"terminationReason": "NO_TOOL_CALL"}, REPO_ROOT)
        self.assertEqual(clean_res["decision"], "allow")

        with tempfile.TemporaryDirectory() as tmp:
            bad_root = Path(tmp)
            crate_dir = bad_root / "crates" / "petal-chrome"
            crate_dir.mkdir(parents=True)
            (crate_dir / "Cargo.toml").write_text(
                '[package]\nname = "petal-chrome"\nversion = "0.1.0"\n'
                '[dependencies]\nwgpu = "24"\n',
                encoding="utf-8",
            )
            bloated_res = self.guard.evaluate_stop(
                {"terminationReason": "NO_TOOL_CALL", "continuationActive": False},
                repo_root=bad_root,
                zero_bloat_script=REPO_ROOT
                / ".agents"
                / "skills"
                / "audit-zero-bloat"
                / "scripts"
                / "check_zero_bloat.py",
            )
            self.assertEqual(bloated_res["decision"], "continue")
            self.assertIn("wgpu", bloated_res["reason"])

            # Fail closed if zero-bloat validator script is missing.
            missing_res = self.guard.evaluate_stop(
                {"terminationReason": "NO_TOOL_CALL", "continuationActive": False},
                repo_root=bad_root,
                zero_bloat_script=bad_root / "nonexistent.py",
            )
            self.assertEqual(missing_res["decision"], "continue")
            self.assertIn("fail-closed", missing_res["reason"])

            # Respect user cancel without hanging.
            cancel_res = self.guard.evaluate_stop(
                {"terminationReason": "USER_CANCELED"},
                repo_root=bad_root,
                zero_bloat_script=bad_root / "nonexistent.py",
            )
            self.assertEqual(cancel_res["decision"], "allow")


if __name__ == "__main__":
    unittest.main()
