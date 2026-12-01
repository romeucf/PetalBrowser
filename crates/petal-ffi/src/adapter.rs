//! Safe Rust [`ContentEngineAdapter`] implementing [`petal_core::EngineAdapter`]
//! over the opaque C++ `PetalHostBridge` (`cxx::UniquePtr<PetalHostBridge>`).
//!
//! # Safety & Lifecycle Guarantees
//! - Compile-time `!Send` and `!Sync` via [`ThreadAffinityGuard`].
//! - Runtime `ThreadId` check on every method AND on [`Drop`], guaranteeing that
//!   both Rust buffers (`mimalloc`) and C++ `PetalHostBridge` (`PartitionAlloc`)
//!   are destroyed on the exact originating `BrowserThread::UI` thread.
//! - Every C++ -> Rust callback is enqueued onto a bounded non-blocking MPSC channel
//!   and drained ONLY after the C++ call frame has unwound, eliminating re-entrancy
//!   deadlocks, aliasing UB, and mid-callback tab-close `UaF`.

use std::collections::HashMap;
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

use cxx::UniquePtr;
use petal_core::{
    CreateTabRequest, EngineAdapter, EngineError, EngineEvent, EngineEventCallback, FilterEngine,
    FindInPageOptions, FindInPageResult, HTTP_MEMORY_CACHE_MAX_BYTES, HTTP_MEMORY_CACHE_MIN_BYTES,
    HistoryEntry, MemoryPressureLevel, MemoryPurgeReport, NavigationTarget, PrintToPdfOptions,
    ProfileMode, ReloadMode, RendererProcessInfo, SerializedHistory, TabId, TabLifecycleState,
    TabSnapshot, ThreadAffinityGuard,
};

use crate::FfiRuntimeConfig;
use crate::bridge::ffi::{
    self, FfiCreateTabParams, FfiEngineEvent, FfiEventKind, FfiFindInPageOptions, FfiHistoryEntry,
    FfiHostRuntimeInfo, FfiMemoryPressureLevel, FfiNavigationKind, FfiPrintToPdfOptions,
    FfiProfileMode, FfiReloadMode, FfiRuntimeOptions, FfiSerializedHistory, FfiStatusCode,
    FfiTabLifecycleState, FfiThrottleDecision, PetalHostBridge,
};
use crate::events::{BridgeRegistration, UrlThrottleCallback, filter_engine_to_callback};

/// Incognito off-the-record RAM HTTP cache ceiling (16 MiB).
const INCOGNITO_RAM_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Default adaptive renderer process pool slot limit.
const DEFAULT_MAX_RENDERER_POOL_SLOTS: usize = 16;

/// Diagnostics snapshot exposing FFI safety counters for testing and telemetry-free inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeDiagnostics {
    /// Opaque monotonic bridge token assigned to this instance.
    pub bridge_token: u64,
    /// Number of C++ events dropped because the bounded MPSC queue was full.
    pub queue_overflow_drops: u64,
    /// Number of C++ events dropped because the receiver was disconnected.
    pub disconnected_drops: u64,
    /// Number of panics caught inside `UrlThrottleCallback` (failed closed as `Cancel`).
    pub throttle_panics: u64,
    /// Number of stale post-close / mismatched-generation tab events rejected during drain.
    pub stale_tab_events_rejected: u64,
    /// Number of non-`EngineEvent` host notifications observed (`LoadingStateChanged`, `FindReply`).
    pub auxiliary_events_observed: u64,
    /// Number of off-UI-thread calls rejected by C++ `PetalHostBridge`.
    pub cpp_ui_thread_violations: u64,
    /// Effective clamped `MemoryCache` cap in bytes inside C++.
    pub effective_memory_cache_cap_bytes: usize,
}

/// Read-only runtime configuration snapshot reported by C++ `PetalHostBridge`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRuntimeInfo {
    /// Effective HTTP Simple Cache directory path.
    pub http_cache_dir: String,
    /// Effective clamped `MemoryCache` cap in bytes (8–16 MiB).
    pub memory_cache_cap_bytes: usize,
    /// Effective clamped Incognito RAM HTTP cache ceiling in bytes (<= 16 MiB).
    pub incognito_ram_cache_cap_bytes: usize,
    /// Maximum renderer process pool slots.
    pub max_renderer_pool_slots: usize,
    /// Whether Skia Graphite is enabled.
    pub enable_skia_graphite: bool,
    /// Whether V8 pointer compression is preserved.
    pub v8_pointer_compression: bool,
}

/// RAII unwind guard guaranteeing `ContentEngineAdapter::draining` and `event_callback`
/// are ALWAYS restored even if a user `EngineEventCallback` panics during `drain_events`.
struct DrainCallbackGuard<'a> {
    draining: &'a mut bool,
    callback_slot: &'a mut Option<EngineEventCallback>,
    taken_callback: Option<EngineEventCallback>,
}

impl Drop for DrainCallbackGuard<'_> {
    fn drop(&mut self) {
        if self.callback_slot.is_none() {
            *self.callback_slot = self.taken_callback.take();
        }
        *self.draining = false;
    }
}

/// Production FFI [`EngineAdapter`] backed by C++ [`PetalHostBridge`] over `petal::ffi`.
///
/// Explicitly `!Send` and `!Sync` via [`ThreadAffinityGuard`]. All C++ calls and
/// [`Drop`] execute strictly on the originating `BrowserThread::UI` thread.
///
/// ```compile_fail
/// use petal_ffi::ContentEngineAdapter;
/// fn assert_send<T: Send>() {}
/// assert_send::<ContentEngineAdapter>();
/// ```
///
/// ```compile_fail
/// use petal_ffi::ContentEngineAdapter;
/// fn assert_sync<T: Sync>() {}
/// assert_sync::<ContentEngineAdapter>();
/// ```
pub struct ContentEngineAdapter {
    // Field drop order matters:
    // 1. `registration` unregisters the token first (also explicitly done in `Drop::drop`).
    // 2. `bridge` invokes C++ `~PetalHostBridge()` via PartitionAlloc on the UI thread.
    // 3. `event_rx`, `live_tabs`, `event_callback` drop on the originating Rust thread.
    // 4. `affinity` verifies same-thread drop last.
    registration: BridgeRegistration,
    bridge: UniquePtr<PetalHostBridge>,
    event_rx: Receiver<FfiEngineEvent>,
    live_tabs: HashMap<u64, u64>,
    event_callback: Option<EngineEventCallback>,
    draining: bool,
    shut_down: bool,
    shutdown_event_dispatched: bool,
    last_seen_overflow_drops: u64,
    stale_tab_events_rejected: u64,
    auxiliary_events_observed: u64,
    affinity: ThreadAffinityGuard,
}

