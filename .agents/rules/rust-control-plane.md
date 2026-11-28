---
trigger: glob
globs: "crates/**"
description: "Rust control-plane allocator discipline, unified SQLite WAL PRAGMAs, single FFI bridge, and crate DAG rules."
---

# Rust Control-Plane, Allocator & Storage Rules (`crates/**`)

These rules activate automatically whenever editing Rust crates under `crates/**`.

## 1. Allocator & Same-Thread Discipline
- Default production global allocator in `petal-app`: `mimalloc` (`#[global_allocator]` via `alloc-mimalloc`).
- Optional tuned Linux allocator (`alloc-jemalloc`): `dirty_decay_ms:1000,muzzy_decay_ms:1000,narenas:2`.
- Keep default bootstrap features free of external C/C++ build prerequisites on Windows 11 (`cargo check --workspace` must always pass out of the box).
- **Same-thread allocation/deallocation discipline**: Allocate and drop hot-path control-plane buffers on the **same thread** to avoid the **1.97x cross-thread retention** penalty. Wrap thread-local arenas/buffers in `petal_core::ThreadAffine<T>` (`!Send`, `!Sync`) and pass immutable snapshots or indices across threads.

## 2. Single FFI Boundary & Unsafe Isolation
- Exactly **one** `#[cxx::bridge(namespace = "petal::ffi")]` is permitted in the entire workspace, isolated inside `crates/petal-ffi/`.
- Keep `#![forbid(unsafe_code)]` enabled in `petal-core`, `petal-storage`, `petal-adblock`, and `petal-engine`.
- Never place `extern "C"` blocks or Chromium headers outside `petal-ffi` (OS-native UI bindings in `petal-chrome` are the only other permitted `unsafe` zone alongside `#[global_allocator]` in `petal-app`).

## 3. Unified SQLite WAL & Caching (`petal-storage`)
- Maintain a **single unified SQLite WAL database** applying all 8 mandatory PRAGMAs on every connection open:
  - `journal_mode=WAL`, `synchronous=NORMAL`, `page_size=4096`, `cache_size=-1024`, `temp_store=FILE`, `locking_mode=EXCLUSIVE`, `hard_heap_limit=4194304`, `mmap_size=0`.
- Use `FTS5` for local search and coalesce writes with **500 ms async write batching**.
- Bookmarks/history portability is **local HTML/JSON export/import only** (zero cloud sync or accounts).
- Keep HTTP `MemoryCache` capped strictly within **8–16 MB** (disk Simple Cache backing).

## 4. Filtering & Unidirectional Crate DAG
- `petal-adblock` targets `adblock-rust` **0.13.x** with precompiled FlatBuffers mmap (~**10.34 MB**) and zero network fetches during idle startup.
- Enforce strictly unidirectional dependencies: `petal-core` (Layer 0, zero UI/Chromium/FFI/SQLite deps) -> Layer 1 (`petal-ffi`, `petal-engine`, `petal-storage`, `petal-adblock`, `petal-chrome`) -> `petal-app` (Layer 2). Only `petal-engine` may depend on `petal-ffi`.
- Never add forbidden Section 5C crates or GPU chrome crates (`wgpu`, `vulkano`, `cef`, `tauri`, `wry`, LLM/crypto/telemetry SDKs).
