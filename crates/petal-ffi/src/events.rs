//! Bounded non-blocking MPSC event routing and IO-thread URL throttle dispatch
//! for C++ -> Rust callbacks across `petal::ffi`.
//!
//! # Re-entrancy & `UaF` Defense
//! - C++ NEVER receives a raw Rust pointer (`*mut ContentEngineAdapter`). Instead,
//!   each live [`crate::ContentEngineAdapter`] receives a monotonic opaque `bridge_token: u64`.
//! - [`on_engine_event`] NEVER invokes user callbacks and NEVER mutates adapter state
//!   inside a C++ stack frame. It performs a non-blocking `SyncSender::try_send` onto
//!   a bounded MPSC channel ([`EVENT_QUEUE_CAPACITY`]).
//! - Dropping [`BridgeRegistration`] immediately removes `bridge_token` BEFORE the C++
//!   `PetalHostBridge` destructor runs, guaranteeing any teardown or late cross-thread
//!   callbacks observe an unregistered token and drop safely with zero `UaF`.

use std::collections::HashMap;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock, RwLock};

use petal_core::{FilterEngine, FilterRequest};

use crate::bridge::ffi::{FfiEngineEvent, FfiThrottleDecision, FfiUrlThrottleRequest};

/// Bounded capacity of the C++ -> Rust MPSC event channel per bridge instance.
///
/// Prevents unbounded memory growth if C++ emits a rapid burst of callbacks while
/// guaranteeing `try_send` never blocks a Chromium `BrowserThread::UI` or `IO` frame.
pub const EVENT_QUEUE_CAPACITY: usize = 1024;

/// Thread-safe callback invoked from Chromium's `ContentBrowserClient::CreateURLLoaderThrottles`
/// (potentially on `BrowserThread::IO`) to evaluate adblock/network filtering rules.
pub type UrlThrottleCallback =
    Arc<dyn Fn(&str, &str, &str) -> FfiThrottleDecision + Send + Sync + 'static>;

static NEXT_BRIDGE_TOKEN: AtomicU64 = AtomicU64::new(1);
static GLOBAL_DROPPED_UNREGISTERED_EVENTS: AtomicU64 = AtomicU64::new(0);
static GLOBAL_ADBLOCK_PANICS: AtomicU64 = AtomicU64::new(0);

struct BridgeChannelSlot {
    tx: SyncSender<FfiEngineEvent>,
    shutting_down: AtomicBool,
    overflow_dropped: Arc<AtomicU64>,
    disconnected_dropped: Arc<AtomicU64>,
    throttle_panics: Arc<AtomicU64>,
    throttle_handler: Option<UrlThrottleCallback>,
}

struct EventRouter {
    slots: RwLock<HashMap<u64, BridgeChannelSlot>>,
    global_adblock_handler: RwLock<Option<UrlThrottleCallback>>,
}

