#!/usr/bin/env python3
"""Deterministic FFI safety and workspace crate DAG auditor for Petal Browser."""

from __future__ import annotations

import argparse
import json
import re
import sys
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[4]

CXX_BRIDGE_RE = re.compile(r"#\s*\[\s*cxx::bridge(?:\s*\(([^)]*)\))?\s*\]")
NAMESPACE_RE = re.compile(r'namespace\s*=\s*"([^"]+)"')
EXTERN_C_RE = re.compile(r'(?m)^\s*(?:unsafe\s+)?extern\s+"C(?:-unwind)?"\s*\{')
FORBID_UNSAFE_RE = re.compile(r"#!\s*\[\s*forbid\s*\(\s*unsafe_code\s*\)\s*\]")
DISABLE_PARTITION_ALLOC_RE = re.compile(
    r"(?im)^\s*use_partition_alloc(?:_as_malloc)?\s*=\s*false\b"
)

FORBID_UNSAFE_CRATES = ("petal-core", "petal-storage", "petal-adblock", "petal-engine")

ALLOWED_INTERNAL_DEPS: dict[str, set[str]] = {
    "petal-core": set(),
    "petal-ffi": {"petal-core"},
    "petal-storage": {"petal-core"},
    "petal-adblock": {"petal-core"},
    "petal-chrome": {"petal-core"},
    "petal-engine": {"petal-core", "petal-ffi"},
    "petal-engine-webview2": {"petal-core"},
    "petal-ui": {"petal-core", "petal-metrics"},
    "petal-browser": {"petal-core", "petal-chrome", "petal-engine", "petal-engine-webview2", "petal-ui", "petal-storage", "petal-adblock"},
    "petal-app": {
        "petal-core",
        "petal-engine",
        "petal-storage",
        "petal-adblock",
        "petal-chrome",
    },
}


def _strip_line_comments(source: str) -> str:
    """Strips `//` comments so doc comments discussing cxx::bridge or extern "C" do not trip checks."""
    cleaned_lines: list[str] = []
    for line in source.splitlines():
        stripped = line.lstrip()
        if stripped.startswith("//"):
            cleaned_lines.append("")
        else:
            cleaned_lines.append(line)
    return "\n".join(cleaned_lines)


def _iter_rust_files(crates_dir: Path) -> list[Path]:
    if not crates_dir.is_dir():
        return []
    files: list[Path] = []
    for path in sorted(crates_dir.rglob("*.rs")):
        if "target" in path.parts:
            continue
        files.append(path)
    return files


def _check_cxx_and_extern(repo_root: Path) -> list[str]:
    violations: list[str] = []
    crates_dir = repo_root / "crates"
    bridge_locations: list[str] = []

    for rs_file in _iter_rust_files(crates_dir):
        rel = rs_file.relative_to(repo_root).as_posix()
        code = _strip_line_comments(rs_file.read_text(encoding="utf-8"))

        for match in CXX_BRIDGE_RE.finditer(code):
            bridge_locations.append(rel)
            if not rel.startswith("crates/petal-ffi/"):
                violations.append(
                    f"#[cxx::bridge] found outside crates/petal-ffi/: {rel}"
                )
            args = match.group(1) or ""
            ns_match = NAMESPACE_RE.search(args)
            if not ns_match or ns_match.group(1) != "petal::ffi":
                violations.append(
                    f"#[cxx::bridge] in {rel} must declare namespace = \"petal::ffi\""
                )

        if EXTERN_C_RE.search(code):
            if not (rel.startswith("crates/petal-ffi/") or rel.startswith("crates/petal-chrome/")):
                violations.append(
                    f'extern "C" block found outside petal-ffi/petal-chrome: {rel}'
                )

    if len(bridge_locations) > 1:
        violations.append(
            f"Workspace contains {len(bridge_locations)} #[cxx::bridge] declarations "
            f"(maximum 1 allowed): {', '.join(bridge_locations)}"
        )

    for crate in FORBID_UNSAFE_CRATES:
        lib_rs = crates_dir / crate / "src" / "lib.rs"
        if not lib_rs.is_file():
            violations.append(f"Missing crate root {lib_rs.relative_to(repo_root).as_posix()}")
            continue
        text = lib_rs.read_text(encoding="utf-8")
        if not FORBID_UNSAFE_RE.search(text):
            violations.append(
                f"Missing #![forbid(unsafe_code)] in crates/{crate}/src/lib.rs"
            )

    return violations


def _collect_cargo_deps(manifest: dict) -> set[str]:
    deps: set[str] = set()
    for section in ("dependencies", "dev-dependencies", "build-dependencies"):
        table = manifest.get(section)
        if isinstance(table, dict):
            deps.update(table.keys())
    target_table = manifest.get("target")
    if isinstance(target_table, dict):
        for cfg_table in target_table.values():
            if not isinstance(cfg_table, dict):
                continue
            for section in ("dependencies", "dev-dependencies", "build-dependencies"):
                table = cfg_table.get(section)
                if isinstance(table, dict):
                    deps.update(table.keys())
    return deps


def _check_crate_dag(repo_root: Path) -> list[str]:
    violations: list[str] = []
    crates_dir = repo_root / "crates"

    for crate_name, allowed_internal in ALLOWED_INTERNAL_DEPS.items():
        manifest_path = crates_dir / crate_name / "Cargo.toml"
        if not manifest_path.is_file():
            continue
        manifest = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        all_deps = _collect_cargo_deps(manifest)

        if crate_name == "petal-core" and all_deps:
            violations.append(
                f"petal-core must have zero external/UI/FFI dependencies; found: {sorted(all_deps)}"
            )

        internal_deps = {dep for dep in all_deps if dep.startswith("petal-")}
        disallowed = sorted(internal_deps - allowed_internal)
        if disallowed:
            violations.append(
                f"Crate '{crate_name}' violates unidirectional DAG with disallowed dependencies: "
                f"{', '.join(disallowed)}"
            )

    return violations


def _check_partition_alloc(repo_root: Path) -> list[str]:
    violations: list[str] = []
    chromium_dir = repo_root / "chromium"
    if not chromium_dir.is_dir():
        return violations

    for pattern in ("*.gn", "*.gni"):
        for gn_file in sorted(chromium_dir.rglob(pattern)):
            rel = gn_file.relative_to(repo_root).as_posix()
            text = gn_file.read_text(encoding="utf-8", errors="ignore")
            if DISABLE_PARTITION_ALLOC_RE.search(text):
                violations.append(
                    f"PartitionAlloc disabled in {rel}: PartitionAlloc MUST be preserved in //content"
                )
    return violations


def run_audit(repo_root: Path = REPO_ROOT) -> list[str]:
    """Runs all FFI safety, unsafe isolation, crate DAG, and PartitionAlloc checks."""
    violations: list[str] = []
    violations.extend(_check_cxx_and_extern(repo_root))
    violations.extend(_check_crate_dag(repo_root))
    violations.extend(_check_partition_alloc(repo_root))
    return violations


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Audit Petal Browser FFI safety and crate DAG.")
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    parser.add_argument("--json", action="store_true", help="Emit JSON output.")
    args = parser.parse_args(argv)

    violations = run_audit(args.repo_root.resolve())
    if args.json:
        print(json.dumps({"ok": not violations, "violations": violations}, indent=2))
    elif violations:
        print("FAIL: FFI safety audit found violations:")
        for item in violations:
            print(f"  - {item}")
    else:
        print("PASS: FFI boundary, unsafe isolation, and unidirectional crate DAG verified.")

    return 1 if violations else 0


if __name__ == "__main__":
    raise SystemExit(main())
