#!/usr/bin/env python3
"""Petal Browser Antigravity lifecycle hook guard (`PreToolUse` and `Stop`).

Enforces three non-negotiable protections:
  1. Prevents accidental edits to protected acceptance/benchmark definitions unless
     explicitly unlocked (`PETAL_UNLOCK_PROTECTED=1` or `.agents/.unlock-protected`).
  2. Blocks forbidden `//chrome` includes/GN deps, Blink/V8 fork edits, and `wgpu` or
     Section 5C bloat Cargo additions on `PreToolUse`.
  3. Validates zero-bloat hygiene on `Stop` without hanging or failing open.

Fails closed on malformed payloads or unexpected exceptions.
"""

from __future__ import annotations

import importlib.util
import json
import os
import re
import sys
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
UNLOCK_SENTINEL = REPO_ROOT / ".agents" / ".unlock-protected"
ZERO_BLOAT_SCRIPT = (
    REPO_ROOT / ".agents" / "skills" / "audit-zero-bloat" / "scripts" / "check_zero_bloat.py"
)

PROTECTED_EXACT_PATHS = frozenset(
    {
        "agents.md",
        ".agents/hooks.json",
        ".agents/hooks/petal_guard.py",
        "crates/petal-core/src/budget.rs",
        "crates/petal-core/src/invariants.rs",
    }
)

PROTECTED_PREFIXES = (
    "benchmarks/",
    "scripts/tests/",
)

FORBIDDEN_CARGO_CRATES = (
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
    "webview2-com", "webview2-com-sys", "egui", "iced", "tao", "electron", "vulkan",
    "cef",
    "cef-sys",
    "qtwebengine",
    "webkit2gtk",
    "llama-cpp",
    "llama_cpp",
    "candle-core",
    "ort",
    "ethers",
    "alloy",
    "solana-sdk",
    "web3",
    "sentry",
    "opentelemetry",
    "posthog",
    "amplitude",
    "mixpanel",
)

FORBIDDEN_CARGO_PATTERNS = tuple(
    (
        crate,
        re.compile(
            rf"(?im)(?:^\s*['\"]?{re.escape(crate)}['\"]?\s*=|"
            rf"\bpackage\s*=\s*['\"]{re.escape(crate)}['\"]|"
            rf"\bcargo\s+add\b[^\n]*\b{re.escape(crate)}\b)"
        ),
    )
    for crate in FORBIDDEN_CARGO_CRATES
)

FORBIDDEN_CHROME_PATTERNS = (
    ("forbidden //chrome C++ include", re.compile(r'#\s*include\s*[<"]chrome/')),
    ("forbidden //chrome GN dependency", re.compile(r'["\']\s*//chrome(?:/|:)')),
    ("forbidden CEF include", re.compile(r'#\s*include\s*[<"](?:include/)?cef_')),
    ("forbidden QtWebEngine include", re.compile(r'#\s*include\s*[<"]QWebEngine')),
)

FORBIDDEN_SLINT_GPU_PATTERN = re.compile(
    r"""(?i)\b(?:renderer-femtovg|renderer-skia|renderer-wgpu|backend-winit-wgpu)\b"""
)

FORBIDDEN_BLINK_V8_PATH_RE = re.compile(
    r"(?i)(?:^|/)chromium/(?:src/)?(?:third_party/blink|v8)/"
)

WRITE_TOOLS = frozenset(
    {
        "write_file",
        "edit_file",
        "replace_file_content",
        "multi_replace_file_content",
        "write_to_file",
    }
)

MAX_STOP_CONTINUATIONS = 2


def _normalize_rel_path(raw_path: str, repo_root: Path = REPO_ROOT) -> str:
    """Normalizes a host or relative path to forward-slash lowercase relative to repo_root."""
    cleaned = raw_path.strip().replace("\\", "/")
    if not cleaned:
        return ""
    candidate = Path(raw_path)
    try:
        if candidate.is_absolute():
            rel = candidate.resolve().relative_to(repo_root.resolve())
            return rel.as_posix().lower()
    except ValueError:
        pass
    cleaned = re.sub(r"^\./+", "", cleaned)
    return cleaned.lower()


def is_protected_unlocked(repo_root: Path = REPO_ROOT) -> bool:
    """Returns True only when protected definitions are explicitly unlocked."""
    env_val = os.environ.get("PETAL_UNLOCK_PROTECTED", "").strip().lower()
    if env_val in {"1", "true", "yes", "unlock"}:
        return True
    sentinel = repo_root / ".agents" / ".unlock-protected"
    return sentinel.is_file()


def is_protected_path(rel_path: str) -> bool:
    """Checks whether a normalized relative path points to a protected contract/benchmark file."""
    if not rel_path:
        return False
    if rel_path in PROTECTED_EXACT_PATHS:
        return True
    return any(rel_path.startswith(prefix) for prefix in PROTECTED_PREFIXES)


