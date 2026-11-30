#!/usr/bin/env python3
"""Petal Browser stripped Chromium //content CI build orchestrator.

Composes `chromium/config/args.base.gn` + OS overlay (`args.win.gn` / `args.linux.gn` /
`args.mac.gn`) + `args.ci.gn` (`cc_wrapper = "sccache"`), syncs a shallow upstream Chromium
tag via depot_tools (`--no-history`), stages isolated embedder sources from `chromium/src/`
into `<chromium>/src/petal/`, builds `petal_content_lib`, and packages headers + static/import
libs + `libpetal_content` shared binary + SHA-256 manifest.

Use `--dry-run` locally to validate composed `args.gn`, `chromium/src/BUILD.gn`, depot_tools
availability, and Cloudflare R2 sccache configuration without requiring Chromium locally.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
from dataclasses import dataclass
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
CONFIG_DIR = REPO_ROOT / "chromium" / "config"
EMBEDDER_SRC_DIR = REPO_ROOT / "chromium" / "src"
DEFAULT_CHROMIUM_TAG = "159.0.8154.34"

VALID_TARGETS = ("windows-x64", "linux-x64", "macos-arm64")
VALID_SCCACHE_RW_MODES = frozenset({"READ_ONLY", "READ_WRITE"})

REQUIRED_GN_ASSERTIONS = (
    ('cc_wrapper = "sccache"', "sccache compiler wrapper"),
    ("use_partition_alloc = true", "PartitionAlloc preservation"),
    ("use_partition_alloc_as_malloc = true", "PartitionAlloc as malloc"),
    ("v8_enable_pointer_compression = true", "V8 pointer compression"),
    ("skia_use_dawn = true", "Skia Graphite Dawn backend"),
    ("enable_rust = true", "Rust static library support for petal_ffi"),
    ("enable_extensions = false", "Section 5C: extensions disabled"),
    ("enable_pdf = false", "Section 5C: PDF renderer disabled"),
    ("enable_print_preview = false", "Section 5C: Print Preview disabled"),
    ("enable_reporting = false", "Section 5C: reporting/telemetry disabled"),
    ("enable_background_mode = false", "Section 5C: post-close background mode disabled"),
    ("disable_fieldtrial_testing_config = true", "Section 5C: field trial testing config disabled"),
)

ALLOWED_BUILD_GN_DEPS = frozenset(
    {
        ":petal_ffi",
        "//base",
        "//base/allocator/partition_allocator/src/partition_alloc:partition_alloc",
        "//cc",
        "//content/public/app",
        "//content/public/browser",
        "//content/public/common",
        "//content/public/renderer",
        "//components/embedder_support",
        "//components/input",
        "//gpu/command_buffer/common",
        "//net",
        "//services/network/public/cpp",
        "//third_party/blink/public/common",
        "//ui/accessibility:ax_base",
        "//ui/base",
        "//ui/events:events_base",
        "//url",
    }
)


@dataclass(frozen=True)
class TargetLayout:
    """Platform-specific GN overlay file and packaged binary names."""

    target: str
    os_overlay_filename: str
    static_or_import_lib: str
    shared_binary: str


TARGET_LAYOUTS: dict[str, TargetLayout] = {
    "windows-x64": TargetLayout(
        target="windows-x64",
        os_overlay_filename="args.win.gn",
        static_or_import_lib="petal_content.lib",
        shared_binary="petal_content.dll",
    ),
    "linux-x64": TargetLayout(
        target="linux-x64",
        os_overlay_filename="args.linux.gn",
        static_or_import_lib="libpetal_content.a",
        shared_binary="libpetal_content.so",
    ),
    "macos-arm64": TargetLayout(
        target="macos-arm64",
        os_overlay_filename="args.mac.gn",
        static_or_import_lib="libpetal_content.a",
        shared_binary="libpetal_content.dylib",
    ),
}


def generate_gn_args(target: str, config_dir: Path = CONFIG_DIR) -> str:
    """Composes `args.base.gn` + OS overlay (`args.<os>.gn`) + `args.ci.gn`."""
    layout = TARGET_LAYOUTS[target]
    overlay_files = [
        config_dir / "args.base.gn",
        config_dir / layout.os_overlay_filename,
        config_dir / "args.ci.gn",
    ]
    missing = [str(p) for p in overlay_files if not p.is_file()]
    if missing:
        raise FileNotFoundError(f"Missing required GN config file(s): {', '.join(missing)}")

    sections = [
        f"# Composed by scripts/ci/build_content.py for target `{target}`\n"
    ]
    for path in overlay_files:
        sections.append(f"# --- {path.name} ---\n" + path.read_text(encoding="utf-8").strip() + "\n")
    return "\n".join(sections)


def validate_gn_args(gn_args_text: str) -> list[str]:
    """Validates composed args.gn against all Petal architectural invariants."""
    errors: list[str] = []
    for needle, label in REQUIRED_GN_ASSERTIONS:
        if needle not in gn_args_text:
            errors.append(f"Composed args.gn missing required invariant `{needle}` ({label})")
    for line in gn_args_text.splitlines():
        if line.lstrip().startswith("#"):
            continue
        if re.search(r"//chrome(?:/|:)", line):
            errors.append("Composed args.gn references forbidden //chrome target")
        if re.search(r"(?i)^\s*use_partition_alloc(?:_as_malloc)?\s*=\s*false\b", line):
            errors.append("Composed args.gn disables PartitionAlloc")
    return errors


def validate_embedder_build_gn(build_gn_path: Path = EMBEDDER_SRC_DIR / "BUILD.gn") -> list[str]:
    """Verifies `chromium/src/BUILD.gn` strictly uses whitelisted public //content deps."""
    errors: list[str] = []
    if not build_gn_path.is_file():
        return [f"Missing isolated embedder GN file: {build_gn_path}"]

    text = build_gn_path.read_text(encoding="utf-8")
    if 'rust_static_library("petal_ffi")' not in text:
        errors.append("chromium/src/BUILD.gn missing rust_static_library(\"petal_ffi\") target")

    deps_match = re.search(r"deps\s*=\s*\[([^\]]*)\]", text, flags=re.DOTALL)
    if not deps_match:
        errors.append("chromium/src/BUILD.gn missing petal_content deps block")
    else:
        found_deps = set(re.findall(r'"([^"]+)"', deps_match.group(1)))
        disallowed = sorted(found_deps - ALLOWED_BUILD_GN_DEPS)
        missing = sorted(ALLOWED_BUILD_GN_DEPS - found_deps)
        if disallowed:
            errors.append(
                f"chromium/src/BUILD.gn contains non-whitelisted deps: {', '.join(disallowed)}"
            )
        if missing:
            errors.append(
                f"chromium/src/BUILD.gn missing expected public //content deps: {', '.join(missing)}"
            )

    for lineno, line in enumerate(text.splitlines(), start=1):
        stripped = line.lstrip()
        if stripped.startswith("#"):
            continue
        if re.match(r"^\s*assert_no_deps\s*=\s*\[\s*\"//chrome/\*\"\s*\]\s*$", line):
            continue
        if re.search(r'["\']\s*//chrome(?:/|:)', line):
            errors.append(f"Forbidden //chrome GN dependency at chromium/src/BUILD.gn:{lineno}")

    return errors