impl EventRouter {
    fn global() -> &'static Self {
        static ROUTER: OnceLock<EventRouter> = OnceLock::new();
        ROUTER.get_or_init(|| Self {
            slots: RwLock::new(HashMap::new()),
            global_adblock_handler: RwLock::new(None),
        })
    }

    fn register(&self) -> (BridgeRegistration, Receiver<FfiEngineEvent>) {
        let token = NEXT_BRIDGE_TOKEN.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::sync_channel(EVENT_QUEUE_CAPACITY);
        let overflow_dropped = Arc::new(AtomicU64::new(0));
        let disconnected_dropped = Arc::new(AtomicU64::new(0));
        let throttle_panics = Arc::new(AtomicU64::new(0));

        let slot = BridgeChannelSlot {
            tx,
            shutting_down: AtomicBool::new(false),
            overflow_dropped: Arc::clone(&overflow_dropped),
            disconnected_dropped: Arc::clone(&disconnected_dropped),
            throttle_panics: Arc::clone(&throttle_panics),
            throttle_handler: None,
        };

        let mut map = self
            .slots
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.insert(token, slot);

        let registration = BridgeRegistration {
            token,
            unregistered: false,
            overflow_dropped,
            disconnected_dropped,
            throttle_panics,
        };
        (registration, rx)
    }

    fn begin_shutdown(&self, token: u64) {
        let map = self
            .slots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = map.get(&token) {
            slot.shutting_down.store(true, Ordering::Release);
        }
    }

    fn unregister(&self, token: u64) {
        // Remove under lock and drop the `BridgeChannelSlot` (including any user
        // `UrlThrottleCallback` closure) strictly AFTER releasing `self.slots.write()`
        // so a re-entrant `Drop` cannot self-deadlock on `EventRouter`.
        let removed = {
            let mut map = self
                .slots
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.remove(&token)
        };
        drop(removed);
    }

    fn set_throttle_handler(&self, token: u64, handler: Option<UrlThrottleCallback>) {
        // Swap under lock and drop the previous handler outside `self.slots.write()`.
        let previous = {
            let mut map = self
                .slots
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.get_mut(&token)
                .map(|slot| std::mem::replace(&mut slot.throttle_handler, handler))
        };
        drop(previous);
    }

    fn set_global_adblock_handler(&self, handler: Option<UrlThrottleCallback>) {
        // Swap under lock and drop the previous handler outside the write guard.
        let previous = {
            let mut global_handler = self
                .global_adblock_handler
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::replace(&mut *global_handler, handler)
        };
        drop(previous);
    }

    fn is_active(&self, token: u64) -> bool {
        let map = self
            .slots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.contains_key(&token)
    }

    fn enqueue(&self, event: FfiEngineEvent) {
        let rejected = {
            let map = self
                .slots
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(slot) = map.get(&event.bridge_token) else {
                GLOBAL_DROPPED_UNREGISTERED_EVENTS.fetch_add(1, Ordering::Relaxed);
                drop(map);
                drop(event);
                return;
            };

            match slot.tx.try_send(event) {
                Ok(()) => None,
                Err(TrySendError::Full(ev)) => {
                    slot.overflow_dropped.fetch_add(1, Ordering::Relaxed);
                    Some(ev)
                }
                Err(TrySendError::Disconnected(ev)) => {
                    slot.disconnected_dropped.fetch_add(1, Ordering::Relaxed);
                    Some(ev)
                }
            }
        };
        drop(rejected);
    }

    fn invoke_handler(
        handler: UrlThrottleCallback,
        url: &str,
        source_url: &str,
        resource_type: &str,
        panics_counter: &AtomicU64,
    ) -> FfiThrottleDecision {
        // Split invocation and `Drop` into two distinct `catch_unwind` fences:
        // 1. Invoke via `&handler` so a panic inside the closure finishes unwinding
        //    BEFORE `handler` is dropped.
        // 2. Drop `handler` inside its own `catch_unwind` once `std::thread::panicking()`
        //    is `false`, preventing a double-panic process abort if BOTH the closure body
        //    AND its `Drop` implementation panic when this IO thread owns the last `Arc`
        //    reference during concurrent shutdown or handler replacement.
        let call_result =
            panic::catch_unwind(AssertUnwindSafe(|| handler(url, source_url, resource_type)));
        let drop_result = panic::catch_unwind(AssertUnwindSafe(move || {
            drop(handler);
        }));

        if let (Ok(decision), Ok(())) = (call_result, drop_result) {
            decision
        } else {
            panics_counter.fetch_add(1, Ordering::Relaxed);
            FfiThrottleDecision::Cancel
        }
    }

    fn check_adblock_request(
        &self,
        bridge_token: u64,
        url: &str,
        source_url: &str,
        resource_type: &str,
    ) -> FfiThrottleDecision {
        // Strict acyclic lock order (`slots.read()` -> `global_adblock_handler.read()`):
        // resolve registration, shutdown state, and fallback handler atomically under a
        // single lock scope so a concurrent `begin_shutdown()`/`unregister()` cannot create
        // a fail-open window between checking `slots` and consulting `global_adblock_handler`.
        let (handler_opt, panics_counter) = if bridge_token != 0 {
            let map = self
                .slots
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(slot) = map.get(&bridge_token) else {
                // Fail-closed if the bridge is already torn down (zero post-close leaks).
                return FfiThrottleDecision::Cancel;
            };
            if slot.shutting_down.load(Ordering::Acquire) {
                // Fail-closed immediately once shutdown begins, even while C++ is still
                // emitting its final teardown events before `unregister()`.
                return FfiThrottleDecision::Cancel;
            }
            if let Some(handler) = slot.throttle_handler.as_ref() {
                (
                    Some(Arc::clone(handler)),
                    Some(Arc::clone(&slot.throttle_panics)),
                )
            } else {
                let guard = self
                    .global_adblock_handler
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (guard.as_ref().map(Arc::clone), None)
            }
        } else {
            let guard = self
                .global_adblock_handler
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (guard.as_ref().map(Arc::clone), None)
        };

        match (handler_opt, panics_counter) {
            (Some(handler), Some(counter)) => {
                Self::invoke_handler(handler, url, source_url, resource_type, &counter)
            }
            (Some(handler), None) => Self::invoke_handler(
                handler,
                url,
                source_url,
                resource_type,
                &GLOBAL_ADBLOCK_PANICS,
            ),
            (None, _) => FfiThrottleDecision::Proceed,
        }
    }

    fn evaluate_throttle(&self, request: &FfiUrlThrottleRequest) -> FfiThrottleDecision {
        self.check_adblock_request(
            request.bridge_token,
            &request.url,
            &request.source_url,
            &request.resource_type,
        )
    }
}