def _extract_arg(args: dict[str, Any], *keys: str) -> str:
    for key in keys:
        val = args.get(key)
        if isinstance(val, str) and val:
            return val
    return ""


def _extract_written_text(args: dict[str, Any]) -> str:
    chunks: list[str] = []
    for key in ("content", "Content", "CodeContent", "replacement", "Replacement"):
        val = args.get(key)
        if isinstance(val, str):
            chunks.append(val)
    rc = args.get("ReplacementChunks") or args.get("replacementChunks")
    if isinstance(rc, list):
        for item in rc:
            if isinstance(item, dict):
                rep = item.get("ReplacementContent") or item.get("replacementContent")
                if isinstance(rep, str):
                    chunks.append(rep)
    return "\n".join(chunks)


def _check_cargo_content(text: str, rel_path: str) -> str | None:
    if rel_path == "crates/petal-ui/cargo.toml" and re.search(r"(?im)(?:^\s*|package\s*=\s*['\"])(?:petal-engine(?:-webview2)?|petal-ffi)\b", text):
        return "Native UI must not depend on an engine or its FFI bindings."
    for crate, pattern in FORBIDDEN_CARGO_PATTERNS:
        if crate in {"webview2-com", "webview2-com-sys"} and rel_path == "crates/petal-engine-webview2/cargo.toml":
            continue
        if pattern.search(text):
            return (
                f"Blocked forbidden crate '{crate}' in '{rel_path}' "
                "(violates zero-GPU chrome / Section 5C bloat exclusion in AGENTS.md)."
            )
    if "petal-chrome" in rel_path and FORBIDDEN_SLINT_GPU_PATTERN.search(text):
        return (
            f"Blocked GPU Slint renderer feature in '{rel_path}' "
            "(only `i-slint-renderer-software` is allowed as fallback)."
        )
    return None


def _check_source_content(text: str, rel_path: str) -> str | None:
    # Skip scanning guard/audit scripts and unit tests that legitimately define patterns.
    if rel_path.startswith((".agents/", "scripts/tests/")):
        return None
    for label, pattern in FORBIDDEN_CHROME_PATTERNS:
        if pattern.search(text):
            return (
                f"Blocked {label} in '{rel_path}' "
                "(Petal targets stripped Chromium //content ONLY; zero //chrome, CEF, or QtWebEngine)."
            )
    return None


def evaluate_pre_tool(payload: dict[str, Any], repo_root: Path = REPO_ROOT) -> dict[str, Any]:
    """Evaluates a `PreToolUse` payload and returns an Antigravity decision JSON object."""
    tool_call = payload.get("toolCall")
    if not isinstance(tool_call, dict):
        return {
            "decision": "deny",
            "reason": "petal_guard fail-closed: missing or invalid 'toolCall' object in PreToolUse payload.",
        }

    tool_name = str(tool_call.get("name", "")).strip().lower()
    args = tool_call.get("args")
    if not isinstance(args, dict):
        return {
            "decision": "deny",
            "reason": "petal_guard fail-closed: missing or invalid 'toolCall.args' object.",
        }

    if tool_name in WRITE_TOOLS:
        raw_path = _extract_arg(args, "path", "Path", "TargetFile", "targetFile")
        rel_path = _normalize_rel_path(raw_path, repo_root)
        written_text = _extract_written_text(args)

        if is_protected_path(rel_path) and not is_protected_unlocked(repo_root):
            return {
                "decision": "deny",
                "reason": (
                    f"Protected acceptance/benchmark definition '{rel_path}' cannot be modified "
                    "unless explicitly unlocked (set PETAL_UNLOCK_PROTECTED=1 or create "
                    ".agents/.unlock-protected)."
                ),
            }

        if FORBIDDEN_BLINK_V8_PATH_RE.search(rel_path):
            return {
                "decision": "deny",
                "reason": (
                    f"Blocked write to '{rel_path}': forking Blink or V8 internals is permanently "
                    "forbidden by AGENTS.md."
                ),
            }

        if rel_path.endswith("cargo.toml") or Path(rel_path).name == "cargo.toml":
            cargo_violation = _check_cargo_content(written_text, rel_path)
            if cargo_violation:
                return {"decision": "deny", "reason": cargo_violation}

        source_violation = _check_source_content(written_text, rel_path)
        if source_violation:
            return {"decision": "deny", "reason": source_violation}

        return {"decision": "allow"}

    if tool_name == "run_command":
        cmd = _extract_arg(args, "CommandLine", "commandLine", "command")
        if re.search(r"(?i)\bcargo\s+add\b", cmd):
            for crate, _ in FORBIDDEN_CARGO_PATTERNS:
                if crate in {"webview2-com", "webview2-com-sys"} and re.search(r"(?:-p|--package)\s+petal-engine-webview2(?:\s|$)", cmd):
                    continue
                if re.search(rf"(?i)(?<![\w-]){re.escape(crate)}(?![\w-])", cmd):
                    return {
                        "decision": "deny",
                        "reason": (
                            f"Blocked `cargo add` of forbidden crate '{crate}' "
                            "(violates AGENTS.md zero-GPU chrome / Section 5C exclusion)."
                        ),
                    }

        if not is_protected_unlocked(repo_root):
            # Guard against obvious shell overwrites/deletions of protected files.
            destructive_re = re.compile(
                r"(?i)(?:>|set-content|out-file|remove-item|\brm\b|\bdel\b|\bmv\b|\bsed\s+-i)"
            )
            if destructive_re.search(cmd):
                cmd_lower = cmd.replace("\\", "/").lower()
                for protected in PROTECTED_EXACT_PATHS:
                    if protected in cmd_lower:
                        return {
                            "decision": "deny",
                            "reason": (
                                f"Blocked shell modification targeting protected file '{protected}' "
                                "(set PETAL_UNLOCK_PROTECTED=1 to unlock)."
                            ),
                        }

        return {"decision": "allow"}

    return {"decision": "allow"}


