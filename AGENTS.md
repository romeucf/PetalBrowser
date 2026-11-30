# Petal Browser — Architectural Constitution (AGENTS.md)

This document is the permanent, non-negotiable engineering constitution for the Petal Browser repository. Every human contributor, coding agent, and `/swarm` worker MUST obey every invariant below. Any pull request, patch, or generated code violating these rules MUST be rejected.

> Format constraint: Plain Markdown ONLY (no YAML frontmatter). Keep this file strictly under 16,000 bytes (comfortably below Antigravity's 24,000-byte single-file truncation limit) so it stays permanently inline without triggering demotion.

---

## 1. Engine Architecture

- **Web Engine**: Windows uses Evergreen WebView2 behind `petal-engine-webview2`. The optional Chromium backend uses the stripped `//content` API — Blink + V8 pointer compression + Skia Graphite.
- **Forbidden Wrappers**: Zero `//chrome`, zero CEF, zero QtWebEngine, zero Electron. WebView2 COM dependencies belong exclusively to the Windows engine crate. Native chrome in `petal-ui` owns the child HWND and remains CPU-only.
- **Bootstrap Abstraction**: All engine interactions MUST go through the Rust `EngineAdapter` trait defined in `petal-core`. During early bootstrap, `petal-engine` provides a zero-renderer stub adapter so control-plane, storage, filtering, and UI work proceed without requiring Chromium C++ headers or a local Chromium checkout.
- **Chromium Patch Discipline**:
  - **>95%** of all Chromium integration MUST reside in public `ContentBrowserClient` and `WebContentsDelegate` subclasses, explicit startup flags, and isolated GN build files.
  - **NEVER fork Blink or V8 internals.** Any proposed change touching Blink or V8 source trees is automatically out of scope.

---

## 2. Control Plane, Allocators & FFI

- **Control Plane**: Rust workspace coordinating tabs, navigation state, storage, filtering, policies, and native chrome.
- **Global Allocator**:
  - Default production allocator: `mimalloc` via `#[global_allocator]` in `petal-app`.
  - Optional Linux allocator feature (`alloc-jemalloc`): tuned `jemalloc` with exact configuration `dirty_decay_ms:1000,muzzy_decay_ms:1000,narenas:2`.
  - Early bootstrap default build uses a thin `#[global_allocator]` wrapper (`PetalAllocator`) with zero external C/C++ build prerequisites on Windows 11; enabling `alloc-mimalloc` or `alloc-jemalloc` swaps the inner allocator when the native C toolchain is active.
- **Same-Thread Allocation Discipline**:
  - Strictly allocate and deallocate control-plane buffers on the **same thread** to avoid the **1.97x cross-thread memory retention** penalty observed under cross-thread frees.
  - Thread-affine arenas and hot-path buffers MUST use `petal_core::thread_affinity::ThreadAffine<T>` (explicitly `!Send` and `!Sync`) and pass immutable/serialized messages or indices across thread boundaries rather than heap ownership.
- **FFI Boundary**:
  - Exactly **one** `#[cxx::bridge(namespace = "petal::ffi")]` in the entire workspace, isolated inside `petal-ffi`.
  - No scattered `extern "C"` blocks, raw bindgen dumps, or Chromium headers in any other crate.
- **Chromium Process Allocator**:
  - **PartitionAlloc MUST be preserved** untouched inside all `//content` processes (browser C++ side, renderer, GPU, utility). Never replace PartitionAlloc with Rust's global allocator inside Chromium processes.

---

## 3. Chrome UI (Thin OS-Native, CPU-Rendered)

- **Rendering Backends (OS-Native CPU Only)**:
  - **Windows**: Win32 + GDI / Direct2D (software/CPU path).
  - **macOS**: AppKit.
  - **Linux**: Wayland/X11 + Cairo, or GTK4 with `GSK_RENDERER=cairo`.
  - **Optional Fallback**: Slint with `i-slint-renderer-software` only.
- **Hard UI Resource Budgets**:
  - Chrome UI memory: **2–6 MB USS**.
  - Top chrome strip framebuffer: **1920x72** strip (~**540 KiB** RGBA/BGRA backing store).
  - **0 redundant GPU / wgpu / Vulkan / OpenGL / WebView contexts** owned by browser chrome.
- **Native Zero-Renderer Surfaces**:
  - Home (New Tab) and Bookmarks surfaces MUST be rendered natively by `petal-chrome` with **0 Blink renderers** spawned.

---

## 4. Storage, Caching & Content Filtering

### 4.1 Unified SQLite WAL Database (`petal-storage`)
All persistent browser state (history, bookmarks, sessions, metadata, full-text index) lives in a **single unified SQLite WAL database** with these mandatory PRAGMA settings applied on every connection open:

| PRAGMA / Setting | Mandatory Value | Purpose |
| :--- | :--- | :--- |
| `journal_mode` | `WAL` | Concurrent reads without write stalls |
| `synchronous` | `NORMAL` | Safe durability with low fsync overhead |
| `page_size` | `4096` | Aligns with OS virtual memory pages |
| `cache_size` | `-1024` | Hard 1,024 KiB (1 MiB) page cache cap |
| `temp_store` | `FILE` | Keeps temp B-trees off RAM |
| `locking_mode` | `EXCLUSIVE` | Single-process ownership, no SHM churn |
| `hard_heap_limit` | `4194304` | Hard 4 MiB SQLite heap ceiling |
| `mmap_size` | `0` | Disables SQLite mmap RSS/PSS inflation |
| Full-text search | `FTS5` | Local history/bookmark search |
| Write batching | `500 ms` async | Coalesces writes to minimize I/O wakeups |

### 4.2 HTTP & Memory Caching
- **Disk Cache**: Chromium disk HTTP Simple Cache.
- **In-Memory Cache**: Hard **8–16 MB** `MemoryCache` cap (default target: 8 MB, hard ceiling: 16 MB).

### 4.3 Network Filtering (`petal-adblock`)
- Engine: `adblock-rust` **0.13.x** backed by a precompiled FlatBuffers memory-mapped filter binary (~**10.34 MB** shared/mapped footprint).
- Hook point: Chromium `ContentBrowserClient::CreateURLLoaderThrottles` via the `petal-ffi` / `petal-engine` throttle bridge.
- Zero filter-list network fetches during idle startup.

---

## 5. Target PSS Memory Budgets & CI Regression Gate

Every release and CI memory benchmark MUST conform to the following system-wide targets:

| Scenario | Target PSS | Hard Constraints |
| :--- | :--- | :--- |
| **Idle Startup** | **116.0 MB** | **64.0 MB USS**, **0 renderers**, **0 network requests** |
| **1 Active Tab** | **192.0 MB** | Single site-isolated renderer + active compositor |
| **10 Mixed Tabs** | **427.0 MB** | Active tab + aggressive background tab discarding/freezing |
| **30 Mixed Tabs** | **437.0 MB** | Near-flat scaling via lifecycle discard & low control-plane overhead |

- **CI Hard Gate**: Any **>5% PSS regression** on any benchmark scenario MUST fail the CI build.
  - Max allowed CI ceilings (+5%): Idle `121.8 MB`, 1 tab `201.6 MB`, 10 tabs `448.35 MB`, 30 tabs `458.85 MB`.
  - Idle startup MUST assert `renderer_count == 0` and `network_requests == 0`.

---

## 6. Bloat Exclusion List (Section 5C — Strictly Forbidden)

The following feature categories are **permanently banned** from Petal. Never add crates, flags, UI surfaces, background tasks, or Chromium targets for any of these:

1. **Local LLMs / AI sidebars** (no embedded inference engines, chat drawers, or page summarizers).
2. **Crypto / Web3 / rewards** (no built-in wallets, token incentives, or chain RPCs).
3. **Cloud sync / accounts** (no sign-in flows, cloud profiles, or remote sync daemons; **local HTML/JSON export/import only**).
4. **Telemetry / analytics / Field Trials** (no metrics upload, crash-ping beacons, UMA, Finch, or A/B experiments).
5. **Speculative preloading / prerendering / aggressive DNS prefetch** (no hidden background loads).
6. **News feeds / sponsored NTP / coupons** (no content recommendations, sponsored tiles, or shopping assistants).
7. **Built-in VPN / email / RSS / social sidebars** (no bundled non-browser apps or sidebar messengers).
8. **Post-close background processes / Startup Boost** (closing the last window terminates 100% of Petal processes).
9. **Privacy Sandbox** (no Topics API, FLEDGE / Protected Audience, or Attribution Reporting).
10. **Heavy WebUI Settings / Print Preview** (no Angular/Polymer/Lit WebUI settings or PDF renderer print preview).

---

## 7. Workspace Crate Partitioning & `/swarm` Ownership

The Rust workspace enforces a **strictly unidirectional dependency DAG** so `/swarm` sessions can assign disjoint crate ownership without merge conflicts:

```text
Layer 0: petal-core          (zero UI, zero Chromium headers, zero SQLite/FFI deps)
            ▲
Layer 1: ├── petal-ffi       (sole #[cxx::bridge(namespace = "petal::ffi")] boundary)
         ├── petal-engine-webview2 (Windows STA controllers; depends on petal-core)
         ├── petal-engine    (depends on petal-core + petal-ffi; EngineAdapter, //content flags)
         ├── petal-storage   (depends on petal-core only; SQLite WAL, FTS5, 500ms batcher, export/import)
         ├── petal-adblock   (depends on petal-core only; adblock-rust 0.13.x FlatBuffers mmap contract)
         └── petal-chrome    (depends on petal-core only; OS-native CPU strip, native Home/Bookmarks)
            ▲
Layer 2: petal-browser       (interactive composition root: petal-ui + selected engine)
         petal-app           (binary composition root; #[global_allocator], startup lifecycle)
```

### Disjoint Ownership Rules
- **NEVER** add circular dependencies or upward edges (Layer 0 -> Layer 1 -> Layer 2 ONLY).
- **NEVER** add cross-edges between Layer 1 siblings (`petal-storage`, `petal-adblock`, `petal-chrome` MUST NOT depend on each other or on `petal-ffi`/`petal-engine`). Only `petal-engine` depends on `petal-ffi`.
- **`petal-core` purity rule**: `petal-core` MUST remain pure Rust with zero UI toolkits, zero Chromium headers, zero C/C++ build scripts, and zero OS windowing bindings.
- When delegating via `/swarm`, assign each worker strictly to one crate directory (`crates/<crate-name>/`) and restrict cross-crate trait changes to `petal-core` first.

---

## 8. Build, Verification & Code Quality Gates

- **Windows 11 Bootstrap Guarantee**: Every crate in the default workspace feature set MUST compile immediately via `cargo check --workspace` on Windows 11 with **zero external C++ build prerequisites** (no `cl.exe`, no Chromium checkout, no `cxx-build` required in default features).
- **Mandatory Pre-Commit / CI Verification Commands** (all MUST exit `0`):
  1. `AGENTS.md` size & format check: plain Markdown, no YAML frontmatter, `2000 < bytes <= 16000`.
  2. `cargo check --workspace`
  3. `cargo clippy --workspace --all-targets -- -D warnings`
  4. `cargo fmt --all -- --check`
- **Rust Standards**:
  - Edition 2024, `#![forbid(unsafe_code)]` in `petal-core`, `petal-storage`, `petal-adblock`, and `petal-engine` (unsafe code isolated strictly to `petal-ffi`, WebView2 COM in `petal-engine-webview2`, OS-native bindings in `petal-ui` and `petal-chrome`, and `#[global_allocator]` wiring in `petal-app`).
  - No `unwrap()`/`expect()` on fallible runtime I/O or FFI boundaries outside tests; return typed `Result` errors.
  - Keep unit tests deterministic, offline (0 network requests), and fast.