/// RAII token registration binding a C++ `PetalHostBridge` to its bounded MPSC channel.
#[derive(Debug)]
pub(crate) struct BridgeRegistration {
    token: u64,
    unregistered: bool,
    overflow_dropped: Arc<AtomicU64>,
    disconnected_dropped: Arc<AtomicU64>,
    throttle_panics: Arc<AtomicU64>,
}

impl BridgeRegistration {
    pub(crate) fn allocate() -> (Self, Receiver<FfiEngineEvent>) {
        EventRouter::global().register()
    }

    pub(crate) const fn token(&self) -> u64 {
        self.token
    }

    pub(crate) fn set_throttle_handler(&self, handler: Option<UrlThrottleCallback>) {
        if !self.unregistered {
            EventRouter::global().set_throttle_handler(self.token, handler);
        }
    }

    pub(crate) fn begin_shutdown(&self) {
        if !self.unregistered {
            EventRouter::global().begin_shutdown(self.token);
        }
    }

    pub(crate) fn unregister(&mut self) {
        if !self.unregistered {
            EventRouter::global().unregister(self.token);
            self.unregistered = true;
        }
    }

    pub(crate) fn overflow_dropped_count(&self) -> u64 {
        self.overflow_dropped.load(Ordering::Acquire)
    }

    pub(crate) fn disconnected_dropped_count(&self) -> u64 {
        self.disconnected_dropped.load(Ordering::Acquire)
    }

    pub(crate) fn throttle_panic_count(&self) -> u64 {
        self.throttle_panics.load(Ordering::Acquire)
    }
}

impl Drop for BridgeRegistration {
    fn drop(&mut self) {
        self.unregister();
    }
}

/// Converts any thread-safe [`FilterEngine`] implementation into a [`UrlThrottleCallback`].
pub fn filter_engine_to_callback<F: FilterEngine + Send + Sync + 'static>(
    engine: Arc<F>,
) -> UrlThrottleCallback {
    Arc::new(move |url, source_url, resource_type| {
        let req = FilterRequest {
            url,
            source_url,
            resource_type,
        };
        engine.evaluate(&req).into()
    })
}

/// Installs or clears the process-wide adblock callback consulted by
/// `ffi_on_adblock_check_request` when `bridge_token == 0` or a bridge has no
/// per-bridge override installed.
pub fn set_global_adblock_handler(handler: Option<UrlThrottleCallback>) {
    EventRouter::global().set_global_adblock_handler(handler);
}

/// Installs or clears a process-wide [`FilterEngine`] (such as `petal_adblock::AdblockEngine`)
/// for Chromium's `ContentBrowserClient::CreateURLLoaderThrottles` hook.
pub fn set_global_filter_engine<F: FilterEngine + Send + Sync + 'static>(engine: Option<Arc<F>>) {
    set_global_adblock_handler(engine.map(filter_engine_to_callback));
}

/// Returns total panics caught across the global adblock callback boundary.
pub fn global_adblock_panic_count() -> u64 {
    GLOBAL_ADBLOCK_PANICS.load(Ordering::Acquire)
}

/// Returns total events dropped globally because their target `bridge_token` was unregistered.
pub fn global_dropped_unregistered_events() -> u64 {
    GLOBAL_DROPPED_UNREGISTERED_EVENTS.load(Ordering::Acquire)
}