impl fmt::Debug for ContentEngineAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContentEngineAdapter")
            .field("bridge_token", &self.registration.token())
            .field("live_tab_count", &self.live_tabs.len())
            .field("shut_down", &self.shut_down)
            .field("stale_tab_events_rejected", &self.stale_tab_events_rejected)
            .finish_non_exhaustive()
    }
}

impl ContentEngineAdapter {
    /// Constructs a new [`ContentEngineAdapter`] bound to the calling UI thread.
    ///
    /// Validates `config.memory_cache_cap_bytes` within the constitutional 8–16 MiB range
    /// and allocates C++ `PetalHostBridge` via `cxx::UniquePtr`.
    pub fn new(config: &FfiRuntimeConfig) -> Result<Self, EngineError> {
        if !(HTTP_MEMORY_CACHE_MIN_BYTES..=HTTP_MEMORY_CACHE_MAX_BYTES)
            .contains(&config.memory_cache_cap_bytes)
        {
            return Err(EngineError::InvalidArgument(format!(
                "MemoryCache cap {} outside allowed 8–16 MiB range",
                config.memory_cache_cap_bytes
            )));
        }

        let affinity = ThreadAffinityGuard::current();
        let (registration, event_rx) = BridgeRegistration::allocate();

        let ffi_options = FfiRuntimeOptions {
            bridge_token: registration.token(),
            http_cache_dir: config.http_cache_dir.clone(),
            memory_cache_cap_bytes: config.memory_cache_cap_bytes,
            incognito_ram_cache_cap_bytes: INCOGNITO_RAM_CACHE_MAX_BYTES,
            max_renderer_pool_slots: DEFAULT_MAX_RENDERER_POOL_SLOTS,
            enable_skia_graphite: config.enable_skia_graphite,
            v8_pointer_compression: config.v8_pointer_compression,
        };

        let bridge = ffi::create_petal_host_bridge(&ffi_options);
        if bridge.is_null() {
            return Err(EngineError::BackendUnavailable(
                "create_petal_host_bridge returned null UniquePtr".to_owned(),
            ));
        }

        Ok(Self {
            registration,
            bridge,
            event_rx,
            live_tabs: HashMap::new(),
            event_callback: None,
            draining: false,
            shut_down: false,
            shutdown_event_dispatched: false,
            last_seen_overflow_drops: 0,
            stale_tab_events_rejected: 0,
            auxiliary_events_observed: 0,
            affinity,
        })
    }

    /// Returns the compiled C++ ABI version reported by `petal_content_abi.h`.
    pub fn host_abi_version() -> u32 {
        ffi::petal_host_abi_version()
    }

    /// Installs or clears the thread-safe URL throttle handler invoked from `BrowserThread::IO`.
    pub fn set_url_throttle_handler(&mut self, handler: Option<UrlThrottleCallback>) {
        self.affinity.assert_same_thread();
        self.registration.set_throttle_handler(handler);
    }

