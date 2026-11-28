#!/usr/bin/env python3
"""Deterministic FFI bridge safety auditor for Petal Browser (`petal::ffi`).

Extends `check_ffi_safety.py` with deep bridge-level checks verifying:
- Exactly one `#[cxx::bridge(namespace = "petal::ffi")]` located in
  `crates/petal-ffi/src/bridge.rs` declaring `PetalHostBridge` and `extern "Rust"`.
- Zero raw C heap calls (`malloc`, `free`, `realloc`, `calloc`) inside
  `crates/petal-ffi/cpp/` (preserving dual-allocator isolation: PartitionAlloc vs mimalloc).
- Zero raw pointer parameters (`*mut` / `*const`) inside `crates/petal-ffi/src/bridge.rs`.
- Bounded non-blocking MPSC event queue (`sync_channel` + `try_send`) for C++ -> Rust callbacks.
- Compile-time + runtime `ThreadAffinityGuard` enforcement in `ContentEngineAdapter`.
- C++ `BrowserThread::UI` enforcement (`CheckUiThread` / `ui_thread_id_`) and
  UI-thread marshaling (`PostTaskToUiThread`).
- `crates/petal-ffi/build.rs` wires `cxx_build::bridge("src/bridge.rs")`.
- `chromium/src/BUILD.gn` declares `rust_static_library("petal_ffi")` with
  `cxx_bindings` targeting `crates/petal-ffi/src/bridge.rs`.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import re
import sys
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[4]
BASE_AUDIT_SCRIPT = Path(__file__).resolve().parent / "check_ffi_safety.py"

RAW_ALLOC_RE = re.compile(r"\b(?:std::)?(?:malloc|calloc|realloc|free)\s*\(")
RAW_PTR_RE = re.compile(r"\*(?:mut|const)\s+")
CXX_BRIDGE_NS_RE = re.compile(
    r'#\s*\[\s*cxx::bridge\s*\(\s*namespace\s*=\s*"petal::ffi"\s*\)\s*\]'
)
UNWRAP_EXPECT_RE = re.compile(r"\.(?:unwrap|expect)\s*\(")
GN_ESCAPE_RE = re.compile(r'"\s*\.\./\.\./')


def _strip_cfg_test_tail(source: str) -> str:
    """Truncates source at `#[cfg(test)]` so runtime checks ignore unit-test blocks."""
    idx = source.find("#[cfg(test)]")
    return source if idx == -1 else source[:idx]


def _strip_line_comments(source: str) -> str:
    return "\n".join(
        "" if line.lstrip().startswith("//") else line for line in source.splitlines()
    )


def _load_base_audit() -> Any:
    spec = importlib.util.spec_from_file_location("check_ffi_safety", BASE_AUDIT_SCRIPT)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"Unable to load base FFI auditor: {BASE_AUDIT_SCRIPT}")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def _check_bridge_rs(repo_root: Path) -> list[str]:
    violations: list[str] = []
    bridge_rs = repo_root / "crates" / "petal-ffi" / "src" / "bridge.rs"
    if not bridge_rs.is_file():
        return ["Missing single workspace bridge file: crates/petal-ffi/src/bridge.rs"]

    code = _strip_line_comments(bridge_rs.read_text(encoding="utf-8"))
    bridges = CXX_BRIDGE_NS_RE.findall(code)
    if len(bridges) != 1:
        violations.append(
            f"crates/petal-ffi/src/bridge.rs must contain exactly 1 "
            f'#[cxx::bridge(namespace = "petal::ffi")] (found {len(bridges)})'
        )
    if "type PetalHostBridge;" not in code:
        violations.append(
            "crates/petal-ffi/src/bridge.rs must declare opaque C++ `type PetalHostBridge;`"
        )
    if 'extern "Rust"' not in code:
        violations.append(
            'crates/petal-ffi/src/bridge.rs must declare `extern "Rust"` callbacks'
        )
    if RAW_PTR_RE.search(code):
        violations.append(
            "Raw pointer (`*mut`/`*const`) found in crates/petal-ffi/src/bridge.rs; "
            "use cxx::UniquePtr, Pin<&mut T>, value POD structs, or opaque tokens instead"
        )
    return violations


def _check_cpp_bridge(repo_root: Path) -> list[str]:
    violations: list[str] = []
    cpp_dir = repo_root / "crates" / "petal-ffi" / "cpp"
    header = cpp_dir / "petal_host_bridge.h"
    source = cpp_dir / "petal_host_bridge.cc"

    if not header.is_file() or not source.is_file():
        return [
            "Missing C++ PetalHostBridge files under crates/petal-ffi/cpp/ "
            "(expected petal_host_bridge.h and petal_host_bridge.cc)"
        ]

    for path in sorted(cpp_dir.glob("*.[ch]*")):
        rel = path.relative_to(repo_root).as_posix()
        code = _strip_line_comments(path.read_text(encoding="utf-8"))
        if RAW_ALLOC_RE.search(code):
            violations.append(
                f"Raw C heap call (malloc/free/calloc/realloc) in {rel} violates "
                "dual-allocator isolation (PartitionAlloc vs Rust allocator)"
            )

    cc_code = _strip_line_comments(source.read_text(encoding="utf-8"))
    if "CheckUiThread()" not in cc_code or "ui_thread_id_" not in cc_code:
        violations.append(
            "crates/petal-ffi/cpp/petal_host_bridge.cc must enforce UI-thread affinity "
            "(CheckUiThread / ui_thread_id_)"
        )
    if "PostTaskToUiThread" not in cc_code:
        violations.append(
            "crates/petal-ffi/cpp/petal_host_bridge.cc must implement UI-thread marshaling "
            "(PostTaskToUiThread)"
        )
    return violations


def _check_events_and_adapter(repo_root: Path) -> list[str]:
    violations: list[str] = []
    events_rs = repo_root / "crates" / "petal-ffi" / "src" / "events.rs"
    adapter_rs = repo_root / "crates" / "petal-ffi" / "src" / "adapter.rs"

    if not events_rs.is_file():
        violations.append("Missing crates/petal-ffi/src/events.rs bounded MPSC event router")
    else:
        events_code = _strip_line_comments(events_rs.read_text(encoding="utf-8"))
        if "sync_channel" not in events_code or "try_send" not in events_code:
            violations.append(
                "crates/petal-ffi/src/events.rs must enqueue C++ callbacks onto a bounded "
                "non-blocking MPSC channel (`sync_channel` + `try_send`)"
            )
        if "catch_unwind" not in events_code:
            violations.append(
                "crates/petal-ffi/src/events.rs must contain user throttle panics via `catch_unwind` "
                "so `extern \"Rust\"` never unwinds/aborts across C++ FFI"
            )

    if not adapter_rs.is_file():
        violations.append("Missing crates/petal-ffi/src/adapter.rs ContentEngineAdapter")
    else:
        adapter_code = _strip_line_comments(adapter_rs.read_text(encoding="utf-8"))
        if "impl EngineAdapter for ContentEngineAdapter" not in adapter_code:
            violations.append(
                "crates/petal-ffi/src/adapter.rs must implement `EngineAdapter for ContentEngineAdapter`"
            )
        if "ThreadAffinityGuard" not in adapter_code:
            violations.append(
                "crates/petal-ffi/src/adapter.rs must embed `ThreadAffinityGuard` "
                "for !Send/!Sync and same-thread Drop enforcement"
            )
        if "impl Drop for ContentEngineAdapter" not in adapter_code:
            violations.append(
                "crates/petal-ffi/src/adapter.rs must implement explicit same-thread Drop "
                "with token unregistration before C++ bridge teardown"
            )

    ffi_src_dir = repo_root / "crates" / "petal-ffi" / "src"
    for rs_path in sorted(ffi_src_dir.glob("*.rs")):
        rel = rs_path.relative_to(repo_root).as_posix()
        runtime_code = _strip_line_comments(
            _strip_cfg_test_tail(rs_path.read_text(encoding="utf-8"))
        )
        if UNWRAP_EXPECT_RE.search(runtime_code):
            violations.append(
                f"Fallible `.unwrap()`/`.expect()` found in runtime FFI code ({rel}); "
                "return typed `Result` errors per AGENTS.md Section 8"
            )
    return violations


def _check_build_and_gn(repo_root: Path) -> list[str]:
    violations: list[str] = []
    build_rs = repo_root / "crates" / "petal-ffi" / "build.rs"
    if not build_rs.is_file():
        violations.append("Missing crates/petal-ffi/build.rs for local cxx-build compilation")
    else:
        text = build_rs.read_text(encoding="utf-8")
        if 'cxx_build::bridge("src/bridge.rs")' not in text:
            violations.append(
                'crates/petal-ffi/build.rs must invoke `cxx_build::bridge("src/bridge.rs")`'
            )

    build_gn = repo_root / "chromium" / "src" / "BUILD.gn"
    if not build_gn.is_file():
        violations.append("Missing chromium/src/BUILD.gn")
    else:
        gn_text = build_gn.read_text(encoding="utf-8")
        if 'rust_static_library("petal_ffi")' not in gn_text:
            violations.append('chromium/src/BUILD.gn missing `rust_static_library("petal_ffi")`')
        if "cxx_bindings" not in gn_text or "crates/petal-ffi/src/bridge.rs" not in gn_text:
            violations.append(
                "chromium/src/BUILD.gn `petal_ffi` target must configure `cxx_bindings` "
                "referencing `crates/petal-ffi/src/bridge.rs`"
            )
        if GN_ESCAPE_RE.search(gn_text):
            violations.append(
                "chromium/src/BUILD.gn contains `../../` path that escapes Chromium's `//` "
                "source root when staged into `<chromium>/src/petal/BUILD.gn`"
            )
    return violations


def run_audit(repo_root: Path = REPO_ROOT) -> list[str]:
    base_mod = _load_base_audit()
    violations: list[str] = []
    violations.extend(base_mod.run_audit(repo_root))
    violations.extend(_check_bridge_rs(repo_root))
    violations.extend(_check_cpp_bridge(repo_root))
    violations.extend(_check_events_and_adapter(repo_root))
    violations.extend(_check_build_and_gn(repo_root))
    return violations


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Audit Petal Browser single cxx::bridge safety, allocator isolation, and threading."
    )
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    parser.add_argument("--json", action="store_true", help="Emit JSON output.")
    args = parser.parse_args(argv)

    violations = run_audit(args.repo_root.resolve())
    if args.json:
        print(json.dumps({"ok": not violations, "violations": violations}, indent=2))
    elif violations:
        print("FAIL: FFI bridge safety audit found violations:")
        for item in violations:
            print(f"  - {item}")
    else:
        print(
            "PASS: petal::ffi cxx::bridge verified "
            "(single bridge, zero raw pointers/malloc, bounded MPSC callbacks, "
            "BrowserThread::UI + same-thread Drop, PartitionAlloc preserved)."
        )
    return 1 if violations else 0


if __name__ == "__main__":
    raise SystemExit(main())