/// `extern "Rust"` callback invoked by C++ `PetalHostBridge` to enqueue events.
///
/// Strictly non-blocking (`try_send` on bounded MPSC channel), panic-fenced, and never
/// re-enters user code.
pub(crate) fn on_engine_event(event: FfiEngineEvent) {
    let _ = panic::catch_unwind(AssertUnwindSafe(move || {
        EventRouter::global().enqueue(event);
    }));
}

/// `extern "Rust"` callback invoked by C++ (potentially on `BrowserThread::IO`) for adblock checks.
pub(crate) fn on_url_throttle_check(request: &FfiUrlThrottleRequest) -> FfiThrottleDecision {
    panic::catch_unwind(AssertUnwindSafe(|| {
        EventRouter::global().evaluate_throttle(request)
    }))
    .unwrap_or(FfiThrottleDecision::Cancel)
}

/// `extern "Rust"` callback invoked by Chromium's `PetalUrlLoaderThrottle`
/// (`ContentBrowserClient::CreateURLLoaderThrottles`) on `BrowserThread::IO` / network sequences.
pub(crate) fn ffi_on_adblock_check_request(
    bridge_token: u64,
    _tab_id: u64,
    url: &str,
    source_url: &str,
    resource_type: &str,
) -> FfiThrottleDecision {
    panic::catch_unwind(AssertUnwindSafe(|| {
        EventRouter::global().check_adblock_request(bridge_token, url, source_url, resource_type)
    }))
    .unwrap_or(FfiThrottleDecision::Cancel)
}

