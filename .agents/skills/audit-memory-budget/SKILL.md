---
name: audit-memory-budget
description: >-
  Audits Petal Browser PSS/USS memory budgets, SQLite PRAGMA caps, HTTP MemoryCache bounds,
  chrome strip framebuffer size, and the 5% CI PSS regression gate. Use after any change
  affecting allocators, caching, storage, chrome rendering, or tab lifecycle (Phases 1-5).
---

# Audit Memory Budget (`/audit-memory-budget`)

Verifies both static memory-budget invariants in the workspace and (when provided) live benchmark JSON telemetry against Petal's hard PSS/USS ceilings.

## Budgets Enforced
- **Idle startup**: `116.0 MB` PSS (CI ceiling `121.8 MB`), `64.0 MB` USS, `0` renderers, `0` network requests.
- **1 active tab**: `192.0 MB` PSS (CI ceiling `201.6 MB`).
- **10 mixed tabs**: `427.0 MB` PSS (CI ceiling `448.35 MB`).
- **30 mixed tabs**: `437.0 MB` PSS (CI ceiling `458.85 MB`).
- **Chrome UI**: `2–6 MB` USS, `1920x72` strip (`552,960` bytes / `540 KiB`).
- **SQLite WAL**: `page_size=4096`, `cache_size=-1024`, `hard_heap_limit=4194304`, `mmap_size=0`, `500 ms` write batching.
- **HTTP MemoryCache**: `8–16 MiB`; **`adblock-rust` FlatBuffers mmap**: `~10.34 MiB`.

## Procedure

1. Run the static budget audit:
   ```powershell
   python .agents/skills/audit-memory-budget/scripts/check_memory_budget.py
   ```
2. When validating a benchmark run, pass `--report <path-to-benchmark.json>`:
   ```powershell
   python .agents/skills/audit-memory-budget/scripts/check_memory_budget.py --report benchmarks/latest.json --json
   ```
3. Treat any exit code `!= 0` as a hard CI failure. Never relax thresholds in `crates/petal-core/src/budget.rs` or `AGENTS.md`.
