"""Tests for `.agents/skills/verify-chromium-patch-hygiene/scripts/check_patch_hygiene.py`."""

from __future__ import annotations

import importlib.util
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT_PATH = (
    REPO_ROOT
    / ".agents"
    / "skills"
    / "verify-chromium-patch-hygiene"
    / "scripts"
    / "check_patch_hygiene.py"
)


def _load_module():
    spec = importlib.util.spec_from_file_location("check_patch_hygiene", SCRIPT_PATH)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class TestPatchHygieneAudit(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.mod = _load_module()

    def test_active_workspace_public_surface_passes(self) -> None:
        violations, metrics = self.mod.run_audit(REPO_ROOT)
        self.assertEqual(violations, [])
        self.assertEqual(metrics["mode"], "active")
        self.assertEqual(metrics["core_patch_lines"], 0)
        self.assertGreater(metrics["public_surface_ratio"], 0.95)

    def test_empty_embedder_uses_bootstrap_mode(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            violations, metrics = self.mod.run_audit(Path(tmp))
            self.assertEqual(violations, [])
            self.assertEqual(metrics["mode"], "bootstrap")

    def test_accepts_gt_95_percent_public_surface_integration(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            chromium_dir = Path(tmp) / "chromium"
            (chromium_dir / "petal").mkdir(parents=True)
            (chromium_dir / "patches").mkdir(parents=True)
            # 100 public integration lines vs 2 core content patch lines (~98.04% > 95%)
            (chromium_dir / "petal" / "petal_browser_client.cc").write_text(
                "\n".join(f"int line_{i} = {i};" for i in range(100)),
                encoding="utf-8",
            )
            (chromium_dir / "patches" / "0001-hook.patch").write_text(
                "--- a/content/browser/foo.cc\n"
                "+++ b/content/browser/foo.cc\n"
                "@@ -1,1 +1,2 @@\n"
                "+// tiny hook\n"
                "+EnableHook();\n",
                encoding="utf-8",
            )
            violations, metrics = self.mod.run_audit(REPO_ROOT, chromium_dir)
            self.assertEqual(violations, [])
            self.assertGreater(metrics["public_surface_ratio"], 0.95)

    def test_rejects_blink_v8_forks_and_low_ratio_and_bad_gn(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            chromium_dir = Path(tmp) / "chromium"
            (chromium_dir / "petal").mkdir(parents=True)
            (chromium_dir / "patches").mkdir(parents=True)
            (chromium_dir / "petal" / "BUILD.gn").write_text(
                "v8_enable_pointer_compression = false\nskia_use_graphite = false\n",
                encoding="utf-8",
            )
            (chromium_dir / "patches" / "0001-blink.patch").write_text(
                "--- a/third_party/blink/renderer/core/frame/frame.cc\n"
                "+++ b/third_party/blink/renderer/core/frame/frame.cc\n"
                "+// forbidden blink fork\n"
                "--- a/v8/src/heap/heap.cc\n"
                "+++ b/v8/src/heap/heap.cc\n"
                "+// forbidden v8 fork\n",
                encoding="utf-8",
            )
            violations, _ = self.mod.run_audit(REPO_ROOT, chromium_dir)
            joined = "\n".join(violations)
            self.assertIn("third_party/blink", joined)
            self.assertIn("v8/src/heap/heap.cc", joined)
            self.assertIn("V8 pointer compression disabled", joined)
            self.assertIn("Skia Graphite disabled", joined)
            self.assertIn(">95% patch discipline", joined)


if __name__ == "__main__":
    unittest.main()
