#!/usr/bin/env python3
"""Deterministic Chromium //content patch hygiene verifier for Petal Browser."""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[4]

MIN_PUBLIC_SURFACE_RATIO = 0.95

DIFF_PATH_RE = re.compile(r"^(?:---|\+\+\+)\s+(?:[ab]/)?(.+?)\s*$")
FORBIDDEN_FORK_RE = re.compile(r"(?i)(?:^|/)(?:third_party/blink|v8)/")
FORBIDDEN_CHROME_RE = re.compile(r'(?:#\s*include\s*[<"]chrome/|["\']\s*//chrome(?:/|:))')
FORBIDDEN_GN_FLAGS = (
    ("PartitionAlloc disabled", re.compile(r"(?im)^\s*use_partition_alloc(?:_as_malloc)?\s*=\s*false\b")),
    ("V8 pointer compression disabled", re.compile(r"(?im)^\s*v8_enable_pointer_compression\s*=\s*false\b")),
    ("Skia Graphite disabled", re.compile(r"(?im)^\s*skia_use_graphite\s*=\s*false\b")),
    ("Skia Dawn disabled", re.compile(r"(?im)^\s*skia_use_dawn\s*=\s*false\b")),
)

PUBLIC_SUFFIXES = frozenset({".cc", ".cpp", ".h", ".hpp", ".mm", ".gn", ".gni"})
PATCH_SUFFIXES = frozenset({".patch", ".diff"})


def _count_non_empty_lines(text: str) -> int:
    return sum(1 for line in text.splitlines() if line.strip())


def _audit_patch_file(patch_path: Path, rel_label: str) -> tuple[list[str], int]:
    violations: list[str] = []
    changed_lines = 0
    text = patch_path.read_text(encoding="utf-8", errors="ignore")

    for lineno, line in enumerate(text.splitlines(), start=1):
        path_match = DIFF_PATH_RE.match(line)
        if path_match:
            target = path_match.group(1).replace("\\", "/")
            if target != "/dev/null" and FORBIDDEN_FORK_RE.search(target):
                violations.append(
                    f"Forbidden Blink/V8 fork detected in {rel_label}:{lineno} -> {target}"
                )
            if target.startswith("chrome/") or "/chrome/" in target:
                violations.append(
                    f"Forbidden //chrome patch target in {rel_label}:{lineno} -> {target}"
                )
            continue

        if (line.startswith("+") and not line.startswith("+++")) or (
            line.startswith("-") and not line.startswith("---")
        ):
            changed_lines += 1
            if line.startswith("+") and FORBIDDEN_CHROME_RE.search(line[1:]):
                violations.append(
                    f"Forbidden //chrome reference added in {rel_label}:{lineno}"
                )

    return violations, changed_lines


def run_audit(
    repo_root: Path = REPO_ROOT,
    chromium_dir: Path | None = None,
) -> tuple[list[str], dict[str, Any]]:
    """Audits Chromium patch hygiene and returns `(violations, metrics)`."""
    violations: list[str] = []
    target_dir = chromium_dir if chromium_dir is not None else (repo_root / "chromium")

    # Always verify the Rust engine policy constant in bootstrap and full builds.
    engine_lib = repo_root / "crates" / "petal-engine" / "src" / "lib.rs"
    if engine_lib.is_file():
        engine_text = engine_lib.read_text(encoding="utf-8")
        if "PUBLIC_SURFACE_INTEGRATION_MIN_RATIO: f64 = 0.95" not in engine_text:
            violations.append(
                "Missing PUBLIC_SURFACE_INTEGRATION_MIN_RATIO = 0.95 invariant in petal-engine"
            )

    if not target_dir.is_dir():
        return violations, {
            "mode": "bootstrap",
            "public_surface_lines": 0,
            "core_patch_lines": 0,
            "public_surface_ratio": 1.0,
        }

    public_lines = 0
    core_patch_lines = 0

    for path in sorted(target_dir.rglob("*")):
        if not path.is_file():
            continue
        rel = path.relative_to(target_dir).as_posix()

        if FORBIDDEN_FORK_RE.search(rel):
            violations.append(
                f"Forbidden Blink/V8 source modification under chromium/: {rel}"
            )
            continue

        suffix = path.suffix.lower()
        if suffix in PATCH_SUFFIXES:
            patch_violations, delta_lines = _audit_patch_file(path, f"chromium/{rel}")
            violations.extend(patch_violations)
            core_patch_lines += delta_lines
        elif suffix in PUBLIC_SUFFIXES:
            text = path.read_text(encoding="utf-8", errors="ignore")
            public_lines += _count_non_empty_lines(text)
            for lineno, line in enumerate(text.splitlines(), start=1):
                if line.lstrip().startswith("//"):
                    continue
                if suffix in {".gn", ".gni"} and re.match(
                    r'^\s*assert_no_deps\s*=\s*\[\s*"//chrome/\*"\s*\]\s*$', line
                ):
                    continue
                if FORBIDDEN_CHROME_RE.search(line):
                    violations.append(f"Forbidden //chrome reference at chromium/{rel}:{lineno}")
            if suffix in {".gn", ".gni"}:
                for label, pattern in FORBIDDEN_GN_FLAGS:
                    if pattern.search(text):
                        violations.append(f"{label} in chromium/{rel}")

    total_lines = public_lines + core_patch_lines
    ratio = (public_lines / total_lines) if total_lines > 0 else 1.0
    if total_lines > 0 and ratio <= MIN_PUBLIC_SURFACE_RATIO:
        violations.append(
            f"Public-surface Chromium integration ratio {ratio:.2%} violates >95% patch discipline "
            f"(public={public_lines} lines, core_patches={core_patch_lines} lines)"
        )

    metrics = {
        "mode": "active" if total_lines > 0 else "bootstrap",
        "public_surface_lines": public_lines,
        "core_patch_lines": core_patch_lines,
        "public_surface_ratio": round(ratio, 4),
    }
    return violations, metrics


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Verify Chromium //content patch hygiene.")
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    parser.add_argument("--chromium-dir", type=Path, default=None)
    parser.add_argument("--json", action="store_true", help="Emit JSON output.")
    args = parser.parse_args(argv)

    violations, metrics = run_audit(args.repo_root.resolve(), args.chromium_dir)
    if args.json:
        print(json.dumps({"ok": not violations, "metrics": metrics, "violations": violations}, indent=2))
    elif violations:
        print("FAIL: Chromium patch hygiene check failed:")
        for item in violations:
            print(f"  - {item}")
    else:
        print(
            f"PASS: Chromium patch hygiene verified "
            f"(mode={metrics['mode']}, public_surface_ratio={metrics['public_surface_ratio']:.2%})."
        )

    return 1 if violations else 0


if __name__ == "__main__":
    raise SystemExit(main())