    /// Installs or clears a [`FilterEngine`] (such as `petal_adblock::AdblockEngine`) for
    /// this bridge's `ffi_on_adblock_check_request` hook on `BrowserThread::IO`.
    pub fn set_filter_engine<F: FilterEngine + Send + Sync + 'static>(
        &mut self,
        engine: Option<Arc<F>>,
    ) {
        self.set_url_throttle_handler(engine.map(filter_engine_to_callback));
    }

    /// Returns `true` when the calling thread matches the C++ bridge's `BrowserThread::UI`.
    pub fn is_on_ui_thread(&self) -> bool {
        self.affinity.assert_same_thread();
        self.bridge
            .as_ref()
            .is_some_and(PetalHostBridge::is_on_ui_thread)
    }

    /// Returns whether [`EngineAdapter::shutdown`] has completed.
    pub fn is_shut_down(&self) -> bool {
        self.affinity.assert_same_thread();
        self.shut_down
    }

    /// Returns the effective runtime configuration snapshot applied inside C++ `PetalHostBridge`.
    pub fn host_runtime_info(&self) -> Result<HostRuntimeInfo, EngineError> {
        self.affinity.assert_same_thread();
        let FfiHostRuntimeInfo {
            http_cache_dir,
            memory_cache_cap_bytes,
            incognito_ram_cache_cap_bytes,
            max_renderer_pool_slots,
            enable_skia_graphite,
            v8_pointer_compression,
        } = self.bridge_ref()?.runtime_info();
        Ok(HostRuntimeInfo {
            http_cache_dir,
            memory_cache_cap_bytes,
            incognito_ram_cache_cap_bytes,
            max_renderer_pool_slots,
            enable_skia_graphite,
            v8_pointer_compression,
        })
    }

    /// Returns a diagnostics snapshot of queue overflows, stale-event rejections, and thread guards.
    pub fn diagnostics(&self) -> BridgeDiagnostics {
        self.affinity.assert_same_thread();
        let (cpp_ui_thread_violations, effective_memory_cache_cap_bytes) =
            self.bridge.as_ref().map_or((0, 0), |bridge| {
                (
                    bridge.ui_thread_violation_count(),
                    bridge.effective_memory_cache_cap_bytes(),
                )
            });
        BridgeDiagnostics {
            bridge_token: self.registration.token(),
            queue_overflow_drops: self.registration.overflow_dropped_count(),
            disconnected_drops: self.registration.disconnected_dropped_count(),
            throttle_panics: self.registration.throttle_panic_count(),
            stale_tab_events_rejected: self.stale_tab_events_rejected,
            auxiliary_events_observed: self.auxiliary_events_observed,
            cpp_ui_thread_violations,
            effective_memory_cache_cap_bytes,
        }
    }

    /// Pumps C++ tasks marshaled onto `BrowserThread::UI` and drains all queued MPSC events,
    /// delivering valid [`EngineEvent`] items to the registered callback safely outside any
    /// C++ stack frame.
    ///
    /// Returns the number of raw FFI events processed.
    pub fn drain_events(&mut self) -> usize {
        self.affinity.assert_same_thread();
        if self.draining {
            // Re-entrancy guard: never drain recursively inside a callback invocation.
            return 0;
        }
        self.draining = true;

        // Phase 1: Execute any C++ tasks marshaled from BrowserThread::IO onto BrowserThread::UI,
        // drain the bounded MPSC queue, and update all internal `live_tabs` generation state
        // BEFORE invoking any user callback.
        if let Some(bridge) = self.bridge.as_mut() {
            let _pumped = bridge.pump_ui_tasks();
        }

        let mut raw_events = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            raw_events.push(ev);
        }

        let processed = raw_events.len();
        let mut dispatch_queue = Vec::with_capacity(processed);
        let mut saw_engine_shutdown = false;

        for raw in &raw_events {
            if !self.accept_event_generation(raw) {
                self.stale_tab_events_rejected += 1;
                continue;
            }
            if raw.kind == FfiEventKind::EngineShutdown {
                saw_engine_shutdown = true;
                self.shutdown_event_dispatched = true;
            }
            if let Some(engine_event) = convert_ffi_event(raw) {
                dispatch_queue.push(engine_event);
            } else {
                self.auxiliary_events_observed += 1;
            }
        }

        // If bounded-queue overflow occurred since our last drain, reconcile `live_tabs`
        // against C++ so a dropped `TabDestroyed` event can never leave a ghost tab entry
        // that would later admit stale post-close callbacks.
        let overflow_now = self.registration.overflow_dropped_count();
        if overflow_now > self.last_seen_overflow_drops {
            self.last_seen_overflow_drops = overflow_now;
            if let Some(bridge) = self.bridge.as_ref() {
                let mut vanished_tabs = Vec::new();
                self.live_tabs.retain(|&tab_id, &mut live_gen| {
                    let snap = bridge.tab_snapshot(tab_id);
                    let still_live = snap.found && snap.generation == live_gen;
                    if !still_live {
                        vanished_tabs.push(TabId::new(tab_id));
                    }
                    still_live
                });
                vanished_tabs.sort();
                for tab in vanished_tabs {
                    dispatch_queue.push(EngineEvent::TabDestroyed { tab });
                }
            }
        }

        // If shutdown completed before this drain, clear any remaining tab tracking in Phase 1
        // (before Phase 2 user callbacks can panic) and synthesize `EngineShutdown` if it was
        // dropped by bounded-queue overflow.
        if self.shut_down {
            self.live_tabs.clear();
            if !self.shutdown_event_dispatched && !saw_engine_shutdown {
                self.shutdown_event_dispatched = true;
                dispatch_queue.push(EngineEvent::EngineShutdown);
            }
        }

        // Phase 2: Invoke user callback strictly outside any C++ stack frame, protected by
        // `DrainCallbackGuard` so `self.draining` and `self.event_callback` ALWAYS reset
        // cleanly even if the user callback unwinds via panic.
        let taken_callback = self.event_callback.take();
        let mut guard = DrainCallbackGuard {
            draining: &mut self.draining,
            callback_slot: &mut self.event_callback,
            taken_callback,
        };

        if let Some(ref mut cb) = guard.taken_callback {
            for engine_event in dispatch_queue {
                cb(engine_event);
            }
        }

        drop(guard);
        processed
    }

    /// Sets deterministic document text inside C++ `PetalHostBridge` for integration tests.
    pub fn set_document_text_for_test(
        &mut self,
        tab: TabId,
        text: &str,
    ) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        let res = self
            .bridge_pin()?
            .set_document_text_for_test(tab.get(), text);
        status_to_result(res.status, tab, &res.error_message)
    }

    /// Registers an extension service worker inside C++ `PetalHostBridge` for integration tests.
    pub fn register_extension_worker_for_test(
        &mut self,
        extension_id: &str,
    ) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        let res = self
            .bridge_pin()?
            .register_extension_worker_for_test(extension_id);
        status_to_result(res.status, TabId::new(0), &res.error_message)
    }

    /// Triggers a C++ synchronous callback followed by an immediate tab close inside the same
    /// C++ call frame, then drains the bounded MPSC queue safely on the Rust UI thread.
    pub fn simulate_mid_callback_tab_close_for_test(
        &mut self,
        tab: TabId,
    ) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        let res = self
            .bridge_pin()?
            .simulate_mid_callback_tab_close_for_test(tab.get());
        self.drain_events();
        status_to_result(res.status, tab, &res.error_message)
    }

    /// Triggers a C++-initiated tab close WITHOUT draining the MPSC queue yet, allowing tests
    /// to verify overflow reconciliation when `TabDestroyed` is dropped by a full channel.
    pub fn simulate_close_tab_without_drain_for_test(
        &mut self,
        tab: TabId,
    ) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        let res = self
            .bridge_pin()?
            .simulate_mid_callback_tab_close_for_test(tab.get());
        status_to_result(res.status, tab, &res.error_message)
    }

    /// Emits a stale C++ event with an explicit `(tab, stale_generation)` and drains the queue.
    pub fn simulate_stale_event_for_test(
        &mut self,
        tab: TabId,
        stale_generation: u64,
        url: &str,
    ) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        let res =
            self.bridge_pin()?
                .simulate_stale_event_for_test(tab.get(), stale_generation, url);
        self.drain_events();
        status_to_result(res.status, tab, &res.error_message)
    }

    /// Runs a real C++ worker thread simulating `BrowserThread::IO`, evaluating the URL throttle
    /// callback on the IO thread and marshaling a UI-thread event back to `BrowserThread::UI`.
    pub fn simulate_io_thread_marshal_and_throttle_for_test(
        &mut self,
        tab: TabId,
        request_url: &str,
        source_url: &str,
        resource_type: &str,
    ) -> FfiThrottleDecision {
        self.affinity.assert_same_thread();
        let Some(bridge) = self.bridge.as_mut() else {
            return FfiThrottleDecision::Cancel;
        };
        let decision = bridge.simulate_io_thread_marshal_and_throttle_for_test(
            tab.get(),
            request_url,
            source_url,
            resource_type,
        );
        self.drain_events();
        decision
    }

    /// Runs a real C++ worker thread attempting an illegal off-UI-thread call, verifying C++
    /// enforces `BrowserThread::UI` and returns [`FfiStatusCode::WrongThread`].
    pub fn simulate_wrong_thread_call_for_test(&mut self, tab: TabId) -> FfiStatusCode {
        self.affinity.assert_same_thread();
        self.bridge
            .as_mut()
            .map_or(FfiStatusCode::BackendUnavailable, |bridge| {
                bridge.simulate_wrong_thread_call_for_test(tab.get())
            })
    }

    /// Emits `count` rapid C++ events without draining in between to verify bounded MPSC
    /// backpressure never deadlocks C++.
    pub fn simulate_event_burst_without_drain_for_test(&mut self, tab: TabId, count: u32) -> u32 {
        self.affinity.assert_same_thread();
        self.bridge.as_mut().map_or(0, |bridge| {
            bridge.simulate_event_burst_for_test(tab.get(), count)
        })
    }

    /// Runs a real C++ worker thread (`BrowserThread::IO`) invoking
    /// `petal::ffi::ffi_on_adblock_check_request` for this bridge instance.
    pub fn simulate_adblock_check_request_for_test(
        &self,
        tab: TabId,
        request_url: &str,
        source_url: &str,
        resource_type: &str,
    ) -> FfiThrottleDecision {
        self.affinity.assert_same_thread();
        self.bridge
            .as_ref()
            .map_or(FfiThrottleDecision::Cancel, |bridge| {
                bridge.simulate_adblock_check_request_for_test(
                    tab.get(),
                    request_url,
                    source_url,
                    resource_type,
                )
            })
    }

    /// Invokes `petal::ffi::ffi_on_adblock_check_request` with `bridge_token = 0` on a real
    /// C++ worker thread (`BrowserThread::IO`) to test process-wide adblock handler dispatch.
    pub fn simulate_global_adblock_check_for_test(
        request_url: &str,
        source_url: &str,
        resource_type: &str,
    ) -> FfiThrottleDecision {
        ffi::simulate_global_adblock_check_for_test(request_url, source_url, resource_type)
    }

    /// Exercises a queued C++ `UiTaskChannel` task whose captured destructor re-entrantly calls
    /// `PostTaskToChannel` during `shutdown()`, verifying zero mutex self-deadlock.
    pub fn simulate_ui_channel_reentrant_destructor_on_shutdown_for_test(&mut self) -> bool {
        self.affinity.assert_same_thread();
        let ok = self.bridge.as_mut().is_some_and(
            PetalHostBridge::simulate_ui_channel_reentrant_destructor_on_shutdown_for_test,
        );
        self.shut_down = true;
        self.registration.unregister();
        self.drain_events();
        ok
    }

    /// Runs concurrent C++ IO worker threads hammering `PostTaskToChannel`, `on_url_throttle_check`,
    /// and `ffi_on_adblock_check_request` while the UI thread races `pump_ui_tasks`, `destroy_tab`,
    /// and `shutdown`.
    pub fn simulate_concurrent_io_race_with_tab_close_and_shutdown_for_test(
        &mut self,
        tab: TabId,
        iterations: u32,
    ) -> u32 {
        self.affinity.assert_same_thread();
        let completed = self.bridge.as_mut().map_or(0, |bridge| {
            bridge.simulate_concurrent_io_race_with_tab_close_and_shutdown_for_test(
                tab.get(),
                iterations,
            )
        });
        self.shut_down = true;
        self.registration.unregister();
        self.drain_events();
        completed
    }

    /// Marshals a C++ IO->UI task for `tab`, closes `tab` before pumping UI tasks, and drains
    /// events to verify C++ drops stale marshaled tab tasks cleanly.
    pub fn simulate_stale_io_marshal_after_tab_close_for_test(&mut self, tab: TabId) -> usize {
        self.affinity.assert_same_thread();
        let pumped = self.bridge.as_mut().map_or(0, |bridge| {
            bridge.simulate_stale_io_marshal_after_tab_close_for_test(tab.get())
        });
        self.drain_events();
        pumped
    }

    /// Spawns a C++ worker thread attempting off-UI-thread `runtime_info()` and
    /// `simulate_adblock_check_request_for_test()` calls, verifying both fail closed.
    pub fn simulate_wrong_thread_runtime_info_for_test(&self) -> bool {
        self.affinity.assert_same_thread();
        self.bridge
            .as_ref()
            .is_some_and(PetalHostBridge::simulate_wrong_thread_runtime_info_for_test)
    }

    /// Queues multiple C++ UI tasks where Task 1 triggers `shutdown()`, pumps the UI task
    /// queue, and returns the exact count of tasks executed (MUST equal 1).
    pub fn simulate_mid_pump_shutdown_cancels_remaining_tasks_for_test(&mut self) -> usize {
        self.affinity.assert_same_thread();
        let executed = self.bridge.as_mut().map_or(0, |bridge| {
            bridge.simulate_mid_pump_shutdown_cancels_remaining_tasks_for_test()
        });
        self.shut_down = true;
        self.registration.unregister();
        self.drain_events();
        executed
    }

    /// Runs a standalone C++ `PetalHostBridge` whose heap object is deleted (`~PetalHostBridge`)
    /// on the UI thread WHILE two C++ IO worker threads actively hammer `PostTaskToChannel`,
    /// `ffi_on_adblock_check_request`, `on_url_throttle_check`, and `is_bridge_token_active`.
    pub fn simulate_io_race_across_bridge_destruction_for_test(
        config: &FfiRuntimeConfig,
        iterations: u32,
    ) -> u32 {
        let (mut registration, _event_rx) = BridgeRegistration::allocate();
        registration.set_throttle_handler(Some(Arc::new(|url, _src, _res| {
            if url.contains("tracker.invalid") {
                FfiThrottleDecision::Cancel
            } else {
                FfiThrottleDecision::Proceed
            }
        })));
        let ffi_options = FfiRuntimeOptions {
            bridge_token: registration.token(),
            http_cache_dir: config.http_cache_dir.clone(),
            memory_cache_cap_bytes: config.memory_cache_cap_bytes,
            incognito_ram_cache_cap_bytes: INCOGNITO_RAM_CACHE_MAX_BYTES,
            max_renderer_pool_slots: DEFAULT_MAX_RENDERER_POOL_SLOTS,
            enable_skia_graphite: config.enable_skia_graphite,
            v8_pointer_compression: config.v8_pointer_compression,
        };
        let completed =
            ffi::simulate_io_race_across_bridge_destruction_for_test(&ffi_options, iterations);
        registration.unregister();
        completed
    }

    fn bridge_ref(&self) -> Result<&PetalHostBridge, EngineError> {
        self.bridge.as_ref().ok_or_else(|| {
            EngineError::BackendUnavailable("PetalHostBridge UniquePtr is null".to_owned())
        })
    }

    fn bridge_pin(&mut self) -> Result<Pin<&mut PetalHostBridge>, EngineError> {
        self.bridge.as_mut().ok_or_else(|| {
            EngineError::BackendUnavailable("PetalHostBridge UniquePtr is null".to_owned())
        })
    }

    /// Enforces per-tab generation matching to reject stale events arriving after a tab closes.
    fn accept_event_generation(&mut self, ev: &FfiEngineEvent) -> bool {
        if ev.bridge_token != self.registration.token() {
            return false;
        }
        if ev.tab_id == 0 {
            // Engine-global event (`MemoryPurged`, `ExtensionWorkerTerminated`, `EngineShutdown`).
            return true;
        }
        match ev.kind {
            FfiEventKind::TabCreated => {
                self.live_tabs.insert(ev.tab_id, ev.generation);
                true
            }
            FfiEventKind::TabDestroyed => match self.live_tabs.get(&ev.tab_id).copied() {
                Some(current_gen) if current_gen == ev.generation => {
                    self.live_tabs.remove(&ev.tab_id);
                    true
                }
                _ => false,
            },
            _ => self
                .live_tabs
                .get(&ev.tab_id)
                .is_some_and(|&live_gen| live_gen == ev.generation),
        }
    }
}

