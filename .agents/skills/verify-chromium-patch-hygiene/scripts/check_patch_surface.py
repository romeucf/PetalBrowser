#!/usr/bin/env python3
"""Verifies Petal Browser's Chromium //content public patch surface & GN hygiene.

Combines `check_patch_hygiene.py` (>95% public surface integration, 0 Blink/V8 forks,
0 //chrome includes/deps, PartitionAlloc + V8 pointer compression + Skia Graphite preserved)
with strict verification of `chromium/config/args.*.gn`, `chromium/src/BUILD.gn`, and the
required virtual hooks on `PetalContentBrowserClient`.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import re
import sys
from pathlib import Path
from runpy import run_path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[4]
PATCH_HYGIENE_SCRIPT = Path(__file__).resolve().parent / "check_patch_hygiene.py"

REQUIRED_GN_FILES = (
    "chromium/config/args.base.gn",
    "chromium/config/args.win.gn",
    "chromium/config/args.linux.gn",
    "chromium/config/args.mac.gn",
    "chromium/config/args.ci.gn",
    "chromium/src/BUILD.gn",
)

REQUIRED_BROWSER_CLIENT_HOOKS = (
    "CreateURLLoaderThrottles",
    "ConfigureNetworkContextParams",
    "GetUserAgentMetadata",
    "ShouldUseProcessPerSite",
    "ShouldLockProcessToSite",
    "ShouldEnableStrictSiteIsolation",
    "IsPrivacySandboxReportingDestinationAttested",
    "AppendExtraCommandLineSwitches",
)


def _load_hygiene_module() -> Any:
    spec = importlib.util.spec_from_file_location("check_patch_hygiene", PATCH_HYGIENE_SCRIPT)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"Failed to load {PATCH_HYGIENE_SCRIPT}")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def run_surface_audit(repo_root: Path = REPO_ROOT) -> tuple[list[str], dict[str, Any]]:
    hygiene = _load_hygiene_module()
    violations, metrics = hygiene.run_audit(repo_root)

    for rel_path in REQUIRED_GN_FILES:
        if not (repo_root / rel_path).is_file():
            violations.append(f"Missing required Chromium GN config/build file: {rel_path}")

    build_gn = repo_root / "chromium" / "src" / "BUILD.gn"
    if build_gn.is_file():
        build = run_path(str(REPO_ROOT / "scripts/ci/build_content.py"))
        violations.extend(build["validate_embedder_build_gn"](build_gn))

    ci_gn = repo_root / "chromium" / "config" / "args.ci.gn"
    if ci_gn.is_file() and 'cc_wrapper = "sccache"' not in ci_gn.read_text(encoding="utf-8"):
        violations.append('chromium/config/args.ci.gn must set cc_wrapper = "sccache"')

    client_cc = repo_root / "chromium" / "src" / "petal_content_browser_client.cc"
    client_h = repo_root / "chromium" / "src" / "petal_content_browser_client.h"
    if not client_h.is_file() or not client_cc.is_file():
        violations.append("Missing PetalContentBrowserClient header/source under chromium/src/")
    else:
        combined = client_h.read_text(encoding="utf-8") + "\n" + client_cc.read_text(encoding="utf-8")
        for hook in REQUIRED_BROWSER_CLIENT_HOOKS:
            if hook not in combined:
                violations.append(f"PetalContentBrowserClient missing required override hook: {hook}")
        if not re.search(
            r"IsPrivacySandboxReportingDestinationAttested\([^)]*\)\s*\{[^}]*return\s+false;",
            client_cc.read_text(encoding="utf-8"),
            flags=re.DOTALL,
        ):
            violations.append(
                "PetalContentBrowserClient::IsPrivacySandboxReportingDestinationAttested must return false"
            )

    return violations, metrics


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Verify Petal Chromium //content patch surface.")
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    parser.add_argument("--json", action="store_true", help="Emit JSON output.")
    args = parser.parse_args(argv)

    violations, metrics = run_surface_audit(args.repo_root.resolve())
    if args.json:
        print(json.dumps({"ok": not violations, "metrics": metrics, "violations": violations}, indent=2))
    elif violations:
        print("FAIL: Chromium patch surface audit found violations:")
        for item in violations:
            print(f"  - {item}")
    else:
        print(
            f"PASS: Chromium //content patch surface verified "
            f"(mode={metrics['mode']}, public_surface_lines={metrics['public_surface_lines']}, "
            f"core_patch_lines={metrics['core_patch_lines']}, "
            f"public_surface_ratio={metrics['public_surface_ratio']:.2%}, zero //chrome deps)."
        )
    return 1 if violations else 0


if __name__ == "__main__":
    raise SystemExit(main())
