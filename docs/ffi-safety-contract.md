# Petal Browser — `petal::ffi` Safety, Allocator & Threading Contract

This document records the permanent ownership, allocator isolation, re-entrancy defense, and thread-model invariants enforced by `crates/petal-ffi` and `chromium/src/BUILD.gn`.

---

## 1. Single `#[cxx::bridge]` Boundary

- **Location**: `crates/petal-ffi/src/bridge.rs` (namespace `petal::ffi`).
- **Invariant**: Exactly **one** `#[cxx::bridge(namespace = "petal::ffi")]` exists in the workspace, audited by `.agents/skills/audit-ffi-safety/scripts/check_ffi_bridge.py`.
- **Zero Raw Pointers**: No `*mut` or `*const` pointers cross the FFI boundary. All operations use:
  - Opaque C++ handle `cxx::UniquePtr<PetalHostBridge>` + pinned receivers `Pin<&mut PetalHostBridge>` / `&PetalHostBridge`.
  - Shared `#[repr(u8)]` enums (`FfiProfileMode`, `FfiTabLifecycleState`, `FfiReloadMode`, `FfiMemoryPressureLevel`, `FfiNavigationKind`, `FfiThrottleDecision`, `FfiStatusCode`, `FfiEventKind`).
  - Shared POD/value structs (`FfiRuntimeOptions`, `FfiCreateTabParams`, `FfiTabSnapshot`, `FfiSerializedHistory`, `FfiEngineEvent`, `FfiUrlThrottleRequest`, etc.).
- **Chromium GN Integration**: `chromium/src/BUILD.gn` wires `rust_static_library("petal_ffi")` with `cxx_bindings = [ "crates/petal-ffi/src/bridge.rs" ]` and `public_configs = [ ":petal_public_config" ]` (staged into `<chromium>/src/petal/crates/` by `scripts/ci/build_content.py`, zero `../../` escapes above `//`), while Cargo builds compile the local C++20 `PetalHostBridge` host via `crates/petal-ffi/build.rs` (`cxx-build`).
- **`-fno-exceptions` UTF-8 Safety**: C++ -> Rust string conversion uses `rust::String::lossy(...)` so Chromium builds compiled with `-fno-exceptions` never throw or abort on malformed UTF-8 byte sequences.

---

## 2. Dual-Allocator Ownership Contract (`mimalloc` vs `PartitionAlloc`)

| Allocation Type | Owning Allocator | Allocation Site | Deallocation Site |
| :--- | :--- | :--- | :--- |
| `cxx::UniquePtr<PetalHostBridge>` | Chromium `PartitionAlloc` (C++ `std::make_unique`) | `create_petal_host_bridge` (C++) | `~PetalHostBridge` via `cxx` C++ delete thunk |
| `PetalHostBridge` internal containers (`std::map`, `std::string`, `WebContents`) | Chromium `PartitionAlloc` | C++ `PetalHostBridge` methods | C++ RAII destructors (`~PetalHostBridge`) |
| `String` / `rust::String` and `Vec<T>` / `rust::Vec<T>` across FFI | Rust global allocator (`mimalloc` / `PetalAllocator`) | Rust or `cxxbridge1$string$init` / `cxxbridge1$vec$...` | Rust drop glue (`cxxbridge1$string$drop` / `vec$drop`) |
| Borrowed `&str` / `rust::Str` arguments | Caller-owned (borrowed for call frame only) | Rust caller | Never freed or retained by C++ past function return |

- **Zero Cross-Allocator Frees**: Neither side ever calls `malloc`/`free` on a pointer owned by the other allocator.
- **Same-Thread Rust Deallocation**: `ContentEngineAdapter` is `!Send` and `!Sync` via `petal_core::ThreadAffinityGuard`. All Rust buffers and queued `FfiEngineEvent` payloads are drained and dropped on the originating UI thread, avoiding the 1.97x cross-thread memory retention penalty.

---

## 3. Re-entrancy & Mid-Callback Tab-Close `UaF` Defense

1. **Opaque `bridge_token: u64` (Zero Raw Rust Pointers in C++)**:
   - C++ never stores a raw pointer to `ContentEngineAdapter`. Each instance allocates a monotonic `bridge_token: u64` registered in `EventRouter` (`crates/petal-ffi/src/events.rs`).