impl Drop for ContentEngineAdapter {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.affinity.assert_same_thread();
        }
        // Unregister bridge token BEFORE C++ shutdown/destruction so no teardown callback
        // can enqueue into a dying MPSC receiver.
        self.registration.unregister();
        if !self.shut_down
            && self.affinity.check().is_ok()
            && let Some(bridge) = self.bridge.as_mut()
        {
            let _ = bridge.shutdown();
            self.shut_down = true;
        }
        // Drain any remaining Rust-allocated FfiEngineEvent strings on the originating thread
        // to eliminate cross-thread frees.
        while self.event_rx.try_recv().is_ok() {}
    }
}

impl EngineAdapter for ContentEngineAdapter {
    fn set_web_accessibility(&mut self, tab: TabId, enabled: bool) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        let result = self.bridge_pin()?.set_web_accessibility(tab.get(), enabled);
        self.drain_events();
        status_to_result(result.status, tab, &result.error_message)
    }

    fn focus_web_content(&mut self, tab: TabId, reverse: Option<bool>) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        let result = self.bridge_pin()?.focus_web_content(
            tab.get(),
            reverse.is_some(),
            reverse.unwrap_or(false),
        );
        self.drain_events();
        status_to_result(result.status, tab, &result.error_message)
    }

    fn create_tab(&mut self, request: CreateTabRequest) -> Result<TabId, EngineError> {
        self.affinity.assert_same_thread();
        let (nav_kind, url) = split_navigation_target(&request.initial_target);
        let params = FfiCreateTabParams {
            profile: to_ffi_profile(request.profile),
            nav_kind,
            url,
            pinned: request.pinned,
        };
        let res = self.bridge_pin()?.create_tab(&params);
        if res.status == FfiStatusCode::Ok {
            self.live_tabs.insert(res.tab_id, res.generation);
            self.drain_events();
            Ok(TabId::new(res.tab_id))
        } else {
            self.drain_events();
            Err(status_to_error(
                res.status,
                TabId::new(0),
                &res.error_message,
            ))
        }
    }

    fn destroy_tab(&mut self, tab: TabId) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        let res = self.bridge_pin()?.destroy_tab(tab.get());
        self.drain_events();
        if res.status == FfiStatusCode::Ok {
            self.live_tabs.remove(&tab.get());
        }
        status_to_result(res.status, tab, &res.error_message)
    }

    fn navigate(&mut self, tab: TabId, target: NavigationTarget) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        let (nav_kind, url) = split_navigation_target(&target);
        let res = self.bridge_pin()?.navigate(tab.get(), nav_kind, &url);
        self.drain_events();
        status_to_result(res.status, tab, &res.error_message)
    }

    fn go_back(&mut self, tab: TabId) -> Result<bool, EngineError> {
        self.affinity.assert_same_thread();
        let res = self.bridge_pin()?.go_back(tab.get());
        self.drain_events();
        bool_result_to_rust(res.status, res.value, tab, &res.error_message)
    }

    fn go_forward(&mut self, tab: TabId) -> Result<bool, EngineError> {
        self.affinity.assert_same_thread();
        let res = self.bridge_pin()?.go_forward(tab.get());
        self.drain_events();
        bool_result_to_rust(res.status, res.value, tab, &res.error_message)
    }

    fn serialize_history(&self, tab: TabId) -> Result<SerializedHistory, EngineError> {
        self.affinity.assert_same_thread();
        let res = self.bridge_ref()?.serialize_history(tab.get());
        if res.status != FfiStatusCode::Ok {
            return Err(status_to_error(res.status, tab, &res.error_message));
        }
        let entries = res
            .entries
            .into_iter()
            .map(|entry| HistoryEntry {
                target: combine_navigation_target(entry.nav_kind, entry.url),
                title: entry.title,
                scroll_y_px: entry.scroll_y_px,
            })
            .collect();
        Ok(SerializedHistory {
            entries,
            current_index: res.current_index,
        })
    }

    fn restore_history(
        &mut self,
        tab: TabId,
        history: SerializedHistory,
    ) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        let ffi_history = FfiSerializedHistory {
            status: FfiStatusCode::Ok,
            entries: history
                .entries
                .into_iter()
                .map(|entry| {
                    let (nav_kind, url) = split_navigation_target(&entry.target);
                    FfiHistoryEntry {
                        nav_kind,
                        url,
                        title: entry.title,
                        scroll_y_px: entry.scroll_y_px,
                    }
                })
                .collect(),
            current_index: history.current_index,
            error_message: String::new(),
        };
        let res = self.bridge_pin()?.restore_history(tab.get(), &ffi_history);
        self.drain_events();
        status_to_result(res.status, tab, &res.error_message)
    }

    fn set_lifecycle_state(
        &mut self,
        tab: TabId,
        state: TabLifecycleState,
    ) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        let res = self
            .bridge_pin()?
            .set_lifecycle_state(tab.get(), to_ffi_lifecycle(state));
        self.drain_events();
        status_to_result(res.status, tab, &res.error_message)
    }

    fn reload(&mut self, tab: TabId, mode: ReloadMode) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        let res = self.bridge_pin()?.reload(tab.get(), to_ffi_reload(mode));
        self.drain_events();
        status_to_result(res.status, tab, &res.error_message)
    }

    fn set_audio_muted(&mut self, tab: TabId, muted: bool) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        let res = self.bridge_pin()?.set_audio_muted(tab.get(), muted);
        self.drain_events();
        status_to_result(res.status, tab, &res.error_message)
    }

    fn is_audio_muted(&self, tab: TabId) -> Result<bool, EngineError> {
        self.affinity.assert_same_thread();
        let res = self.bridge_ref()?.is_audio_muted(tab.get());
        bool_result_to_rust(res.status, res.value, tab, &res.error_message)
    }

    fn set_zoom_level(&mut self, tab: TabId, zoom_factor: f64) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        let res = self.bridge_pin()?.set_zoom_level(tab.get(), zoom_factor);
        self.drain_events();
        status_to_result(res.status, tab, &res.error_message)
    }

    fn zoom_level(&self, tab: TabId) -> Result<f64, EngineError> {
        self.affinity.assert_same_thread();
        let res = self.bridge_ref()?.zoom_level(tab.get());
        if res.status == FfiStatusCode::Ok {
            Ok(res.value)
        } else {
            Err(status_to_error(res.status, tab, &res.error_message))
        }
    }

    fn find_in_page(
        &mut self,
        tab: TabId,
        query: &str,
        options: FindInPageOptions,
    ) -> Result<FindInPageResult, EngineError> {
        self.affinity.assert_same_thread();
        let ffi_opts = FfiFindInPageOptions {
            match_case: options.match_case,
            forward: options.forward,
            find_next: options.find_next,
        };
        let res = self.bridge_pin()?.find_in_page(tab.get(), query, &ffi_opts);
        self.drain_events();
        if res.status == FfiStatusCode::Ok {
            Ok(FindInPageResult {
                active_match_ordinal: res.active_match_ordinal,
                total_matches: res.total_matches,
            })
        } else {
            Err(status_to_error(res.status, tab, &res.error_message))
        }
    }

    fn stop_find_in_page(&mut self, tab: TabId) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        let res = self.bridge_pin()?.stop_find_in_page(tab.get());
        self.drain_events();
        status_to_result(res.status, tab, &res.error_message)
    }

    fn toggle_devtools(&mut self, tab: TabId) -> Result<bool, EngineError> {
        self.affinity.assert_same_thread();
        let res = self.bridge_pin()?.toggle_devtools(tab.get());
        self.drain_events();
        bool_result_to_rust(res.status, res.value, tab, &res.error_message)
    }

    fn print_to_pdf(
        &mut self,
        tab: TabId,
        options: PrintToPdfOptions,
    ) -> Result<Vec<u8>, EngineError> {
        self.affinity.assert_same_thread();
        let ffi_opts = FfiPrintToPdfOptions {
            landscape: options.landscape,
            print_background: options.print_background,
            scale: options.scale,
            page_width_inches: options.page_width_inches,
            page_height_inches: options.page_height_inches,
        };
        let res = self.bridge_pin()?.print_to_pdf(tab.get(), &ffi_opts);
        self.drain_events();
        if res.status == FfiStatusCode::Ok {
            Ok(res.pdf_bytes)
        } else {
            Err(status_to_error(res.status, tab, &res.error_message))
        }
    }

    fn purge_memory(
        &mut self,
        level: MemoryPressureLevel,
    ) -> Result<MemoryPurgeReport, EngineError> {
        self.affinity.assert_same_thread();
        let res = self.bridge_pin()?.purge_memory(to_ffi_pressure(level));
        self.drain_events();
        if res.status == FfiStatusCode::Ok {
            Ok(MemoryPurgeReport {
                reclaimed_bytes: res.reclaimed_bytes,
                discarded_tabs: res.discarded_tabs,
                terminated_workers: res.terminated_workers,
            })
        } else {
            Err(status_to_error(
                res.status,
                TabId::new(0),
                &res.error_message,
            ))
        }
    }

    fn active_renderer_count(&self) -> u32 {
        self.affinity.assert_same_thread();
        self.bridge
            .as_ref()
            .map_or(0, PetalHostBridge::active_renderer_count)
    }

    fn renderer_processes(&self) -> Vec<RendererProcessInfo> {
        self.affinity.assert_same_thread();
        let Some(bridge) = self.bridge.as_ref() else {
            return Vec::new();
        };
        bridge
            .renderer_processes()
            .into_iter()
            .map(|proc_info| RendererProcessInfo {
                pid: proc_info.pid,
                profile: from_ffi_profile(proc_info.profile),
                attached_tabs: proc_info
                    .attached_tabs
                    .into_iter()
                    .map(TabId::new)
                    .collect(),
                uss_bytes: proc_info.uss_bytes,
                pss_bytes: proc_info.pss_bytes,
            })
            .collect()
    }

    fn tab_snapshot(&self, tab: TabId) -> Option<TabSnapshot> {
        self.affinity.assert_same_thread();
        let snap = self.bridge.as_ref()?.tab_snapshot(tab.get());
        if !snap.found {
            return None;
        }
        Some(TabSnapshot {
            id: TabId::new(snap.tab_id),
            profile: from_ffi_profile(snap.profile),
            target: combine_navigation_target(snap.nav_kind, snap.url),
            lifecycle: from_ffi_lifecycle(snap.lifecycle),
            pinned: snap.pinned,
            audio_muted: snap.audio_muted,
            zoom_factor: snap.zoom_factor,
            devtools_open: snap.devtools_open,
            renderer_pid: snap.has_renderer_pid.then_some(snap.renderer_pid),
            can_go_back: snap.can_go_back,
            can_go_forward: snap.can_go_forward,
            simulated_uss_bytes: snap.uss_bytes,
            simulated_pss_bytes: snap.pss_bytes,
        })
    }

    fn terminate_extension_service_worker(
        &mut self,
        extension_id: &str,
    ) -> Result<bool, EngineError> {
        self.affinity.assert_same_thread();
        let res = self
            .bridge_pin()?
            .terminate_extension_service_worker(extension_id);
        self.drain_events();
        bool_result_to_rust(res.status, res.value, TabId::new(0), &res.error_message)
    }

    fn set_event_callback(&mut self, callback: Option<EngineEventCallback>) {
        self.affinity.assert_same_thread();
        self.event_callback = callback;
    }

    fn shutdown(&mut self) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        // Fail-close all concurrent `BrowserThread::IO` throttle/adblock checks BEFORE
        // C++ begins tearing down tabs, renderers, and `WebContents`, while keeping the
        // MPSC channel open long enough for C++ to enqueue final teardown events.
        self.registration.begin_shutdown();
        let res = self.bridge_pin()?.shutdown();
        self.shut_down = true;
        // Unregister immediately AFTER C++ shutdown enqueues teardown events and BEFORE
        // draining user callbacks: a panicking user callback cannot leak a live token,
        // and already-buffered events remain readable from `self.event_rx`.
        self.registration.unregister();
        self.drain_events();
        self.live_tabs.clear();
        status_to_result(res.status, TabId::new(0), &res.error_message)
    }
}

