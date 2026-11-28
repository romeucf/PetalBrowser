#!/usr/bin/env python3
"""Automated CI >5% RAM regression blocker for Petal Browser.

Enforces Petal's constitutional PSS/USS/idle memory budgets and guards against
any >5% regression relative to both constitutional targets and an optional
historical baseline report.

Pure Python 3 standard library only (zero external dependencies).
"""

from __future__ import annotations

import argparse
import json
import math
import sys
from dataclasses import asdict, dataclass, field, replace
from pathlib import Path
from typing import Any

MAX_REGRESSION_RATIO: float = 0.05
MAX_REGRESSION_PCT: float = 5.0
EPSILON: float = 1e-9

PSS_TARGETS_MB: dict[str, float] = {
    "idle_pss_mb": 116.0,
    "one_tab_pss_mb": 192.0,
    "ten_tabs_pss_mb": 427.0,
    "thirty_tabs_pss_mb": 437.0,
}

IDLE_USS_MAX_MB: float = 64.0
CHROME_UI_USS_MAX_MB: float = 6.0

REQUIRED_SCENARIO_KEYS: tuple[str, ...] = (
    "idle_pss_mb",
    "one_tab_pss_mb",
    "ten_tabs_pss_mb",
    "thirty_tabs_pss_mb",
    "idle_uss_mb",
    "idle_renderers",
    "idle_network_requests",
)


@dataclass
class CheckRow:
    """Single evaluated metric row for JSON output and Markdown reporting."""

    metric: str
    target: str
    baseline: str
    observed: str
    delta_pct: str
    status: str


@dataclass
class RegressionVerdict:
    """Structured result of `evaluate_regression`."""

    ok: bool
    max_regression_pct: float
    violations: list[str] = field(default_factory=list)
    warnings: list[str] = field(default_factory=list)
    checks: list[CheckRow] = field(default_factory=list)

    def to_dict(self) -> dict[str, Any]:
        return {
            "ok": self.ok,
            "max_regression_pct": self.max_regression_pct,
            "violations": list(self.violations),
            "warnings": list(self.warnings),
            "checks": [asdict(row) for row in self.checks],
        }