def inspect_depot_tools() -> dict[str, Any]:
    """Checks for depot_tools binaries (`gclient`, `gn`, `autoninja`) on PATH."""
    tools = ("gclient", "gn", "autoninja")
    resolved = {tool: shutil.which(tool) for tool in tools}
    missing = [tool for tool, loc in resolved.items() if loc is None]
    return {
        "present": not missing,
        "tools": resolved,
        "missing": missing,
    }


def inspect_sccache_config(env: dict[str, str] | None = None) -> dict[str, Any]:
    """Inspects sccache binary and Cloudflare R2 environment variables."""
    source = env if env is not None else dict(os.environ)
    bucket = source.get("SCCACHE_BUCKET", "").strip()
    endpoint = source.get("SCCACHE_ENDPOINT", "").strip()
    region = source.get("SCCACHE_REGION", "").strip()
    prefix = source.get("SCCACHE_S3_KEY_PREFIX", "").strip()
    rw_mode = source.get("SCCACHE_S3_RW_MODE", "").strip()

    errors: list[str] = []
    warnings: list[str] = []

    sccache_bin = shutil.which("sccache")
    if sccache_bin is None:
        warnings.append("`sccache` not found on PATH (expected on CI build runners)")

    if endpoint and ".r2.cloudflarestorage.com" in endpoint.lower() and region and region != "auto":
        errors.append(
            f"Invalid SCCACHE_REGION='{region}' for Cloudflare R2 endpoint (must be 'auto')"
        )

    if rw_mode and rw_mode not in VALID_SCCACHE_RW_MODES:
        errors.append(
            f"Invalid SCCACHE_S3_RW_MODE='{rw_mode}' (must be READ_ONLY or READ_WRITE)"
        )

    missing_r2_vars = [
        name
        for name, value in (
            ("SCCACHE_BUCKET", bucket),
            ("SCCACHE_ENDPOINT", endpoint),
            ("SCCACHE_REGION", region),
            ("SCCACHE_S3_KEY_PREFIX", prefix),
            ("SCCACHE_S3_RW_MODE", rw_mode),
        )
        if not value
    ]
    if missing_r2_vars:
        warnings.append(
            "Cloudflare R2 sccache env vars not set locally: " + ", ".join(missing_r2_vars)
        )

    return {
        "sccache_bin": sccache_bin,
        "bucket_configured": bool(bucket),
        "endpoint_configured": bool(endpoint),
        "region": region or None,
        "key_prefix": prefix or None,
        "rw_mode": rw_mode or None,
        "errors": errors,
        "warnings": warnings,
    }


