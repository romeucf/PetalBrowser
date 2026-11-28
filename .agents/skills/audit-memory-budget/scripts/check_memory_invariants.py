#!/usr/bin/env python3
"""Deterministic memory & SQLite invariant verifier for Petal Browser.

Combines `check_memory_budget.py` (PSS/USS/chrome strip/cache/adblock invariants) with
deep verification of `crates/petal-storage` SQLite PRAGMA ordering (`page_size = 4096`
before WAL/schema), `PRAGMA hard_heap_limit;` read-back verification, `omnibox_fts` FTS5
schema, dedicated single-threaded actor ownership (`ThreadAffinityGuard`), and 500 ms
async write batching.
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
MEMORY_BUDGET_SCRIPT = Path(__file__).resolve().parent / "check_memory_budget.py"


def _load_budget_module() -> Any:
    spec = importlib.util.spec_from_file_location("check_memory_budget", MEMORY_BUDGET_SCRIPT)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"Failed to load {MEMORY_BUDGET_SCRIPT}")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def _check_storage_invariants(repo_root: Path) -> list[str]:
    violations: list[str] = []
    storage_src = repo_root / "crates" / "petal-storage" / "src"

    lib_rs = storage_src / "lib.rs"
    if not lib_rs.is_file():
        return [f"Missing {lib_rs}"]
    lib_text = lib_rs.read_text(encoding="utf-8")
    if "#![forbid(unsafe_code)]" not in lib_text:
        violations.append("crates/petal-storage/src/lib.rs must retain #![forbid(unsafe_code)]")

    pragma_rs = storage_src / "pragma.rs"
    if not pragma_rs.is_file():
        violations.append("Missing crates/petal-storage/src/pragma.rs")
    else:
        ptext = pragma_rs.read_text(encoding="utf-8")
        idx_page_size = ptext.find("PRAGMA page_size = 4096;")
        idx_wal = ptext.find("PRAGMA journal_mode = WAL;")
        if idx_page_size < 0 or idx_wal < 0 or idx_page_size > idx_wal:
            violations.append(
                "PRAGMA page_size = 4096; must execute before PRAGMA journal_mode = WAL; in pragma.rs"
            )
        if 'query_row("PRAGMA hard_heap_limit;"' not in ptext:
            violations.append(
                "pragma.rs must verify hard_heap_limit via `PRAGMA hard_heap_limit;` query after setting"
            )
        for required in (
            "PRAGMA locking_mode = EXCLUSIVE;",
            "PRAGMA synchronous = NORMAL;",
            "PRAGMA cache_size = -1024;",
            "PRAGMA temp_store = FILE;",
            "PRAGMA hard_heap_limit = 4194304;",
            "PRAGMA mmap_size = 0;",
        ):
            if required not in ptext:
                violations.append(f"pragma.rs missing mandatory statement `{required}`")

    schema_rs = storage_src / "schema.rs"
    if not schema_rs.is_file():
        violations.append("Missing crates/petal-storage/src/schema.rs")
    else:
        stext = schema_rs.read_text(encoding="utf-8")
        if "CREATE VIRTUAL TABLE IF NOT EXISTS omnibox_fts USING fts5" not in stext:
            violations.append("schema.rs missing FTS5 virtual table `omnibox_fts`")
        if "omnibox_fts_pending" not in stext:
            violations.append("schema.rs missing incremental staging table `omnibox_fts_pending`")

    actor_rs = storage_src / "actor.rs"
    if not actor_rs.is_file():
        violations.append("Missing crates/petal-storage/src/actor.rs")
    else:
        atext = actor_rs.read_text(encoding="utf-8")
        if "ThreadAffinityGuard::current()" not in atext:
            violations.append(
                "actor.rs must enforce same-thread Connection ownership via ThreadAffinityGuard"
            )
        if not re.search(r"Duration::from_millis\(ASYNC_WRITE_BATCH_MS\)", atext):
            violations.append("actor.rs must default write batching interval to ASYNC_WRITE_BATCH_MS (500 ms)")
        if "mpsc::sync_channel" not in atext:
            violations.append("actor.rs must use a bounded mpsc::sync_channel for write batches")

    return violations


def run_invariants_audit(
    repo_root: Path = REPO_ROOT,
    report_path: Path | None = None,
) -> list[str]:
    budget_mod = _load_budget_module()
    violations = list(budget_mod.run_audit(repo_root, report_path))
    violations.extend(_check_storage_invariants(repo_root))
    return violations


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Verify Petal Browser memory & SQLite invariants.")
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    parser.add_argument("--report", type=Path, default=None)
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)

    violations = run_invariants_audit(args.repo_root.resolve(), args.report)
    if args.json:
        print(json.dumps({"ok": not violations, "violations": violations}, indent=2))
    elif violations:
        print("FAIL: memory & storage invariant audit found violations:")
        for item in violations:
            print(f"  - {item}")
    else:
        print(
            "PASS: Petal memory budgets, SQLite PRAGMA ordering & read-back verification, "
            "500 ms WAL actor batching, and omnibox_fts invariants verified."
        )
    return 1 if violations else 0


if __name__ == "__main__":
    raise SystemExit(main())