fn split_navigation_target(target: &NavigationTarget) -> (FfiNavigationKind, String) {
    match target {
        NavigationTarget::NativeHome => (FfiNavigationKind::NativeHome, String::new()),
        NavigationTarget::NativeBookmarks => (FfiNavigationKind::NativeBookmarks, String::new()),
        NavigationTarget::NativeDownloads => (FfiNavigationKind::NativeDownloads, String::new()),
        NavigationTarget::NativeHistory => (FfiNavigationKind::NativeHistory, String::new()),
        NavigationTarget::NativeImportPasswords => {
            (FfiNavigationKind::NativeImportPasswords, String::new())
        }
        NavigationTarget::Url(url) => (FfiNavigationKind::WebUrl, url.clone()),
    }
}

fn combine_navigation_target(kind: FfiNavigationKind, url: String) -> NavigationTarget {
    match kind {
        FfiNavigationKind::NativeBookmarks => NavigationTarget::NativeBookmarks,
        FfiNavigationKind::NativeDownloads => NavigationTarget::NativeDownloads,
        FfiNavigationKind::NativeHistory => NavigationTarget::NativeHistory,
        FfiNavigationKind::NativeImportPasswords => NavigationTarget::NativeImportPasswords,
        FfiNavigationKind::WebUrl => NavigationTarget::Url(url),
        _ => NavigationTarget::NativeHome,
    }
}

