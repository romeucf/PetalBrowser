"""Tests for `.agents/skills/audit-ffi-safety/scripts/check_ffi_safety.py`."""

from __future__ import annotations

import importlib.util
import shutil
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT_PATH = (
    REPO_ROOT
    / ".agents"
    / "skills"
    / "audit-ffi-safety"
    / "scripts"
    / "check_ffi_safety.py"
)


def _load_module():
    spec = importlib.util.spec_from_file_location("check_ffi_safety", SCRIPT_PATH)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class TestFfiSafetyAudit(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.mod = _load_module()

    def _copy_crates_to_temp(self, tmp: Path) -> Path:
        shutil.copytree(
            REPO_ROOT / "crates", tmp / "crates", ignore=shutil.ignore_patterns("target")
        )
        return tmp

    def test_workspace_ffi_safety_passes(self) -> None:
        violations = self.mod.run_audit(REPO_ROOT)
        self.assertEqual(violations, [])

    def test_blocks_duplicate_cxx_bridge_and_wrong_namespace(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self._copy_crates_to_temp(Path(tmp))
            (root / "crates" / "petal-ffi" / "src" / "bridge_a.rs").write_text(
                '#[cxx::bridge(namespace = "petal::ffi")]\nmod ffi {}\n',
                encoding="utf-8",
            )
            (root / "crates" / "petal-engine" / "src" / "bridge_b.rs").write_text(
                '#[cxx::bridge(namespace = "wrong::ns")]\nmod bad {}\n',
                encoding="utf-8",
            )
            violations = self.mod.run_audit(root)
            joined = "\n".join(violations)
            self.assertIn("outside crates/petal-ffi/", joined)
            self.assertIn('namespace = "petal::ffi"', joined)
            self.assertIn("maximum 1 allowed", joined)

    def test_blocks_extern_c_and_dag_violation_and_disabled_partition_alloc(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self._copy_crates_to_temp(Path(tmp))
            (root / "crates" / "petal-storage" / "src" / "bad.rs").write_text(
                'extern "C" { fn sneaky(); }\n',
                encoding="utf-8",
            )
            (root / "crates" / "petal-storage" / "Cargo.toml").write_text(
                '[package]\nname = "petal-storage"\nversion = "0.1.0"\n'
                '[dependencies]\npetal-core = { path = "../petal-core" }\n'
                'petal-chrome = { path = "../petal-chrome" }\n',
                encoding="utf-8",
            )
            gn_dir = root / "chromium" / "gn"
            gn_dir.mkdir(parents=True)
            (gn_dir / "args.gni").write_text(
                "use_partition_alloc = false\n",
                encoding="utf-8",
            )
            violations = self.mod.run_audit(root)
            joined = "\n".join(violations)
            self.assertIn('extern "C"', joined)
            self.assertIn("unidirectional DAG", joined)
            self.assertIn("PartitionAlloc disabled", joined)


if __name__ == "__main__":
    unittest.main()