def _run_step(cmd: list[str], cwd: Path) -> None:
    print(f"[build_content] Running: {' '.join(cmd)} (cwd={cwd})")
    subprocess.run(cmd, cwd=str(cwd), check=True)


def sync_chromium_shallow(workspace_dir: Path, chromium_tag: str) -> Path:
    """Syncs a shallow upstream Chromium release tag via depot_tools (--no-history)."""
    workspace_dir.mkdir(parents=True, exist_ok=True)
    gclient_file = workspace_dir / ".gclient"
    gclient_spec = (
        'solutions = [\n'
        '  {\n'
        '    "name": "src",\n'
        '    "url": "https://chromium.googlesource.com/chromium/src.git",\n'
        '    "managed": False,\n'
        '    "custom_deps": {},\n'
        '    "custom_vars": {"checkout_pgo_profiles": False},\n'
        '  },\n'
        ']\n'
    )
    gclient_file.write_text(gclient_spec, encoding="utf-8")
    _run_step(
        [
            "gclient",
            "sync",
            "--no-history",
            "--nohooks",
            "--shallow",
            "--revision",
            f"src@refs/tags/{chromium_tag}",
        ],
        cwd=workspace_dir,
    )
    _run_step(["gclient", "runhooks"], cwd=workspace_dir)
    return workspace_dir / "src"