2. **Bounded Non-Blocking MPSC Event Channel (`EVENT_QUEUE_CAPACITY = 1024`)**:
   - `extern "Rust" fn on_engine_event(event: FfiEngineEvent)` NEVER invokes user callbacks and NEVER mutates `ContentEngineAdapter` inside a C++ stack frame.
   - Instead, it performs a non-blocking `SyncSender::try_send(event)` under a short `RwLock::read()`. If the queue is full during a C++ event burst, the overflow counter increments and C++ returns immediately (zero backpressure deadlock).
3. **Value-Copy Before Callback in C++**:
   - `PetalHostBridge` copies all event fields into a stack-allocated `FfiEngineEvent` and releases all map lookups/iterators BEFORE calling `petal::ffi::on_engine_event`. Closing a tab mid-callback cannot invalidate iterators or trigger `UaF`.
4. **Per-Tab Monotonic Generation Guard & Overflow Reconciliation**:
   - Every tab carries a monotonic `(tab_id, generation)` pair. During `ContentEngineAdapter::drain_events()` (invoked strictly AFTER C++ returns), stale events whose `(tab_id, generation)` no longer matches a live tab are dropped and counted (`stale_tab_events_rejected`).
   - If the bounded MPSC channel overflows during an extreme C++ burst (potentially dropping a C++-initiated `TabDestroyed`), `drain_events()` detects the overflow counter delta, reconciles `live_tabs` against C++ `tab_snapshot`, removes vanished tabs, and synthesizes `EngineEvent::TabDestroyed` so stale events can never bypass the generation guard.
5. **Unwind & Panic Containment**:
   - `drain_events()` completes all `live_tabs` state updates BEFORE invoking user callbacks and wraps callback dispatch in an RAII `DrainCallbackGuard` so a panicking user `EngineEventCallback` never wedges `draining = true` or drops the callback slot.
   - `on_url_throttle_check` wraps user `UrlThrottleCallback` execution in `std::panic::catch_unwind(AssertUnwindSafe(...))` and fails closed (`FfiThrottleDecision::Cancel`) on panic so `extern "Rust"` never unwinds or aborts across C++ `BrowserThread::IO`.
6. **Teardown Ordering in `Drop for ContentEngineAdapter`**:
   - `Drop` first asserts same-thread execution, unregisters `bridge_token` (so any C++ teardown callbacks become safe no-ops), invokes `bridge.shutdown()`, drops `UniquePtr<PetalHostBridge>` on the UI thread, and drains remaining Rust-allocated `FfiEngineEvent` items on the originating thread.

---

## 4. Thread-Model Safety (`BrowserThread::UI` & `BrowserThread::IO`)

- **Rust Compile-Time & Runtime Guard**: `ContentEngineAdapter` embeds `petal_core::ThreadAffinityGuard` (`!Send`, `!Sync`, runtime `ThreadId` check on every method and `Drop`), verified by `compile_fail` doctests.
- **C++ UI-Thread Guard**: `PetalHostBridge` records `ui_thread_id_` at construction (and checks `content::BrowserThread::CurrentlyOn(content::BrowserThread::UI)` under `PETAL_CHROMIUM_CONTENT=1`). Every UI entry point — including `EmitEvent` — rejects off-thread invocations with `FfiStatusCode::WrongThread` and increments `ui_thread_violations_`.
- **IO-Thread Adblock Throttle & UI Marshaling**:
  - `on_url_throttle_check(&FfiUrlThrottleRequest) -> FfiThrottleDecision` clones `Arc<UrlThrottleCallback>` under a short read lock, releases the lock before evaluating the filter inside `catch_unwind`, and fails closed (`FfiThrottleDecision::Cancel`) if the bridge token is unregistered or the handler panics.
  - Cross-thread C++ tasks marshal onto `BrowserThread::UI` via `PetalHostBridge::PostTaskToChannel(std::weak_ptr<UiTaskChannel>, ...)` so IO threads NEVER hold a raw `PetalHostBridge*` during teardown; `shutdown()` and `~PetalHostBridge()` atomically set `alive = false` and clear queued tasks under `UiTaskChannel::mutex`.