def _parse_finite_non_negative_float(value: Any, field_name: str) -> float:
    """Validates that `value` is a finite, non-negative number (excluding bool)."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise ValueError(f"{field_name} must be a finite number, got {type(value).__name__}")
    num = float(value)
    if math.isnan(num) or math.isinf(num):
        raise ValueError(f"{field_name} must be finite (got {value!r})")
    if num < 0.0:
        raise ValueError(f"{field_name} must be non-negative (got {num})")
    return num


def _parse_non_negative_int(value: Any, field_name: str) -> int:
    """Validates that `value` is a non-negative integer (excluding bool/float)."""
    if isinstance(value, bool) or not isinstance(value, int):
        raise ValueError(f"{field_name} must be an integer, got {type(value).__name__}")
    if value < 0:
        raise ValueError(f"{field_name} must be non-negative (got {value})")
    return value


def _validate_regression_ratio(max_regression_ratio: float) -> float:
    """Validates that the regression ratio is in (0.0, MAX_REGRESSION_RATIO]."""
    if isinstance(max_regression_ratio, bool) or not isinstance(max_regression_ratio, (int, float)):
        raise ValueError("max_regression_ratio must be a finite number")
    ratio = float(max_regression_ratio)
    if math.isnan(ratio) or math.isinf(ratio) or ratio <= 0.0:
        raise ValueError(f"max_regression_ratio must be > 0.0 and finite (got {ratio!r})")
    if ratio > MAX_REGRESSION_RATIO + EPSILON:
        raise ValueError(
            f"max_regression_ratio={ratio:.4f} exceeds constitutional ceiling "
            f"{MAX_REGRESSION_RATIO:.4f} (5.0%)"
        )
    return min(ratio, MAX_REGRESSION_RATIO)


def evaluate_regression(
    report: dict[str, Any],
    baseline: dict[str, Any] | None = None,
    max_regression_ratio: float = MAX_REGRESSION_RATIO,
    require_all_scenarios: bool = False,
) -> RegressionVerdict:
    """Evaluates a benchmark report against constitutional budgets and optional baseline.

    Dual-gate evaluation:
      1. Constitutional gate: every present PSS scenario must be <= target * (1 + ratio),
         plus hard idle startup invariants and optional chrome UI USS / GPU UMA checks.
      2. Baseline gate: when `baseline` is provided, every shared PSS scenario must also
         be <= baseline[metric] * (1 + ratio), failing CI on >5% relative regression even
         if still under the constitutional ceiling.
    """
    ratio = _validate_regression_ratio(max_regression_ratio)
    max_pct = ratio * 100.0
    violations: list[str] = []
    warnings: list[str] = []
    checks: list[CheckRow] = []

    if not isinstance(report, dict):
        return RegressionVerdict(
            ok=False,
            max_regression_pct=max_pct,
            violations=["Benchmark report JSON root must be an object"],
        )

    if baseline is not None and not isinstance(baseline, dict):
        return RegressionVerdict(
            ok=False,
            max_regression_pct=max_pct,
            violations=["Baseline JSON root must be an object"],
        )

    # 1. PSS scenarios (constitutional + baseline dual gate)
    for metric, target_mb in PSS_TARGETS_MB.items():
        if metric not in report:
            if require_all_scenarios:
                msg = f"Missing required scenario '{metric}'"
                violations.append(msg)
                checks.append(
                    CheckRow(
                        metric=metric,
                        target=f"{target_mb:.2f} MB",
                        baseline="-",
                        observed="MISSING",
                        delta_pct="-",
                        status="FAIL",
                    )
                )
            continue

        try:
            observed = _parse_finite_non_negative_float(report[metric], metric)
        except ValueError as exc:
            violations.append(str(exc))
            checks.append(
                CheckRow(
                    metric=metric,
                    target=f"{target_mb:.2f} MB",
                    baseline="-",
                    observed=repr(report[metric]),
                    delta_pct="-",
                    status="FAIL",
                )
            )
            continue

        const_ceiling = target_mb * (1.0 + ratio)
        target_delta_pct = ((observed - target_mb) / target_mb) * 100.0
        row_failed = False

        if observed > const_ceiling + EPSILON:
            row_failed = True
            violations.append(
                f"{metric}={observed:.2f} MB exceeds {max_pct:.1f}% constitutional ceiling "
                f"{const_ceiling:.2f} MB (target {target_mb:.2f} MB, {target_delta_pct:+.2f}%)"
            )

        baseline_str = "-"
        delta_str = f"{target_delta_pct:+.2f}% vs target"
        if baseline is not None and metric in baseline:
            try:
                base_val = _parse_finite_non_negative_float(
                    baseline[metric], f"baseline.{metric}"
                )
            except ValueError as exc:
                row_failed = True
                violations.append(str(exc))
                baseline_str = repr(baseline[metric])
            else:
                baseline_str = f"{base_val:.2f} MB"
                if base_val == 0.0:
                    if observed > EPSILON:
                        row_failed = True
                        violations.append(
                            f"{metric}={observed:.2f} MB regressed from 0.00 MB baseline"
                        )
                    delta_str = f"{target_delta_pct:+.2f}% vs target (+inf% vs baseline)"
                else:
                    base_ceiling = base_val * (1.0 + ratio)
                    base_delta_pct = ((observed - base_val) / base_val) * 100.0
                    delta_str = (
                        f"{target_delta_pct:+.2f}% vs target, "
                        f"{base_delta_pct:+.2f}% vs baseline"
                    )
                    if observed > base_ceiling + EPSILON:
                        row_failed = True
                        violations.append(
                            f"{metric}={observed:.2f} MB exceeds {max_pct:.1f}% baseline ceiling "
                            f"{base_ceiling:.2f} MB (baseline {base_val:.2f} MB, "
                            f"{base_delta_pct:+.2f}%)"
                        )

        checks.append(
            CheckRow(
                metric=metric,
                target=f"{target_mb:.2f} MB (max {const_ceiling:.2f})",
                baseline=baseline_str,
                observed=f"{observed:.2f} MB",
                delta_pct=delta_str,
                status="FAIL" if row_failed else "PASS",
            )
        )

    # 2. Hard idle startup USS invariant (<= 64.0 MB)
    if "idle_uss_mb" not in report:
        if require_all_scenarios:
            violations.append("Missing required idle metric 'idle_uss_mb'")
            checks.append(
                CheckRow(
                    metric="idle_uss_mb",
                    target=f"<= {IDLE_USS_MAX_MB:.2f} MB",
                    baseline="-",
                    observed="MISSING",
                    delta_pct="-",
                    status="FAIL",
                )
            )
    else:
        try:
            idle_uss = _parse_finite_non_negative_float(report["idle_uss_mb"], "idle_uss_mb")
        except ValueError as exc:
            violations.append(str(exc))
            checks.append(
                CheckRow(
                    metric="idle_uss_mb",
                    target=f"<= {IDLE_USS_MAX_MB:.2f} MB",
                    baseline="-",
                    observed=repr(report["idle_uss_mb"]),
                    delta_pct="-",
                    status="FAIL",
                )
            )
        else:
            delta_pct = ((idle_uss - IDLE_USS_MAX_MB) / IDLE_USS_MAX_MB) * 100.0
            failed = idle_uss > IDLE_USS_MAX_MB + EPSILON
            if failed:
                violations.append(
                    f"idle_uss_mb={idle_uss:.2f} MB exceeds hard idle USS target "
                    f"{IDLE_USS_MAX_MB:.2f} MB"
                )
            checks.append(
                CheckRow(
                    metric="idle_uss_mb",
                    target=f"<= {IDLE_USS_MAX_MB:.2f} MB",
                    baseline="-",
                    observed=f"{idle_uss:.2f} MB",
                    delta_pct=f"{delta_pct:+.2f}%",
                    status="FAIL" if failed else "PASS",
                )
            )

    # 3. Hard idle startup renderer & network invariants (== 0)
    for int_metric, label in (
        ("idle_renderers", "0-renderer idle startup invariant"),
        ("idle_network_requests", "0-network idle startup invariant"),
    ):
        if int_metric not in report:
            if require_all_scenarios:
                violations.append(f"Missing required idle metric '{int_metric}'")
                checks.append(
                    CheckRow(
                        metric=int_metric,
                        target="0",
                        baseline="-",
                        observed="MISSING",
                        delta_pct="-",
                        status="FAIL",
                    )
                )
            continue

        try:
            count = _parse_non_negative_int(report[int_metric], int_metric)
        except ValueError as exc:
            violations.append(str(exc))
            checks.append(
                CheckRow(
                    metric=int_metric,
                    target="0",
                    baseline="-",
                    observed=repr(report[int_metric]),
                    delta_pct="-",
                    status="FAIL",
                )
            )
        else:
            failed = count != 0
            if failed:
                violations.append(f"{int_metric}={count} violates {label}")
            checks.append(
                CheckRow(
                    metric=int_metric,
                    target="0",
                    baseline="-",
                    observed=str(count),
                    delta_pct="0" if count == 0 else f"+{count}",
                    status="FAIL" if failed else "PASS",
                )
            )

    # 4. Chrome UI USS invariant (when present: <= 6.0 MB)
    if "chrome_ui_uss_mb" in report:
        try:
            chrome_uss = _parse_finite_non_negative_float(
                report["chrome_ui_uss_mb"], "chrome_ui_uss_mb"
            )
        except ValueError as exc:
            violations.append(str(exc))
            checks.append(
                CheckRow(
                    metric="chrome_ui_uss_mb",
                    target=f"<= {CHROME_UI_USS_MAX_MB:.2f} MB",
                    baseline="-",
                    observed=repr(report["chrome_ui_uss_mb"]),
                    delta_pct="-",
                    status="FAIL",
                )
            )
        else:
            delta_pct = ((chrome_uss - CHROME_UI_USS_MAX_MB) / CHROME_UI_USS_MAX_MB) * 100.0
            failed = chrome_uss > CHROME_UI_USS_MAX_MB + EPSILON
            if failed:
                violations.append(
                    f"chrome_ui_uss_mb={chrome_uss:.2f} MB exceeds 2-6 MB chrome UI USS ceiling"
                )
            checks.append(
                CheckRow(
                    metric="chrome_ui_uss_mb",
                    target=f"<= {CHROME_UI_USS_MAX_MB:.2f} MB",
                    baseline="-",
                    observed=f"{chrome_uss:.2f} MB",
                    delta_pct=f"{delta_pct:+.2f}%",
                    status="FAIL" if failed else "PASS",
                )
            )

    # 5. Optional UMA GPU memory sanity check (fail closed on negative/NaN/inf)
    if "total_gpu_uma_mb" in report:
        try:
            gpu_uma = _parse_finite_non_negative_float(
                report["total_gpu_uma_mb"], "total_gpu_uma_mb"
            )
        except ValueError as exc:
            violations.append(str(exc))
            checks.append(
                CheckRow(
                    metric="total_gpu_uma_mb",
                    target=">= 0.00 MB (sanity)",
                    baseline="-",
                    observed=repr(report["total_gpu_uma_mb"]),
                    delta_pct="-",
                    status="FAIL",
                )
            )
        else:
            if gpu_uma > 0.0:
                warnings.append(
                    f"total_gpu_uma_mb={gpu_uma:.2f} MB reported (ensure chrome remains zero-GPU)"
                )
            checks.append(
                CheckRow(
                    metric="total_gpu_uma_mb",
                    target=">= 0.00 MB (sanity)",
                    baseline="-",
                    observed=f"{gpu_uma:.2f} MB",
                    delta_pct="0.00%",
                    status="PASS",
                )
            )

    return RegressionVerdict(
        ok=len(violations) == 0,
        max_regression_pct=max_pct,
        violations=violations,
        warnings=warnings,
        checks=checks,
    )


def render_markdown_summary(verdict: RegressionVerdict) -> str:
    """Renders a GitHub Actions Markdown summary table for a RegressionVerdict."""
    status_badge = "PASS" if verdict.ok else "FAIL"
    lines: list[str] = [
        f"## Petal RAM Regression Gate: {status_badge}",
        "",
        f"Max allowed regression: `{verdict.max_regression_pct:.2f}%`",
        "",
        "| Metric | Target / Limit | Baseline | Observed | Delta | Status |",
        "| :--- | :--- | :--- | :--- | :--- | :--- |",
    ]
    for row in verdict.checks:
        lines.append(
            f"| `{row.metric}` | {row.target} | {row.baseline} | "
            f"{row.observed} | {row.delta_pct} | **{row.status}** |"
        )

    if verdict.warnings:
        lines.extend(["", "### Warnings", ""])
        for w in verdict.warnings:
            lines.append(f"- {w}")

    if verdict.violations:
        lines.extend(["", "### Violations", ""])
        for v in verdict.violations:
            lines.append(f"- {v}")

    lines.append("")
    return "\n".join(lines)


def evaluate_benchmark_report(
    report: dict[str, Any],
    baseline: dict[str, Any] | None = None,
    max_regression_ratio: float = MAX_REGRESSION_RATIO,
    require_all_scenarios: bool = False,
) -> RegressionVerdict:
    """Validate both content-blocking treatments when given a petal-bench report."""
    if not isinstance(report, dict) or "petal_by_matrix" not in report:
        return evaluate_regression(report, baseline, max_regression_ratio, require_all_scenarios)

    verdict = evaluate_regression(report, baseline, max_regression_ratio, require_all_scenarios=True)
    if baseline is not None and not isinstance(baseline, dict):
        return verdict
    modes = report["petal_by_matrix"]
    known_modes = {"adblock-off", "adblock-on"}
    if not isinstance(modes, dict) or not modes or set(modes) - known_modes:
        verdict.violations.append("petal_by_matrix must contain valid Petal content-blocking treatments")
        verdict.ok = False
        return verdict

    declared = report.get("matrix_modes")
    if "matrix_modes" in report or "schema_version" in report:
        if (
            not isinstance(declared, list)
            or any(not isinstance(mode, str) for mode in declared)
            or len(declared) != len(modes)
            or set(declared) != set(modes)
        ):
            verdict.violations.append("matrix_modes must match the reported Petal treatments")
            verdict.ok = False
            return verdict

    historical_modes = baseline.get("petal_by_matrix") if baseline is not None else None
    if baseline is not None and "petal_by_matrix" in baseline and not isinstance(historical_modes, dict):
        verdict.violations.append("baseline.petal_by_matrix must be an object")
        verdict.ok = False
        return verdict

    if historical_modes is not None:
        for field in ("mode", "platform", "architecture", "pss_semantics"):
            if field in baseline and field in report and baseline[field] != report[field]:
                verdict.violations.append(f"Current report and historical baseline differ in {field}")

    for mode, metrics in sorted(modes.items()):
        mode_baseline = historical_modes.get(mode) if historical_modes is not None else baseline
        if baseline is not None and (
            not isinstance(mode_baseline, dict) or set(PSS_TARGETS_MB) - mode_baseline.keys()
        ):
            verdict.violations.append(f"{mode}: baseline must contain all four PSS metrics")
            continue
        component = evaluate_regression(
            metrics, mode_baseline, max_regression_ratio, require_all_scenarios=True
        )
        verdict.violations.extend(f"{mode}: {value}" for value in component.violations)
        verdict.warnings.extend(f"{mode}: {value}" for value in component.warnings)
        verdict.checks.extend(replace(row, metric=f"{mode}.{row.metric}") for row in component.checks)

    verdict.ok = not verdict.violations
    return verdict


def _load_json_object(path: Path, label: str) -> dict[str, Any]:
    if not path.is_file():
        raise FileNotFoundError(f"{label} file not found: {path}")
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, dict):
        raise ValueError(f"{label} JSON root must be an object")
    return data


def _run_self_test() -> int:
    """Runs deterministic self-tests covering all constitutional and baseline gates."""
    base_idle = {
        "idle_uss_mb": 64.0,
        "idle_renderers": 0,
        "idle_network_requests": 0,
        "chrome_ui_uss_mb": 5.5,
    }

    # 1. Exact target and exact +5.00% pass for all 4 scenarios
    exact_target = {
        **base_idle,
        "idle_pss_mb": 116.0,
        "one_tab_pss_mb": 192.0,
        "ten_tabs_pss_mb": 427.0,
        "thirty_tabs_pss_mb": 437.0,
    }
    v = evaluate_regression(exact_target, require_all_scenarios=True)
    assert v.ok, f"Expected exact target to pass, got: {v.violations}"

    exact_five_pct = {
        **base_idle,
        "idle_pss_mb": 121.8,
        "one_tab_pss_mb": 201.6,
        "ten_tabs_pss_mb": 448.35,
        "thirty_tabs_pss_mb": 458.85,
    }
    v = evaluate_regression(exact_five_pct, require_all_scenarios=True)
    assert v.ok, f"Expected exact +5.00% to pass, got: {v.violations}"

    # 2. Each of the 4 scenarios failing at +5.01%
    for metric, bad_val in (
        ("idle_pss_mb", 121.82),
        ("one_tab_pss_mb", 201.62),
        ("ten_tabs_pss_mb", 448.40),
        ("thirty_tabs_pss_mb", 458.90),
    ):
        bad_report = {**exact_target, metric: bad_val}
        v = evaluate_regression(bad_report, require_all_scenarios=True)
        assert not v.ok, f"Expected {metric}={bad_val} to fail"

    # 3. Idle invariants failing
    for key, bad_val in (
        ("idle_renderers", 1),
        ("idle_network_requests", 1),
        ("idle_uss_mb", 64.1),
    ):
        bad_report = {**exact_target, key: bad_val}
        v = evaluate_regression(bad_report, require_all_scenarios=True)
        assert not v.ok, f"Expected {key}={bad_val} to fail"

    # 4. Chrome UI USS > 6.0 failing
    v = evaluate_regression({**exact_target, "chrome_ui_uss_mb": 6.1})
    assert not v.ok, "Expected chrome_ui_uss_mb=6.1 to fail"

    # 5. Baseline regression gate (under constitutional ceiling, over +5% vs baseline)
    baseline = {"one_tab_pss_mb": 160.0}
    v_pass = evaluate_regression({"one_tab_pss_mb": 168.0}, baseline=baseline)
    assert v_pass.ok, f"Expected 168.0 vs 160.0 (+5.0%) to pass, got: {v_pass.violations}"
    v_fail = evaluate_regression({"one_tab_pss_mb": 168.5}, baseline=baseline)
    assert not v_fail.ok, "Expected 168.5 vs 160.0 (+5.31%) to fail even under 201.6 ceiling"

    # 6. Rejecting --max-regression-pct > 5.0 or <= 0.0
    for bad_ratio in (0.06, 0.0, -0.01, float("nan"), float("inf")):
        try:
            evaluate_regression(exact_target, max_regression_ratio=bad_ratio)
        except ValueError:
            pass
        else:
            raise AssertionError(f"Expected ValueError for max_regression_ratio={bad_ratio}")

    # 7. Missing required scenarios + NaN/negative inputs fail closed
    v_missing = evaluate_regression({"idle_pss_mb": 116.0}, require_all_scenarios=True)
    assert not v_missing.ok, "Expected missing scenarios with require_all_scenarios=True to fail"

    for bad_num in (float("nan"), float("inf"), -1.0):
        v_bad = evaluate_regression({"idle_pss_mb": bad_num})
        assert not v_bad.ok, f"Expected idle_pss_mb={bad_num!r} to fail closed"
        v_gpu = evaluate_regression({"idle_pss_mb": 116.0, "total_gpu_uma_mb": bad_num})
        assert not v_gpu.ok, f"Expected total_gpu_uma_mb={bad_num!r} to fail closed"

    # 8. Markdown summary generation produces a valid table
    md = render_markdown_summary(v_pass)
    assert "| Metric | Target / Limit | Baseline | Observed | Delta | Status |" in md
    assert "| `one_tab_pss_mb` |" in md
    assert "**PASS**" in md

    print("PASS: all check_ram_regression self-tests passed (8/8 groups).")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Enforce Petal Browser constitutional RAM budgets and >5% CI regression gate."
    )
    parser.add_argument(
        "--report", "--current", type=Path, default=None, help="Benchmark JSON report path."
    )
    parser.add_argument(
        "--baseline",
        type=Path,
        default=None,
        help="Optional historical baseline JSON report path.",
    )
    parser.add_argument(
        "--max-regression-pct",
        type=float,
        default=MAX_REGRESSION_PCT,
        help="Maximum allowed regression percentage in (0.0, 5.0]. Default: 5.0.",
    )
    parser.add_argument(
        "--require-all-scenarios",
        action="store_true",
        help="Require all 4 PSS scenarios plus idle_uss_mb, idle_renderers, idle_network_requests.",
    )
    parser.add_argument(
        "--markdown-summary",
        type=Path,
        default=None,
        help="Optional path to write a GitHub Actions Markdown summary table.",
    )
    parser.add_argument("--json", action="store_true", help="Emit structured JSON verdict.")
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in deterministic self-test suite and exit.",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        return _run_self_test()

    if args.report is None:
        parser.error("either --report <path> or --self-test is required")

    try:
        ratio = _validate_regression_ratio(args.max_regression_pct / 100.0)
        report = _load_json_object(args.report, "Benchmark report")
        baseline = (
            _load_json_object(args.baseline, "Baseline") if args.baseline is not None else None
        )
    except (FileNotFoundError, ValueError, json.JSONDecodeError) as exc:
        if args.json:
            print(json.dumps({"ok": False, "violations": [str(exc)], "warnings": [], "checks": []}, indent=2))
        else:
            print(f"FAIL: {exc}", file=sys.stderr)
        return 1

    verdict = evaluate_benchmark_report(
        report=report,
        baseline=baseline,
        max_regression_ratio=ratio,
        require_all_scenarios=args.require_all_scenarios,
    )

    if args.markdown_summary is not None:
        args.markdown_summary.parent.mkdir(parents=True, exist_ok=True)
        args.markdown_summary.write_text(render_markdown_summary(verdict), encoding="utf-8")

    if args.json:
        print(json.dumps(verdict.to_dict(), indent=2))
    elif verdict.ok:
        print(
            f"PASS: all RAM budget and <= {verdict.max_regression_pct:.2f}% "
            "regression checks passed."
        )
        for w in verdict.warnings:
            print(f"  WARN: {w}")
    else:
        print("FAIL: RAM regression gate failed:")
        for v in verdict.violations:
            print(f"  - {v}")

    return 0 if verdict.ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