def apply_isolated_embedder_wiring(repo_root: Path, chromium_src: Path) -> None:
    """Stages isolated Petal embedder and Rust FFI sources into `src/petal/`."""
    petal_src = repo_root / "chromium" / "src"
    dest = chromium_src / "petal"
    if not petal_src.is_dir():
        raise FileNotFoundError(f"Isolated embedder source directory not found: {petal_src}")
    if dest.exists():
        shutil.rmtree(dest)
    shutil.copytree(petal_src, dest)

    # Stage Layer 0 (`petal-core`) and Layer 1 (`petal-ffi`) sources under
    # `<chromium>/src/petal/crates/` so `//petal/BUILD.gn` never uses `../..`
    # paths escaping Chromium's `//` source root.
    staged_subdirs = (
        ("crates/petal-core/src", "crates/petal-core/src"),
        ("crates/petal-ffi/src", "crates/petal-ffi/src"),
        ("crates/petal-ffi/cpp", "crates/petal-ffi/cpp"),
    )
    for src_rel, dst_rel in staged_subdirs:
        src_dir = repo_root / src_rel
        if not src_dir.is_dir():
            raise FileNotFoundError(f"Required FFI/core source directory not found: {src_dir}")
        shutil.copytree(src_dir, dest / dst_rel)


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def package_prebuilt_bundle(
    chromium_src: Path,
    gn_out_dir: Path,
    out_dir: Path,
    target: str,
    chromium_tag: str,
) -> Path:
    """Packages headers, static/import libs, libpetal_content binary, and SHA-256 manifest."""
    layout = TARGET_LAYOUTS[target]
    out_dir.mkdir(parents=True, exist_ok=True)
    staging = out_dir / "_staging"
    if staging.exists():
        shutil.rmtree(staging)

    (staging / "include").mkdir(parents=True)
    (staging / "lib").mkdir(parents=True)
    (staging / "bin").mkdir(parents=True)

    header_src = chromium_src / "petal" / "include"
    if header_src.is_dir():
        for header in header_src.rglob("*.h"):
            rel = header.relative_to(header_src)
            dest = staging / "include" / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(header, dest)

    # The Windows GN toolchain emits <output>.dll.lib. Keep the SDK's
    # established import library name when staging it for consumers.
    import_lib = (
        f"{layout.shared_binary}.lib"
        if target == "windows-x64"
        else layout.static_or_import_lib
    )
    lib_src = gn_out_dir / import_lib
    bin_src = gn_out_dir / layout.shared_binary
    if not lib_src.is_file() or not bin_src.is_file():
        raise FileNotFoundError(
            f"Expected build outputs missing in {gn_out_dir}: "
            f"{import_lib}, {layout.shared_binary}"
        )
    shutil.copy2(lib_src, staging / "lib" / layout.static_or_import_lib)
    shutil.copy2(bin_src, staging / "bin" / layout.shared_binary)

    bundle_manifest = {
        "schema_version": 1,
        "chromium_tag": chromium_tag,
        "target": target,
        "static_or_import_lib": f"lib/{layout.static_or_import_lib}",
        "shared_binary": f"bin/{layout.shared_binary}",
        "invariants": {
            "zero_chrome": True,
            "partition_alloc_preserved": True,
            "v8_pointer_compression": True,
            "skia_graphite": True,
        },
    }
    (staging / "bundle_manifest.json").write_text(
        json.dumps(bundle_manifest, indent=2) + "\n", encoding="utf-8"
    )

    archive_name = f"petal-content-{chromium_tag}-{target}.tar.gz"
    archive_path = out_dir / archive_name
    with tarfile.open(archive_path, "w:gz") as tar:
        for item in sorted(staging.rglob("*")):
            if item.is_file():
                tar.add(item, arcname=item.relative_to(staging).as_posix())

    digest = _sha256_file(archive_path)
    (out_dir / "SHA256SUMS.txt").write_text(f"{digest}  {archive_name}\n", encoding="utf-8")
    shutil.rmtree(staging)
    return archive_path