const fn to_ffi_profile(profile: ProfileMode) -> FfiProfileMode {
    match profile {
        ProfileMode::Normal => FfiProfileMode::Normal,
        ProfileMode::Incognito => FfiProfileMode::Incognito,
    }
}

const fn from_ffi_profile(profile: FfiProfileMode) -> ProfileMode {
    match profile {
        FfiProfileMode::Incognito => ProfileMode::Incognito,
        _ => ProfileMode::Normal,
    }
}

const fn to_ffi_lifecycle(state: TabLifecycleState) -> FfiTabLifecycleState {
    match state {
        TabLifecycleState::Active => FfiTabLifecycleState::Active,
        TabLifecycleState::BackgroundThrottled => FfiTabLifecycleState::BackgroundThrottled,
        TabLifecycleState::Frozen => FfiTabLifecycleState::Frozen,
        TabLifecycleState::Discarded => FfiTabLifecycleState::Discarded,
    }
}

const fn from_ffi_lifecycle(state: FfiTabLifecycleState) -> TabLifecycleState {
    match state {
        FfiTabLifecycleState::BackgroundThrottled => TabLifecycleState::BackgroundThrottled,
        FfiTabLifecycleState::Frozen => TabLifecycleState::Frozen,
        FfiTabLifecycleState::Discarded => TabLifecycleState::Discarded,
        _ => TabLifecycleState::Active,
    }
}

