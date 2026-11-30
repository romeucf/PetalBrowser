"""Tests for `.agents/skills/audit-zero-bloat/scripts/check_zero_bloat.py`."""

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
    / "audit-zero-bloat"
    / "scripts"
    / "check_zero_bloat.py"
)


def _load_module():
    spec = importlib.util.spec_from_file_location("check_zero_bloat", SCRIPT_PATH)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class TestZeroBloatAudit(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.mod = _load_module()

    def test_workspace_zero_bloat_passes(self) -> None:
        violations = self.mod.run_audit(REPO_ROOT)
        self.assertEqual(violations, [])

    def test_webview2_com_is_scoped_to_engine_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for crate in ("petal-ui", "petal-engine-webview2"):
                directory = root / "crates" / crate
                directory.mkdir(parents=True)
                (directory / "Cargo.toml").write_text(
                    '[target."cfg(windows)".dependencies]\n'
                    + 'engine = { package = "webview2-com", version = "0.39" }\n',
                    encoding="utf-8",
                )
            violations = self.mod.run_audit(root)
            self.assertEqual(len(violations), 1)
            self.assertIn("petal-ui", violations[0])

    def test_detects_wgpu_and_section_5c_crates(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            chrome_dir = root / "crates" / "petal-chrome"
            chrome_dir.mkdir(parents=True)
            (chrome_dir / "Cargo.toml").write_text(
                '[package]\nname = "petal-chrome"\nversion = "0.1.0"\n'
                '[dependencies]\nwgpu = "24"\nsentry = "0.34"\n'
                'slint = { version = "1", features = ["renderer-femtovg"] }\n',
                encoding="utf-8",
            )
            violations = self.mod.run_audit(root)
            joined = "\n".join(violations)
            self.assertIn("wgpu", joined)
            self.assertIn("sentry", joined)
            self.assertIn("renderer-femtovg", joined)

    def test_detects_chrome_includes_and_gn_deps(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cpp_dir = root / "chromium" / "petal"
            cpp_dir.mkdir(parents=True)
            (cpp_dir / "client.cc").write_text(
                '#include "chrome/browser/profiles/profile.h"\n',
                encoding="utf-8",
            )
            (cpp_dir / "BUILD.gn").write_text(
                'deps = [ "//chrome/browser:browser" ]\n',
                encoding="utf-8",
            )
            violations = self.mod.run_audit(root)
            self.assertEqual(len(violations), 2)


if __name__ == "__main__":
    unittest.main()
