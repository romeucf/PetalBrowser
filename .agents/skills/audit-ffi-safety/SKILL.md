---
name: audit-ffi-safety
description: >-
  Audits Petal Browser FFI boundary hygiene: single #[cxx::bridge(namespace = "petal::ffi")]
  in petal-ffi, unsafe code isolation, unidirectional crate DAG purity, and PartitionAlloc
  preservation inside Chromium //content processes.
---

# Audit FFI Safety (`/audit-ffi-safety`)

Verifies that Rust/C++ boundaries remain strictly isolated and cannot drift into scattered `extern "C"` blocks, duplicate bridges, or circular crate dependencies.

## Invariants Enforced
- At most **one** `#[cxx::bridge(namespace = "petal::ffi")]` across the entire workspace, located exclusively inside `crates/petal-ffi/`.
- Zero `extern "C"` blocks outside `crates/petal-ffi/` and OS-native bindings in `crates/petal-chrome/`.
- `#![forbid(unsafe_code)]` enforced in `petal-core`, `petal-storage`, `petal-adblock`, and `petal-engine`.
- Strictly unidirectional workspace DAG (`petal-core` has zero dependencies; Layer 1 siblings have zero cross-edges except `petal-engine -> petal-ffi`).
- `PartitionAlloc` preserved untouched in all Chromium `//content` GN configs.

## Procedure

1. Run the deterministic FFI safety auditor:
   ```powershell
   python .agents/skills/audit-ffi-safety/scripts/check_ffi_safety.py
   ```
2. For CI or structured consumption, pass `--json`:
   ```powershell
   python .agents/skills/audit-ffi-safety/scripts/check_ffi_safety.py --json
   ```
3. Resolve every reported violation before merging or invoking `/swarm` handoffs.
