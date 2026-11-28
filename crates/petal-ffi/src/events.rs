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
use std::sync::atomic::{AtomicU64, Ordering};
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

    fn unregister(&self, token: u64) {
        let mut map = self
            .slots
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.remove(&token);
    }

    fn set_throttle_handler(&self, token: u64, handler: Option<UrlThrottleCallback>) {
        let mut map = self
            .slots
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = map.get_mut(&token) {
            slot.throttle_handler = handler;
        }
    }

    fn set_global_adblock_handler(&self, handler: Option<UrlThrottleCallback>) {
        let mut global_handler = self
            .global_adblock_handler
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *global_handler = handler;
    }

    fn is_active(&self, token: u64) -> bool {
        let map = self
            .slots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.contains_key(&token)
    }

    fn enqueue(&self, event: FfiEngineEvent) {
        let map = self
            .slots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(slot) = map.get(&event.bridge_token) else {
            GLOBAL_DROPPED_UNREGISTERED_EVENTS.fetch_add(1, Ordering::Relaxed);
            return;
        };

        match slot.tx.try_send(event) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                slot.overflow_dropped.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => {
                slot.disconnected_dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn invoke_handler(
        handler: &UrlThrottleCallback,
        url: &str,
        source_url: &str,
        resource_type: &str,
        panics_counter: &AtomicU64,
    ) -> FfiThrottleDecision {
        // Contain any panic inside user filter logic so `extern "Rust"` NEVER unwinds
        // or aborts across the C++ BrowserThread::IO boundary (fail-closed: Cancel).
        if let Ok(decision) =
            panic::catch_unwind(AssertUnwindSafe(|| handler(url, source_url, resource_type)))
        {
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
        if bridge_token != 0 {
            // Clone the Arcs under a short read lock and release BEFORE invoking the callback
            // so throttle evaluation never blocks router mutations.
            let (handler_opt, panics_counter) = {
                let map = self
                    .slots
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(slot) = map.get(&bridge_token) else {
                    // Fail-closed if the bridge is already torn down (zero post-close leaks).
                    return FfiThrottleDecision::Cancel;
                };
                (
                    slot.throttle_handler.as_ref().map(Arc::clone),
                    Arc::clone(&slot.throttle_panics),
                )
            };

            if let Some(handler) = handler_opt {
                return Self::invoke_handler(
                    &handler,
                    url,
                    source_url,
                    resource_type,
                    &panics_counter,
                );
            }
        }

        let global_handler = {
            let guard = self
                .global_adblock_handler
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.as_ref().map(Arc::clone)
        };

        match global_handler {
            Some(handler) => Self::invoke_handler(
                &handler,
                url,
                source_url,
                resource_type,
                &GLOBAL_ADBLOCK_PANICS,
            ),
            None => FfiThrottleDecision::Proceed,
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
/// Strictly non-blocking (`try_send` on bounded MPSC channel) and never re-enters user code.
pub(crate) fn on_engine_event(event: FfiEngineEvent) {
    EventRouter::global().enqueue(event);
}

/// `extern "Rust"` callback invoked by C++ (potentially on `BrowserThread::IO`) for adblock checks.
pub(crate) fn on_url_throttle_check(request: &FfiUrlThrottleRequest) -> FfiThrottleDecision {
    EventRouter::global().evaluate_throttle(request)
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
    EventRouter::global().check_adblock_request(bridge_token, url, source_url, resource_type)
}

/// `extern "Rust"` callback allowing C++ to check if a bridge token is still live.
pub(crate) fn is_bridge_token_active(bridge_token: u64) -> bool {
    EventRouter::global().is_active(bridge_token)
}