const fn to_ffi_reload(mode: ReloadMode) -> FfiReloadMode {
    match mode {
        ReloadMode::Normal => FfiReloadMode::Normal,
        ReloadMode::BypassingCache => FfiReloadMode::BypassingCache,
        ReloadMode::CleanProcess => FfiReloadMode::CleanProcess,
    }
}

const fn from_ffi_reload(mode: FfiReloadMode) -> ReloadMode {
    match mode {
        FfiReloadMode::BypassingCache => ReloadMode::BypassingCache,
        FfiReloadMode::CleanProcess => ReloadMode::CleanProcess,
        _ => ReloadMode::Normal,
    }
}

const fn to_ffi_pressure(level: MemoryPressureLevel) -> FfiMemoryPressureLevel {
    match level {
        MemoryPressureLevel::Moderate => FfiMemoryPressureLevel::Moderate,
        MemoryPressureLevel::Critical => FfiMemoryPressureLevel::Critical,
    }
}

const fn from_ffi_pressure(level: FfiMemoryPressureLevel) -> MemoryPressureLevel {
    match level {
        FfiMemoryPressureLevel::Critical => MemoryPressureLevel::Critical,
        _ => MemoryPressureLevel::Moderate,
    }
}

fn status_to_error(status: FfiStatusCode, tab: TabId, message: &str) -> EngineError {
    match status {
        FfiStatusCode::TabNotFound => EngineError::TabNotFound(tab),
        FfiStatusCode::InvalidTarget => EngineError::InvalidTarget(message.to_owned()),
        FfiStatusCode::InvalidArgument => EngineError::InvalidArgument(message.to_owned()),
        FfiStatusCode::EngineShutDown => EngineError::EngineShutDown,
        FfiStatusCode::WrongThread => {
            EngineError::BackendUnavailable(format!("BrowserThread::UI violation: {message}"))
        }
        _ => EngineError::BackendUnavailable(message.to_owned()),
    }
}