def run_dry_run(target: str, chromium_tag: str) -> tuple[bool, dict[str, Any]]:
    """Validates composed args.gn, BUILD.gn deps, depot_tools presence, and sccache R2 config."""
    gn_args = generate_gn_args(target)
    gn_errors = validate_gn_args(gn_args)
    build_gn_errors = validate_embedder_build_gn()
    depot_info = inspect_depot_tools()
    sccache_info = inspect_sccache_config()

    all_errors = [*gn_errors, *build_gn_errors, *sccache_info["errors"]]
    summary: dict[str, Any] = {
        "mode": "dry-run",
        "target": target,
        "chromium_tag": chromium_tag,
        "gn_configs": [
            "chromium/config/args.base.gn",
            f"chromium/config/{TARGET_LAYOUTS[target].os_overlay_filename}",
            "chromium/config/args.ci.gn",
        ],
        "gn_args_valid": not gn_errors,
        "build_gn_valid": not build_gn_errors,
        "gn_args_lines": len(gn_args.splitlines()),
        "depot_tools": depot_info,
        "sccache": sccache_info,
        "errors": all_errors,
        "ok": not all_errors,
    }
    return not all_errors, summary


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Build or dry-run validate stripped Chromium //content (petal_content_lib)."
    )
    parser.add_argument("--target", choices=VALID_TARGETS, required=True)
    parser.add_argument("--chromium-tag", default=DEFAULT_CHROMIUM_TAG)
    parser.add_argument("--workspace-dir", type=Path, default=REPO_ROOT / "build" / "chromium")
    parser.add_argument("--out-dir", type=Path, default=None)
    parser.add_argument("--dry-run", action="store_true", help="Validate args.gn, BUILD.gn, depot_tools, and sccache.")
    parser.add_argument("--json", action="store_true", help="Emit JSON summary.")
    args = parser.parse_args(argv)

    out_dir = args.out_dir or (REPO_ROOT / "dist" / f"content-{args.target}")

    if args.dry_run:
        ok, summary = run_dry_run(args.target, args.chromium_tag)
        if args.json:
            print(json.dumps(summary, indent=2))
        else:
            status = "PASS" if ok else "FAIL"
            print(
                f"{status}: build_content.py --dry-run (target={args.target}, "
                f"tag={args.chromium_tag}, gn_args_valid={summary['gn_args_valid']}, "
                f"build_gn_valid={summary['build_gn_valid']})"
            )
            print(f"  GN layers: {' + '.join(summary['gn_configs'])}")
            print(
                f"  depot_tools present: {summary['depot_tools']['present']} "
                f"(missing: {', '.join(summary['depot_tools']['missing']) or 'none'})"
            )
            print(
                f"  sccache binary: {summary['sccache']['sccache_bin'] or 'not on PATH'} | "
                f"rw_mode={summary['sccache']['rw_mode'] or 'unset'} | "
                f"region={summary['sccache']['region'] or 'unset'}"
            )
            for warn in summary["sccache"]["warnings"]:
                print(f"  [note] {warn}")
            for err in summary["errors"]:
                print(f"  [error] {err}")
        return 0 if ok else 1

    ok, summary = run_dry_run(args.target, args.chromium_tag)
    if not ok:
        print("FAIL: Pre-build invariant validation failed:", summary["errors"], file=sys.stderr)
        return 1
    if not summary["depot_tools"]["present"]:
        print(
            f"FAIL: depot_tools missing required binaries: {summary['depot_tools']['missing']}",
            file=sys.stderr,
        )
        return 1

    chromium_src = sync_chromium_shallow(args.workspace_dir.resolve(), args.chromium_tag)
    apply_isolated_embedder_wiring(REPO_ROOT, chromium_src)

    gn_out_dir = chromium_src / "out" / "Release"
    gn_out_dir.mkdir(parents=True, exist_ok=True)
    (gn_out_dir / "args.gn").write_text(generate_gn_args(args.target), encoding="utf-8")

    _run_step(["gn", "gen", "out/Release"], cwd=chromium_src)
    _run_step(["autoninja", "-C", "out/Release", "petal:petal_content_lib"], cwd=chromium_src)
    if shutil.which("sccache"):
        subprocess.run(["sccache", "--show-stats"], check=False)

    archive_path = package_prebuilt_bundle(
        chromium_src=chromium_src,
        gn_out_dir=gn_out_dir,
        out_dir=out_dir.resolve(),
        target=args.target,
        chromium_tag=args.chromium_tag,
    )
    print(f"PASS: Packaged prebuilt //content bundle -> {archive_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
