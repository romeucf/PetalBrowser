//! macOS memory pressure sensor backed by libdispatch.

use petal_core::engine::MemoryPressureLevel;
use petal_core::pressure::{
    DISPATCH_MEMORYPRESSURE_CRITICAL, DISPATCH_MEMORYPRESSURE_NORMAL, DISPATCH_MEMORYPRESSURE_WARN,
    MemoryPressureMonitor, PressureError, SystemMemoryInfo, classify_macos_memory_pressure_flags,
};
use std::time::Duration;

mod platform {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, Ordering};
    use std::sync::{Arc, Condvar, Mutex, mpsc};
    use std::time::Duration;

    use super::{
        DISPATCH_MEMORYPRESSURE_CRITICAL, DISPATCH_MEMORYPRESSURE_NORMAL,
        DISPATCH_MEMORYPRESSURE_WARN, classify_macos_memory_pressure_flags,
    };
    use petal_core::engine::MemoryPressureLevel;
    use petal_core::pressure::contract::{
        PRESSURE_CHANNEL_CAPACITY, PressureError, SystemMemoryInfo,
    };

    const LEVEL_NONE: u8 = 0;
    const LEVEL_MODERATE: u8 = 1;
    const LEVEL_CRITICAL: u8 = 2;
    const DISPATCH_QUEUE_PRIORITY_DEFAULT: isize = 0;

    #[allow(unsafe_code)]
    unsafe extern "C" {
        static _dispatch_source_type_memorypressure: c_void;

        fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut c_void;
        fn dispatch_source_create(
            source_type: *const c_void,
            handle: usize,
            mask: usize,
            queue: *mut c_void,
        ) -> *mut c_void;
        fn dispatch_source_set_context(source: *mut c_void, context: *mut c_void);
        fn dispatch_source_set_event_handler_f(
            source: *mut c_void,
            handler: extern "C" fn(*mut c_void),
        );
        fn dispatch_source_set_cancel_handler_f(
            source: *mut c_void,
            handler: extern "C" fn(*mut c_void),
        );
        fn dispatch_source_get_data(source: *mut c_void) -> usize;
        fn dispatch_resume(object: *mut c_void);
        fn dispatch_source_cancel(source: *mut c_void);
        fn dispatch_release(object: *mut c_void);
        fn sysctlbyname(
            name: *const u8,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *mut c_void,
            newlen: usize,
        ) -> i32;
    }

    const fn encode_level(level: Option<MemoryPressureLevel>) -> u8 {
        match level {
            None => LEVEL_NONE,
            Some(MemoryPressureLevel::Moderate) => LEVEL_MODERATE,
            Some(MemoryPressureLevel::Critical) => LEVEL_CRITICAL,
        }
    }

    const fn decode_level(raw: u8) -> Option<MemoryPressureLevel> {
        match raw {
            LEVEL_MODERATE => Some(MemoryPressureLevel::Moderate),
            LEVEL_CRITICAL => Some(MemoryPressureLevel::Critical),
            _ => None,
        }
    }

    struct MacOsSensorState {
        source: AtomicPtr<c_void>,
        running: AtomicBool,
        current_level: AtomicU8,
        tx: mpsc::SyncSender<MemoryPressureLevel>,
        cancel_done: (Mutex<bool>, Condvar),
    }

    #[allow(unsafe_code)]
    extern "C" fn on_memory_pressure_event(ctx: *mut c_void) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if ctx.is_null() {
                return;
            }
            // SAFETY: `ctx` is a valid `Arc<MacOsSensorState>` pointer retained for the lifetime of
            // the dispatch source until `on_memory_pressure_cancel` releases it.
            let state = unsafe { &*ctx.cast::<MacOsSensorState>() };
            let source = state.source.load(Ordering::Acquire);
            if source.is_null() {
                return;
            }
            // SAFETY: `source` is a live `dispatch_source_t` owned by this sensor.
            let flags = unsafe { dispatch_source_get_data(source) };
            let level = classify_macos_memory_pressure_flags(flags);
            let prev = decode_level(
                state
                    .current_level
                    .swap(encode_level(level), Ordering::AcqRel),
            );
            if level != prev
                && let Some(active) = level
            {
                let _ = state.tx.try_send(active);
            }
        }));
    }

    #[allow(unsafe_code)]
    extern "C" fn on_memory_pressure_cancel(ctx: *mut c_void) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if ctx.is_null() {
                return;
            }
            // SAFETY: `ctx` was created via `Arc::into_raw` when configuring the dispatch source and
            // is reclaimed exactly once here when `libdispatch` invokes the cancel handler.
            let state = unsafe { Arc::from_raw(ctx.cast::<MacOsSensorState>()) };
            state.source.store(ptr::null_mut(), Ordering::Release);
            state.running.store(false, Ordering::Release);
            let (lock, cvar) = &state.cancel_done;
            {
                let mut done = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *done = true;
            }
            cvar.notify_all();
        }));
    }

    /// macOS `libdispatch` memory pressure sensor backed by `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE`.
    pub struct MacOsMemoryPressureSensor {
        state: Arc<MacOsSensorState>,
        rx: mpsc::Receiver<MemoryPressureLevel>,
        source: Option<*mut c_void>,
    }

    // SAFETY: `dispatch_source_t` is thread-safe for `dispatch_source_cancel` and
    // `dispatch_release` in `libdispatch`.
    #[allow(unsafe_code)]
    unsafe impl Send for MacOsMemoryPressureSensor {}

    impl std::fmt::Debug for MacOsMemoryPressureSensor {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("MacOsMemoryPressureSensor")
                .field("running", &self.state.running.load(Ordering::Acquire))
                .field("current_level", &self.current_level())
                .finish_non_exhaustive()
        }
    }

    impl MacOsMemoryPressureSensor {
        pub(super) fn start_impl() -> Result<Self, PressureError> {
            let (tx, rx) = mpsc::sync_channel::<MemoryPressureLevel>(PRESSURE_CHANNEL_CAPACITY);
            let mask = DISPATCH_MEMORYPRESSURE_NORMAL
                | DISPATCH_MEMORYPRESSURE_WARN
                | DISPATCH_MEMORYPRESSURE_CRITICAL;

            // SAFETY: `dispatch_get_global_queue` and `dispatch_source_create` are thread-safe
            // `libdispatch` C APIs; `_dispatch_source_type_memorypressure` is a static descriptor.
            let source = unsafe {
                let queue = dispatch_get_global_queue(DISPATCH_QUEUE_PRIORITY_DEFAULT, 0);
                dispatch_source_create(
                    ptr::addr_of!(_dispatch_source_type_memorypressure),
                    0,
                    mask,
                    queue,
                )
            };
            if source.is_null() {
                return Err(PressureError::OsError(
                    "dispatch_source_create(DISPATCH_SOURCE_TYPE_MEMORYPRESSURE) returned null"
                        .to_owned(),
                ));
            }

            let state = Arc::new(MacOsSensorState {
                source: AtomicPtr::new(source),
                running: AtomicBool::new(true),
                current_level: AtomicU8::new(LEVEL_NONE),
                tx,
                cancel_done: (Mutex::new(false), Condvar::new()),
            });
            let ctx_ptr = Arc::into_raw(Arc::clone(&state)).cast::<c_void>();

            // SAFETY: `source` is non-null, `ctx_ptr` owns an `Arc` reference released in
            // `on_memory_pressure_cancel`, and handlers are configured before `dispatch_resume`.
            unsafe {
                dispatch_source_set_context(source, ctx_ptr.cast_mut());
                dispatch_source_set_event_handler_f(source, on_memory_pressure_event);
                dispatch_source_set_cancel_handler_f(source, on_memory_pressure_cancel);
                dispatch_resume(source);
            }

            Ok(Self {
                state,
                rx,
                source: Some(source),
            })
        }

        pub(super) fn is_running(&self) -> bool {
            self.state.running.load(Ordering::Acquire)
        }

        pub(super) fn current_level(&self) -> Option<MemoryPressureLevel> {
            decode_level(self.state.current_level.load(Ordering::Acquire))
        }

        pub(super) fn try_recv(&self) -> Option<MemoryPressureLevel> {
            self.rx.try_recv().ok()
        }

        pub(super) fn recv_timeout(&self, timeout: Duration) -> Option<MemoryPressureLevel> {
            self.rx.recv_timeout(timeout).ok()
        }

        pub(crate) fn query_system_memory() -> Result<SystemMemoryInfo, PressureError> {
            let mut memsize: u64 = 0;
            let mut len = std::mem::size_of::<u64>();
            // SAFETY: `hw.memsize` is a NUL-terminated C string and `memsize`/`len` are valid
            // writable buffers sized for `u64`.
            let rc = unsafe {
                sysctlbyname(
                    b"hw.memsize\0".as_ptr(),
                    ptr::addr_of_mut!(memsize).cast::<c_void>(),
                    ptr::addr_of_mut!(len),
                    ptr::null_mut(),
                    0,
                )
            };
            if rc != 0 {
                return Err(PressureError::OsError(format!(
                    "sysctlbyname(\"hw.memsize\") failed with code {rc}"
                )));
            }
            Ok(SystemMemoryInfo {
                total_physical_bytes: memsize,
                available_physical_bytes: 0,
                commit_total_bytes: 0,
                commit_limit_bytes: 0,
                memory_load_percent: 0,
            })
        }

        pub(super) fn shutdown(&mut self) -> Result<(), PressureError> {
            let Some(source) = self.source.take() else {
                return Err(PressureError::AlreadyStopped);
            };
            // SAFETY: `source` is a valid resumed `dispatch_source_t`; cancelling triggers
            // `on_memory_pressure_cancel`, and `dispatch_release` balances `dispatch_source_create`.
            unsafe {
                dispatch_source_cancel(source);
            }
            let (lock, cvar) = &self.state.cancel_done;
            let mut guard = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while !*guard {
                guard = cvar
                    .wait(guard)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            // SAFETY: Cancel handler has completed, so `source` can be safely released.
            unsafe {
                dispatch_release(source);
            }
            Ok(())
        }
    }

    impl Drop for MacOsMemoryPressureSensor {
        fn drop(&mut self) {
            let _ = self.shutdown();
        }
    }
}

pub use platform::MacOsMemoryPressureSensor;

impl MacOsMemoryPressureSensor {
    /// Starts the macOS `libdispatch` memory pressure sensor.

    pub fn start() -> Result<Self, PressureError> {
        Self::start_impl()
    }
}

impl MemoryPressureMonitor for MacOsMemoryPressureSensor {
    fn backend_name(&self) -> &'static str {
        "macos-dispatch-memorypressure"
    }

    fn is_running(&self) -> bool {
        Self::is_running(self)
    }

    fn current_level(&self) -> Option<MemoryPressureLevel> {
        Self::current_level(self)
    }

    fn try_recv(&self) -> Option<MemoryPressureLevel> {
        Self::try_recv(self)
    }

    fn recv_timeout(&self, timeout: Duration) -> Option<MemoryPressureLevel> {
        Self::recv_timeout(self, timeout)
    }

    fn query_system_memory(&self) -> Result<SystemMemoryInfo, PressureError> {
        Self::query_system_memory()
    }

    fn shutdown(&mut self) -> Result<(), PressureError> {
        Self::shutdown(self)
    }
}
