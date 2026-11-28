#!/usr/bin/env python3
"""Deterministic memory budget auditor for Petal Browser.

Checks static budget invariants in the Rust workspace and optionally validates a JSON
benchmark report against the 5% CI PSS regression gate and idle startup constraints.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[4]

PSS_TARGETS_MB: dict[str, float] = {
    "idle_pss_mb": 116.0,
    "one_tab_pss_mb": 192.0,
    "ten_tabs_pss_mb": 427.0,
    "thirty_tabs_pss_mb": 437.0,
}

CI_REGRESSION_MAX_RATIO = 0.05
IDLE_USS_MAX_MB = 64.0
CHROME_UI_USS_MAX_MB = 6.0


def _check_static_invariants(repo_root: Path) -> list[str]:
    violations: list[str] = []

    budget_rs = repo_root / "crates" / "petal-core" / "src" / "budget.rs"
    if not budget_rs.is_file():
        violations.append(f"Missing required budget definition file: {budget_rs}")
    else:
        text = budget_rs.read_text(encoding="utf-8")
        expected_patterns = (
            ("CI 5% PSS regression ratio", r"CI_PSS_REGRESSION_MAX_RATIO:\s*f64\s*=\s*0\.05;"),
            ("Idle USS target 64.0 MB", r"IDLE_STARTUP_USS_TARGET_MB:\s*f64\s*=\s*64\.0;"),
            ("Chrome strip width 1920", r"CHROME_STRIP_WIDTH_PX:\s*u32\s*=\s*1920;"),
            ("Chrome strip height 72", r"CHROME_STRIP_HEIGHT_PX:\s*u32\s*=\s*72;"),
            ("Chrome UI USS max 6 MiB", r"CHROME_UI_USS_MAX_BYTES:\s*usize\s*=\s*6\s*\*\s*1024\s*\*\s*1024;"),
            ("HTTP MemoryCache min 8 MiB", r"HTTP_MEMORY_CACHE_MIN_BYTES:\s*usize\s*=\s*8\s*\*\s*1024\s*\*\s*1024;"),
            ("HTTP MemoryCache max 16 MiB", r"HTTP_MEMORY_CACHE_MAX_BYTES:\s*usize\s*=\s*16\s*\*\s*1024\s*\*\s*1024;"),
            ("Idle startup PSS 116.0 MB", r"target_pss_mb:\s*116\.0,"),
            ("1 active tab PSS 192.0 MB", r"target_pss_mb:\s*192\.0,"),
            ("10 mixed tabs PSS 427.0 MB", r"target_pss_mb:\s*427\.0,"),
            ("30 mixed tabs PSS 437.0 MB", r"target_pss_mb:\s*437\.0,"),
        )
        for label, pattern in expected_patterns:
            if not re.search(pattern, text):
                violations.append(f"Static budget invariant missing or altered ({label}) in budget.rs")

    storage_rs = repo_root / "crates" / "petal-storage" / "src" / "lib.rs"
    if not storage_rs.is_file():
        violations.append(f"Missing storage contract file: {storage_rs}")
    else:
        text = storage_rs.read_text(encoding="utf-8")
        required_pragmas = (
            "PRAGMA journal_mode = WAL;",
            "PRAGMA synchronous = NORMAL;",
            "PRAGMA page_size = 4096;",
            "PRAGMA cache_size = -1024;",
            "PRAGMA temp_store = FILE;",
            "PRAGMA locking_mode = EXCLUSIVE;",
            "PRAGMA hard_heap_limit = 4194304;",
            "PRAGMA mmap_size = 0;",
        )
        for pragma in required_pragmas:
            if pragma not in text:
                violations.append(f"Missing mandatory SQLite PRAGMA `{pragma}` in petal-storage")
        if not re.search(r"ASYNC_WRITE_BATCH_MS:\s*u64\s*=\s*500;", text):
            violations.append("Missing 500 ms ASYNC_WRITE_BATCH_MS constant in petal-storage")

    adblock_rs = repo_root / "crates" / "petal-adblock" / "src" / "lib.rs"
    if not adblock_rs.is_file():
        violations.append(f"Missing adblock contract file: {adblock_rs}")
    else:
        text = adblock_rs.read_text(encoding="utf-8")
        if "FLATBUFFERS_MMAP_BUDGET_BYTES" not in text:
            violations.append("Missing FLATBUFFERS_MMAP_BUDGET_BYTES in petal-adblock")

    return violations


def evaluate_benchmark_report(report: dict[str, Any]) -> list[str]:
    """Evaluates a benchmark telemetry dictionary against all hard PSS/USS/idle ceilings."""
    violations: list[str] = []

    for metric, target_mb in PSS_TARGETS_MB.items():
        if metric not in report:
            continue
        observed = float(report[metric])
        ceiling = target_mb * (1.0 + CI_REGRESSION_MAX_RATIO)
        if observed > ceiling + 1e-9:
            regression_pct = ((observed - target_mb) / target_mb) * 100.0
            violations.append(
                f"{metric}={observed:.2f} MB exceeds 5% CI ceiling {ceiling:.2f} MB "
                f"(target {target_mb:.1f} MB, +{regression_pct:.2f}%)"
            )

    if "idle_uss_mb" in report:
        idle_uss = float(report["idle_uss_mb"])
        if idle_uss > IDLE_USS_MAX_MB + 1e-9:
            violations.append(
                f"idle_uss_mb={idle_uss:.2f} MB exceeds hard idle USS target {IDLE_USS_MAX_MB:.1f} MB"
            )

    if "idle_renderers" in report and int(report["idle_renderers"]) != 0:
        violations.append(
            f"idle_renderers={report['idle_renderers']} violates 0-renderer idle startup invariant"
        )

    if "idle_network_requests" in report and int(report["idle_network_requests"]) != 0:
        violations.append(
            f"idle_network_requests={report['idle_network_requests']} violates 0-network idle invariant"
        )

    if "chrome_ui_uss_mb" in report:
        chrome_uss = float(report["chrome_ui_uss_mb"])
        if chrome_uss > CHROME_UI_USS_MAX_MB + 1e-9:
            violations.append(
                f"chrome_ui_uss_mb={chrome_uss:.2f} MB exceeds 2-6 MB chrome UI USS ceiling"
            )

    return violations


def run_audit(repo_root: Path = REPO_ROOT, report_path: Path | None = None) -> list[str]:
    """Runs static and optional benchmark report memory-budget checks."""
    violations = _check_static_invariants(repo_root)
    if report_path is not None:
        if not report_path.is_file():
            violations.append(f"Benchmark report not found: {report_path}")
        else:
            data = json.loads(report_path.read_text(encoding="utf-8"))
            if not isinstance(data, dict):
                violations.append("Benchmark report JSON root must be an object")
            else:
                violations.extend(evaluate_benchmark_report(data))
    return violations


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Audit Petal Browser memory budgets.")
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    parser.add_argument("--report", type=Path, default=None, help="Optional benchmark JSON report.")
    parser.add_argument("--json", action="store_true", help="Emit JSON output.")
    args = parser.parse_args(argv)

    violations = run_audit(args.repo_root.resolve(), args.report)
    if args.json:
        print(json.dumps({"ok": not violations, "violations": violations}, indent=2))
    elif violations:
        print("FAIL: memory budget audit found violations:")
        for item in violations:
            print(f"  - {item}")
    else:
        print("PASS: all Petal memory budget invariants verified.")

    return 1 if violations else 0


if __name__ == "__main__":
    raise SystemExit(main())
