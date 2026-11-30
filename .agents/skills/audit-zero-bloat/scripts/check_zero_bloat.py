#!/usr/bin/env python3
"""Deterministic zero-bloat & Section 5C hygiene auditor for Petal Browser.

Scans workspace Cargo manifests, Rust sources, and Chromium C++/GN integration files
to guarantee zero forbidden GPU/WebView/CEF/chrome/LLM/crypto/telemetry bloat.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[4]

FORBIDDEN_CRATES = frozenset(
    {
        # Redundant GPU / WebView / forbidden wrappers
        "wgpu",
        "vulkano",
        "ash",
        "glow",
        "glutin",
        "eframe",
        "egui_wgpu",
        "iced_wgpu",
        "tauri",
        "wry",
        "webview2",
        "egui", "iced", "tao", "electron", "vulkan",
        "cef",
        "cef-sys",
        "qtwebengine",
        "webkit2gtk",
        # Section 5C: Local LLMs / AI sidebars
        "llama-cpp",
        "llama_cpp",
        "candle-core",
        "ort",
        # Section 5C: Crypto / Web3 / rewards
        "ethers",
        "alloy",
        "solana-sdk",
        "web3",
        # Section 5C: Telemetry / analytics
        "sentry",
        "opentelemetry",
        "posthog",
        "amplitude",
        "mixpanel",
    }
)

FORBIDDEN_SLINT_GPU_FEATURES = frozenset(
    {
        "renderer-femtovg",
        "renderer-skia",
        "renderer-wgpu",
        "backend-winit-wgpu",
    }
)

FORBIDDEN_CODE_PATTERNS = (
    ("forbidden //chrome C++ include", re.compile(r'#\s*include\s*[<"]chrome/')),
    ("forbidden //chrome GN dependency", re.compile(r'["\']\s*//chrome(?:/|:)')),
    ("forbidden CEF include", re.compile(r'#\s*include\s*[<"](?:include/)?cef_')),
    ("forbidden QtWebEngine include", re.compile(r'#\s*include\s*[<"]QWebEngine')),
    (
        "forbidden Section 5C feature enabled",
        re.compile(
            r"--enable-features=[^\s\"']*(?:TopicsAPI|Fledge|PrivacySandbox|Prerender2|FieldTrial)"
        ),
    ),
)

SOURCE_SUFFIXES = frozenset({".rs", ".cc", ".cpp", ".cxx", ".c", ".h", ".hpp", ".mm", ".gn", ".gni"})


def _extract_dep_entries(manifest: dict) -> list[tuple[str, object]]:
    entries: list[tuple[str, object]] = []

    def _collect(container: dict) -> None:
        for section in ("dependencies", "dev-dependencies", "build-dependencies"):
            table = container.get(section)
            if isinstance(table, dict):
                for name, spec in table.items():
                    entries.append((name, spec))

    _collect(manifest)
    ws = manifest.get("workspace")
    if isinstance(ws, dict):
        ws_deps = ws.get("dependencies")
        if isinstance(ws_deps, dict):
            for name, spec in ws_deps.items():
                entries.append((name, spec))

    targets = manifest.get("target")
    if isinstance(targets, dict):
        for cfg_table in targets.values():
            if isinstance(cfg_table, dict):
                _collect(cfg_table)

    return entries


def _check_cargo_manifests(repo_root: Path) -> list[str]:
    violations: list[str] = []
    manifest_paths: list[Path] = []
    root_toml = repo_root / "Cargo.toml"
    if root_toml.is_file():
        manifest_paths.append(root_toml)
    crates_dir = repo_root / "crates"
    if crates_dir.is_dir():
        for path in sorted(crates_dir.rglob("Cargo.toml")):
            if "target" not in path.parts:
                manifest_paths.append(path)

    for manifest_path in manifest_paths:
        rel = manifest_path.relative_to(repo_root).as_posix()
        try:
            manifest = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        except Exception as exc:  # noqa: BLE001
            violations.append(f"Invalid Cargo.toml ({rel}): {exc}")
            continue

        for dep_name, spec in _extract_dep_entries(manifest):
            pkg_name = dep_name
            features: list[str] = []
            if isinstance(spec, dict):
                if isinstance(spec.get("package"), str):
                    pkg_name = spec["package"]
                raw_features = spec.get("features")
                if isinstance(raw_features, list):
                    features = [str(f) for f in raw_features]

            if pkg_name.lower() in {"webview2-com", "webview2-com-sys"} and rel != "crates/petal-engine-webview2/Cargo.toml":
                violations.append(f"WebView2 COM dependency outside Windows engine in {rel}")
            if pkg_name == "petal-engine-webview2" and rel != "crates/petal-browser/Cargo.toml":
                violations.append(f"Windows engine dependency outside browser composition root in {rel}")
            if dep_name.lower() in FORBIDDEN_CRATES or pkg_name.lower() in FORBIDDEN_CRATES:
                violations.append(
                    f"Forbidden crate '{pkg_name}' declared in {rel} "
                    "(violates zero-GPU chrome / Section 5C bloat exclusion)"
                )

            if "petal-chrome" in rel:
                bad_feats = sorted(set(features) & FORBIDDEN_SLINT_GPU_FEATURES)
                if bad_feats:
                    violations.append(
                        f"Forbidden GPU Slint feature(s) {', '.join(bad_feats)} in {rel} "
                        "(only i-slint-renderer-software is permitted)"
                    )

        # Also check [features] table in petal-chrome for GPU Slint backend flags.
        if "petal-chrome" in rel:
            feat_table = manifest.get("features")
            if isinstance(feat_table, dict):
                for feat_name, items in feat_table.items():
                    joined = " ".join(str(x) for x in items) if isinstance(items, list) else ""
                    for forbidden in FORBIDDEN_SLINT_GPU_FEATURES:
                        if forbidden in feat_name or forbidden in joined:
                            violations.append(
                                f"Forbidden GPU Slint feature '{forbidden}' referenced in {rel} "
                                f"([features].{feat_name})"
                            )

    return violations


def _check_source_trees(repo_root: Path) -> list[str]:
    violations: list[str] = []
    for root_name in ("crates", "chromium"):
        root_dir = repo_root / root_name
        if not root_dir.is_dir():
            continue
        for path in sorted(root_dir.rglob("*")):
            if not path.is_file() or "target" in path.parts:
                continue
            if path.suffix.lower() not in SOURCE_SUFFIXES:
                continue
            rel = path.relative_to(repo_root).as_posix()
            text = path.read_text(encoding="utf-8", errors="ignore")
            for lineno, line in enumerate(text.splitlines(), start=1):
                stripped = line.lstrip()
                if stripped.startswith("//") or stripped.startswith("# "):
                    continue
                if path.suffix.lower() in {".gn", ".gni"} and re.match(
                    r'^\s*assert_no_deps\s*=\s*\[\s*"//chrome/\*"\s*\]\s*$', line
                ):
                    continue
                for label, pattern in FORBIDDEN_CODE_PATTERNS:
                    if pattern.search(line):
                        violations.append(f"{label} at {rel}:{lineno}")
    return violations


def run_audit(repo_root: Path = REPO_ROOT) -> list[str]:
    """Runs all zero-bloat checks and returns a list of violation descriptions."""
    violations: list[str] = []
    violations.extend(_check_cargo_manifests(repo_root))
    violations.extend(_check_source_trees(repo_root))
    return violations


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Audit Petal Browser zero-bloat hygiene.")
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    parser.add_argument("--json", action="store_true", help="Emit JSON output.")
    args = parser.parse_args(argv)

    violations = run_audit(args.repo_root.resolve())
    if args.json:
        print(json.dumps({"ok": not violations, "violations": violations}, indent=2))
    elif violations:
        print("FAIL: zero-bloat audit found violations:")
        for item in violations:
            print(f"  - {item}")
    else:
        print("PASS: zero-bloat hygiene verified (0 forbidden crates, 0 //chrome/CEF/Section 5C violations).")

    return 1 if violations else 0


if __name__ == "__main__":
    raise SystemExit(main())