/// `extern "Rust"` callback allowing C++ to check if a bridge token is still live.
pub(crate) fn is_bridge_token_active(bridge_token: u64) -> bool {
    panic::catch_unwind(AssertUnwindSafe(|| {
        EventRouter::global().is_active(bridge_token)
    }))
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[test]
    fn reentrant_drop_of_per_bridge_handler_does_not_deadlock_router_rwlock() {
        struct ReentrantDropGuard {
            token: u64,
            observed: Arc<AtomicBool>,
        }
        impl Drop for ReentrantDropGuard {
            fn drop(&mut self) {
                // Re-enters `EventRouter::slots` (`read()` lock) from inside Drop while
                // replacing or unregistering the handler. Would self-deadlock if the
                // write lock were held across drop.
                let active = is_bridge_token_active(self.token);
                self.observed.store(active, Ordering::Release);
            }
        }

        let (mut reg, _rx) = BridgeRegistration::allocate();
        let token = reg.token();
        let observed_during_drop = Arc::new(AtomicBool::new(false));

        // 1. Replace handler via `set_throttle_handler(None)` -> token is still active.
        let guard1 = ReentrantDropGuard {
            token,
            observed: Arc::clone(&observed_during_drop),
        };
        reg.set_throttle_handler(Some(Arc::new(move |_u, _s, _r| {
            let _keep = &guard1;
            FfiThrottleDecision::Proceed
        })));
        reg.set_throttle_handler(None);
        assert!(observed_during_drop.load(Ordering::Acquire));

        // 2. Unregister bridge while handler is installed -> token is already removed.
        let guard2 = ReentrantDropGuard {
            token,
            observed: Arc::clone(&observed_during_drop),
        };
        reg.set_throttle_handler(Some(Arc::new(move |_u, _s, _r| {
            let _keep = &guard2;
            FfiThrottleDecision::Proceed
        })));
        reg.unregister();
        assert!(!observed_during_drop.load(Ordering::Acquire));
    }

    #[test]
    fn reentrant_drop_of_global_handler_does_not_deadlock_router_rwlock() {
        struct GlobalReentrantDropGuard {
            completed: Arc<AtomicBool>,
        }
        impl Drop for GlobalReentrantDropGuard {
            fn drop(&mut self) {
                // Directly re-enters `global_adblock_handler.write()` from inside Drop.
                set_global_adblock_handler(None);
                self.completed.store(true, Ordering::Release);
            }
        }

        let drop_completed = Arc::new(AtomicBool::new(false));
        let guard = GlobalReentrantDropGuard {
            completed: Arc::clone(&drop_completed),
        };
        set_global_adblock_handler(Some(Arc::new(move |_u, _s, _r| {
            let _keep = &guard;
            FfiThrottleDecision::Proceed
        })));
        set_global_adblock_handler(None);
        assert!(drop_completed.load(Ordering::Acquire));
    }

    #[test]
    fn double_panic_in_callback_and_drop_fails_closed_without_abort() {
        struct PanicOnDrop(Arc<AtomicBool>);
        impl Drop for PanicOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
                panic!("simulated secondary panic inside Drop after callback panic");
            }
        }

        let (mut reg, _rx) = BridgeRegistration::allocate();
        let token = reg.token();
        let enter_barrier = Arc::new(std::sync::Barrier::new(2));
        let release_barrier = Arc::new(std::sync::Barrier::new(2));
        let drop_ran = Arc::new(AtomicBool::new(false));

        let enter_io = Arc::clone(&enter_barrier);
        let release_io = Arc::clone(&release_barrier);
        let bomb = PanicOnDrop(Arc::clone(&drop_ran));

        reg.set_throttle_handler(Some(Arc::new(move |_u, _s, _r| {
            let _captured = &bomb;
            enter_io.wait();
            release_io.wait();
            panic!("simulated primary panic inside throttle callback");
        })));

        let io_thread = std::thread::spawn(move || {
            ffi_on_adblock_check_request(
                token,
                1,
                "https://petal.dev/double-panic.js",
                "https://petal.dev/",
                "script",
            )
        });

        enter_barrier.wait();
        // Drop the router's reference so the IO thread owns the LAST Arc reference
        // when its callback panics and then drops `PanicOnDrop`.
        reg.set_throttle_handler(None);
        release_barrier.wait();

        let decision = io_thread
            .join()
            .expect("IO thread must survive double panic (closure panic + Drop panic)");
        assert_eq!(decision, FfiThrottleDecision::Cancel);
        assert!(drop_ran.load(Ordering::Acquire));
        assert_eq!(reg.throttle_panic_count(), 1);
        reg.unregister();
    }

    #[test]
    fn begin_shutdown_fails_closed_io_checks_while_preserving_teardown_events() {
        use crate::bridge::ffi::{
            FfiEventKind, FfiMemoryPressureLevel, FfiNavigationKind, FfiProfileMode, FfiReloadMode,
            FfiTabLifecycleState,
        };

        let (mut reg, rx) = BridgeRegistration::allocate();
        let token = reg.token();
        reg.set_throttle_handler(Some(Arc::new(|_u, _s, _r| FfiThrottleDecision::Proceed)));

        assert_eq!(
            ffi_on_adblock_check_request(
                token,
                1,
                "https://petal.dev/live.js",
                "https://petal.dev/",
                "script",
            ),
            FfiThrottleDecision::Proceed
        );

        // Once shutdown begins, IO adblock checks MUST fail closed immediately while
        // final C++ teardown events can still enqueue onto the bounded MPSC channel.
        reg.begin_shutdown();
        assert!(is_bridge_token_active(token));
        assert_eq!(
            ffi_on_adblock_check_request(
                token,
                1,
                "https://petal.dev/during-shutdown.js",
                "https://petal.dev/",
                "script",
            ),
            FfiThrottleDecision::Cancel
        );

        on_engine_event(FfiEngineEvent {
            bridge_token: token,
            kind: FfiEventKind::EngineShutdown,
            tab_id: 0,
            generation: 0,
            profile: FfiProfileMode::Normal,
            nav_kind: FfiNavigationKind::NativeHome,
            from_lifecycle: FfiTabLifecycleState::Active,
            to_lifecycle: FfiTabLifecycleState::Active,
            reload_mode: FfiReloadMode::Normal,
            pressure_level: FfiMemoryPressureLevel::Moderate,
            flag: false,
            focus_through_tab: false,
            has_pid: false,
            pid: 0,
            zoom_factor: 1.0,
            match_ordinal: 0,
            total_matches: 0,
            reclaimed_bytes: 0,
            discarded_tabs: 0,
            terminated_workers: 0,
            text_primary: String::new(),
        });
        assert!(
            matches!(
                rx.try_recv(),
                Ok(ev) if ev.kind == FfiEventKind::EngineShutdown
            ),
            "teardown events must still enqueue between begin_shutdown() and unregister()"
        );

        reg.unregister();
        assert!(!is_bridge_token_active(token));
    }
}