def _load_zero_bloat_module(script_path: Path = ZERO_BLOAT_SCRIPT) -> Any:
    if not script_path.is_file():
        raise FileNotFoundError(f"zero-bloat validator missing at {script_path}")
    spec = importlib.util.spec_from_file_location("petal_check_zero_bloat", script_path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"failed to load module spec for {script_path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def evaluate_stop(
    payload: dict[str, Any],
    repo_root: Path = REPO_ROOT,
    zero_bloat_script: Path | None = None,
) -> dict[str, Any]:
    """Evaluates a `Stop` payload, validating zero-bloat hygiene without hanging or failing open."""
    termination_reason = str(payload.get("terminationReason", "")).strip().upper()
    if termination_reason in {
        "USER_CANCELED",
        "MAX_INVOCATIONS",
        "MAX_FORCED_INVOCATIONS",
        "MAX_TOKEN_BUDGET_EXCEEDED",
    }:
        return {"decision": "allow"}

    continuation_active = bool(payload.get("continuationActive", False))
    execution_num = int(payload.get("executionNum", 0) or 0)

    script = zero_bloat_script or (
        repo_root / ".agents" / "skills" / "audit-zero-bloat" / "scripts" / "check_zero_bloat.py"
    )
    try:
        mod = _load_zero_bloat_module(script)
        violations = mod.run_audit(repo_root)
    except Exception as exc:  # noqa: BLE001 - fail closed on Stop hook errors
        if continuation_active and execution_num >= MAX_STOP_CONTINUATIONS:
            return {
                "decision": "allow",
                "reason": (
                    f"Stop hook zero-bloat validator errored after {execution_num} continuations: {exc}"
                ),
            }
        return {
            "decision": "continue",
            "reason": (
                f"petal_guard fail-closed on Stop: zero-bloat validator failed to execute ({exc}). "
                "Restore .agents/skills/audit-zero-bloat/scripts/check_zero_bloat.py before stopping."
            ),
        }

    if not violations:
        return {"decision": "allow"}

    summary_lines = [f"- {v}" for v in violations[:8]]
    if len(violations) > 8:
        summary_lines.append(f"- ... and {len(violations) - 8} more violation(s)")
    details = "\n".join(summary_lines)

    if continuation_active and execution_num >= MAX_STOP_CONTINUATIONS:
        return {
            "decision": "allow",
            "reason": (
                f"Zero-bloat Stop gate hit max continuations ({MAX_STOP_CONTINUATIONS}) with "
                f"{len(violations)} remaining violation(s):\n{details}"
            ),
        }

    return {
        "decision": "continue",
        "reason": (
            f"Zero-bloat hygiene gate failed on Stop ({len(violations)} violation(s)). "
            f"Fix all issues before ending the turn:\n{details}"
        ),
    }


def main(argv: list[str] | None = None) -> int:
    args = argv if argv is not None else sys.argv[1:]
    mode = args[0].strip().lower() if args else "pre_tool"

    try:
        raw_stdin = sys.stdin.read()
        payload = json.loads(raw_stdin) if raw_stdin.strip() else {}
        if not isinstance(payload, dict):
            raise ValueError("hook stdin payload must be a JSON object")
    except Exception as exc:  # noqa: BLE001 - fail closed
        if mode == "stop":
            result = {
                "decision": "continue",
                "reason": f"petal_guard fail-closed on Stop: invalid stdin JSON ({exc}).",
            }
        else:
            result = {
                "decision": "deny",
                "reason": f"petal_guard fail-closed on PreToolUse: invalid stdin JSON ({exc}).",
            }
        print(json.dumps(result))
        return 0

    if mode == "pre_tool":
        result = evaluate_pre_tool(payload, REPO_ROOT)
    elif mode == "stop":
        result = evaluate_stop(payload, REPO_ROOT)
    else:
        result = {
            "decision": "deny",
            "reason": f"petal_guard fail-closed: unknown hook mode '{mode}'.",
        }

    print(json.dumps(result))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