fn status_to_result(status: FfiStatusCode, tab: TabId, message: &str) -> Result<(), EngineError> {
    if status == FfiStatusCode::Ok {
        Ok(())
    } else {
        Err(status_to_error(status, tab, message))
    }
}

fn bool_result_to_rust(
    status: FfiStatusCode,
    value: bool,
    tab: TabId,
    message: &str,
) -> Result<bool, EngineError> {
    if status == FfiStatusCode::Ok {
        Ok(value)
    } else {
        Err(status_to_error(status, tab, message))
    }
}

fn convert_ffi_event(ev: &FfiEngineEvent) -> Option<EngineEvent> {
    match ev.kind {
        FfiEventKind::TabCreated => Some(EngineEvent::TabCreated {
            tab: TabId::new(ev.tab_id),
            profile: from_ffi_profile(ev.profile),
        }),
        FfiEventKind::TabDestroyed => Some(EngineEvent::TabDestroyed {
            tab: TabId::new(ev.tab_id),
        }),
        FfiEventKind::NavigationCommitted => Some(EngineEvent::NavigationCommitted {
            tab: TabId::new(ev.tab_id),
            target: combine_navigation_target(ev.nav_kind, ev.text_primary.clone()),
        }),
        FfiEventKind::LifecycleChanged => Some(EngineEvent::LifecycleChanged {
            tab: TabId::new(ev.tab_id),
            from: from_ffi_lifecycle(ev.from_lifecycle),
            to: from_ffi_lifecycle(ev.to_lifecycle),
        }),
        FfiEventKind::TabReloaded => Some(EngineEvent::TabReloaded {
            tab: TabId::new(ev.tab_id),
            mode: from_ffi_reload(ev.reload_mode),
            renderer_pid: ev.has_pid.then_some(ev.pid),
        }),
        FfiEventKind::AudioMuteChanged => Some(EngineEvent::AudioMuteChanged {
            tab: TabId::new(ev.tab_id),
            muted: ev.flag,
        }),
        FfiEventKind::ZoomChanged => Some(EngineEvent::ZoomChanged {
            tab: TabId::new(ev.tab_id),
            host: ev.text_primary.clone(),
            zoom_factor: ev.zoom_factor,
        }),
        FfiEventKind::DevToolsToggled => Some(EngineEvent::DevToolsToggled {
            tab: TabId::new(ev.tab_id),
            open: ev.flag,
        }),
        FfiEventKind::MemoryPurged => Some(EngineEvent::MemoryPurged {
            level: from_ffi_pressure(ev.pressure_level),
            report: MemoryPurgeReport {
                reclaimed_bytes: ev.reclaimed_bytes,
                discarded_tabs: ev.discarded_tabs,
                terminated_workers: ev.terminated_workers,
            },
        }),
        FfiEventKind::ChromeFocusRequested => Some(EngineEvent::ChromeFocusRequested {
            tab: TabId::new(ev.tab_id),
            reverse: ev.focus_through_tab.then_some(ev.flag),
        }),
        FfiEventKind::FullscreenChanged => Some(EngineEvent::FullscreenChanged {
            tab: TabId::new(ev.tab_id),
            fullscreen: ev.flag,
        }),
        FfiEventKind::ExtensionWorkerTerminated => Some(EngineEvent::ExtensionWorkerTerminated {
            extension_id: ev.text_primary.clone(),
        }),
        FfiEventKind::EngineShutdown => Some(EngineEvent::EngineShutdown),
        _ => None,
    }
}
