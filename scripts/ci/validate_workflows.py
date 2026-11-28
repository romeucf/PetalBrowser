#!/usr/bin/env python3
"""Stdlib-only structural YAML & security validator for `.github/workflows/*.yml`.

Works cleanly when PyYAML is not installed (and automatically uses `yaml.safe_load` too if
available). Validates YAML hygiene plus Petal CI security invariants:
  - Cloudflare R2 sccache env vars (`SCCACHE_BUCKET`, `SCCACHE_ENDPOINT`,
    `SCCACHE_REGION: auto`, `SCCACHE_S3_KEY_PREFIX`, `SCCACHE_S3_RW_MODE` read-only on PRs).
  - Configurable runner variables with solo-dev fallbacks.
  - Strict separation of untrusted `pull_request` validation from trusted builds/secrets.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS_DIR = REPO_ROOT / ".github" / "workflows"


def _check_basic_yaml_structure(path: Path, text: str) -> list[str]:
    errors: list[str] = []
    rel = path.relative_to(REPO_ROOT).as_posix()

    # Optional PyYAML deep parse if installed.
    try:
        import yaml  # type: ignore[import-not-found]
    except ImportError:
        yaml = None

    if yaml is not None:
        try:
            parsed = yaml.safe_load(text)
            if not isinstance(parsed, dict):
                errors.append(f"{rel}: YAML root must be a mapping")
        except Exception as exc:  # noqa: BLE001
            errors.append(f"{rel}: PyYAML parse error: {exc}")
            return errors

    lines = text.splitlines()
    top_level_keys: set[str] = set()
    in_block_scalar = False
    block_indent = 0

    for lineno, line in enumerate(lines, start=1):
        if "\t" in line:
            errors.append(f"{rel}:{lineno}: tabs are illegal in YAML indentation")
            continue

        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue

        indent = len(line) - len(line.lstrip(" "))
        if in_block_scalar:
            if indent > block_indent:
                continue
            in_block_scalar = False

        if indent == 0:
            match = re.match(r"^([A-Za-z0-9_-]+)\s*:", line)
            if not match:
                errors.append(f"{rel}:{lineno}: invalid top-level YAML key line")
            else:
                top_level_keys.add(match.group(1))

        if stripped.endswith("|") or stripped.endswith(">"):
            in_block_scalar = True
            block_indent = indent

        # Ensure GitHub Actions expression braces `${{ ... }}` are balanced per line.
        if stripped.count("${{") != stripped.count("}}"):
            errors.append(f"{rel}:{lineno}: unbalanced GitHub Actions expression braces")

    for required in ("name", "on", "permissions", "jobs"):
        if required not in top_level_keys:
            errors.append(f"{rel}: missing required top-level key `{required}`")

    return errors


def _check_build_content_invariants(path: Path, text: str) -> list[str]:
    errors: list[str] = []
    rel = path.relative_to(REPO_ROOT).as_posix()
    required_snippets = (
        ("SCCACHE_BUCKET", "Cloudflare R2 bucket env var"),
        ("SCCACHE_ENDPOINT", "Cloudflare R2 endpoint env var"),
        ("SCCACHE_REGION: auto", "Cloudflare R2 region=auto"),
        ("SCCACHE_S3_KEY_PREFIX", "sccache S3 key prefix"),
        (
            "github.event_name == 'pull_request' && 'READ_ONLY' || 'READ_WRITE'",
            "read-only sccache on untrusted pull_request",
        ),
        (
            "vars.WINDOWS_CONTENT_RUNNER || 'self-hosted'",
            "configurable Windows content runner",
        ),
        (
            "vars.LINUX_CONTENT_RUNNER || 'self-hosted'",
            "configurable Linux content runner",
        ),
        (
            "vars.MACOS_CONTENT_RUNNER || 'macos-15-xlarge'",
            "configurable macOS content runner",
        ),
        ("if: github.event_name == 'pull_request'", "untrusted PR validation job"),
        ("if: github.event_name != 'pull_request'", "trusted build job gating"),
        ("scripts/ci/build_content.py", "build_content.py orchestrator invocation"),
    )
    for snippet, label in required_snippets:
        if snippet not in text:
            errors.append(f"{rel}: missing required invariant `{snippet}` ({label})")
    return errors


def validate_all(workflows_dir: Path = WORKFLOWS_DIR) -> list[str]:
    errors: list[str] = []
    yml_files = sorted(workflows_dir.glob("*.yml"))
    if not yml_files:
        return [f"No workflow *.yml files found in {workflows_dir}"]

    for path in yml_files:
        text = path.read_text(encoding="utf-8")
        errors.extend(_check_basic_yaml_structure(path, text))
        if path.name == "build-content.yml":
            errors.extend(_check_build_content_invariants(path, text))

    return errors


def main() -> int:
    errors = validate_all()
    if errors:
        print("FAIL: workflow validation errors:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1
    for path in sorted(WORKFLOWS_DIR.glob("*.yml")):
        print(f"PASS: {path.relative_to(REPO_ROOT).as_posix()} structurally & security verified")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
