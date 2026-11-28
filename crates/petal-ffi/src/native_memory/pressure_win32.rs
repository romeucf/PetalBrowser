//! Win32 OS Memory Pressure Sensor (owned by `@sensor-win32`).
//!
//! Uses Windows `CreateMemoryResourceNotification` (`LowMemoryResourceNotification`),
//! `GlobalMemoryStatusEx`, and `GetPerformanceInfo` to monitor host physical and
//! committed memory pressure without polling overhead when idle.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use petal_core::engine::MemoryPressureLevel;
use petal_core::pressure::contract::PRESSURE_CHANNEL_CAPACITY;
use petal_core::pressure::{
    DEFAULT_POLL_INTERVAL, MemoryPressureMonitor, PressureError, SystemMemoryInfo,
    classify_win32_memory_pressure,
};

const LEVEL_NONE: u8 = 0;
const LEVEL_MODERATE: u8 = 1;
const LEVEL_CRITICAL: u8 = 2;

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

/// Queries live host physical and committed memory statistics on Windows via
/// `GlobalMemoryStatusEx` and `GetPerformanceInfo`.
pub fn query_win32_system_memory() -> Result<SystemMemoryInfo, PressureError> {
    win32_impl::query_system_memory()
}

/// Native Windows memory pressure sensor backed by `CreateMemoryResourceNotification`,
/// `GlobalMemoryStatusEx`, and `GetPerformanceInfo`.
pub struct Win32MemoryPressureSensor {
    running: Arc<AtomicBool>,
    current_level: Arc<AtomicU8>,
    rx: Mutex<mpsc::Receiver<MemoryPressureLevel>>,
    native: Option<win32_impl::NativeHandles>,
}

impl Win32MemoryPressureSensor {
    /// Starts the Win32 memory pressure sensor with [`DEFAULT_POLL_INTERVAL`] (2 seconds).
    pub fn start() -> Result<Self, PressureError> {
        Self::start_with_poll_interval(DEFAULT_POLL_INTERVAL)
    }

    /// Starts the Win32 memory pressure sensor with a custom `WaitForMultipleObjects`
    /// poll timeout.
    pub fn start_with_poll_interval(poll_interval: Duration) -> Result<Self, PressureError> {
        win32_impl::start_sensor(poll_interval)
    }
}

impl MemoryPressureMonitor for Win32MemoryPressureSensor {
    fn backend_name(&self) -> &'static str {
        "win32-memory-resource-notification"
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    fn current_level(&self) -> Option<MemoryPressureLevel> {
        decode_level(self.current_level.load(Ordering::Acquire))
    }

    fn try_recv(&self) -> Option<MemoryPressureLevel> {
        let guard = self.rx.lock().ok()?;
        guard.try_recv().ok()
    }

    fn recv_timeout(&self, timeout: Duration) -> Option<MemoryPressureLevel> {
        let guard = self.rx.lock().ok()?;
        guard.recv_timeout(timeout).ok()
    }

    fn query_system_memory(&self) -> Result<SystemMemoryInfo, PressureError> {
        query_win32_system_memory()
    }

    fn shutdown(&mut self) -> Result<(), PressureError> {
        win32_impl::shutdown_sensor(self)
    }
}

impl Drop for Win32MemoryPressureSensor {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

mod win32_impl {
    use std::mem::{size_of, zeroed};
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_FAILED, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Memory::{
        CreateMemoryResourceNotification, LowMemoryResourceNotification,
        QueryMemoryResourceNotification,
    };
    use windows_sys::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};

    use super::{
        PRESSURE_CHANNEL_CAPACITY, Win32MemoryPressureSensor, classify_win32_memory_pressure,
        decode_level, encode_level,
    };
    use petal_core::engine::MemoryPressureLevel;
    use petal_core::pressure::contract::{PressureError, SystemMemoryInfo};

    #[derive(Clone, Copy)]
    pub(super) struct SendHandle(HANDLE);

    #[allow(unsafe_code)]
    // SAFETY: Win32 `HANDLE` values for events and memory resource notifications are
    // kernel-object handles safe to wait on and query from a dedicated worker thread,
    // and they are closed strictly after the worker thread is joined.
    unsafe impl Send for SendHandle {}

    pub(super) struct NativeHandles {
        shutdown_event: HANDLE,
        low_mem_handle: HANDLE,
        worker: Option<JoinHandle<()>>,
    }

    pub(super) fn query_system_memory() -> Result<SystemMemoryInfo, PressureError> {
        let mem_status = global_memory_status_ex()?;
        let perf_info = performance_info()?;

        let page_size = u64::try_from(perf_info.PageSize).unwrap_or(u64::MAX);
        let commit_total = u64::try_from(perf_info.CommitTotal).unwrap_or(u64::MAX);
        let commit_limit = u64::try_from(perf_info.CommitLimit).unwrap_or(u64::MAX);

        Ok(SystemMemoryInfo {
            total_physical_bytes: mem_status.ullTotalPhys,
            available_physical_bytes: mem_status.ullAvailPhys,
            commit_total_bytes: commit_total.saturating_mul(page_size),
            commit_limit_bytes: commit_limit.saturating_mul(page_size),
            memory_load_percent: mem_status.dwMemoryLoad,
        })
    }

    #[allow(unsafe_code)]
    fn global_memory_status_ex() -> Result<MEMORYSTATUSEX, PressureError> {
        let mut status: MEMORYSTATUSEX = unsafe {
            // SAFETY: `MEMORYSTATUSEX` is a plain C struct; zero-initialization followed by
            // setting `dwLength` to its exact byte size is required by Win32 `GlobalMemoryStatusEx`.
            zeroed()
        };
        status.dwLength = u32::try_from(size_of::<MEMORYSTATUSEX>()).unwrap_or(u32::MAX);

        let ok = unsafe {
            // SAFETY: `status` is a valid, properly sized mutable `MEMORYSTATUSEX` pointer.
            GlobalMemoryStatusEx(&raw mut status)
        };
        if ok == 0 {
            return Err(PressureError::OsError(format!(
                "GlobalMemoryStatusEx failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(status)
    }

    #[allow(unsafe_code)]
    fn performance_info() -> Result<PERFORMANCE_INFORMATION, PressureError> {
        let mut info: PERFORMANCE_INFORMATION = unsafe {
            // SAFETY: `PERFORMANCE_INFORMATION` is a plain C struct; zero-initialization
            // followed by setting `cb` to its exact byte size is required by `GetPerformanceInfo`.
            zeroed()
        };
        let cb = u32::try_from(size_of::<PERFORMANCE_INFORMATION>()).unwrap_or(u32::MAX);
        info.cb = cb;

        let ok = unsafe {
            // SAFETY: `info` is a valid mutable `PERFORMANCE_INFORMATION` pointer and `cb`
            // matches `size_of::<PERFORMANCE_INFORMATION>()`.
            GetPerformanceInfo(&raw mut info, cb)
        };
        if ok == 0 {
            return Err(PressureError::OsError(format!(
                "GetPerformanceInfo failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(info)
    }

    #[allow(unsafe_code)]
    fn create_shutdown_event() -> Result<HANDLE, PressureError> {
        let handle = unsafe {
            // SAFETY: Creating an unnamed manual-reset (`bManualReset = 1`), initially
            // non-signaled (`bInitialState = 0`) event with default security attributes.
            CreateEventW(ptr::null(), 1, 0, ptr::null())
        };
        if handle.is_null() {
            return Err(PressureError::OsError(format!(
                "CreateEventW failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(handle)
    }

    #[allow(unsafe_code)]
    fn create_low_memory_notification() -> Result<HANDLE, PressureError> {
        let handle = unsafe {
            // SAFETY: `LowMemoryResourceNotification` is a valid `MEMORY_RESOURCE_NOTIFICATION_TYPE`.
            CreateMemoryResourceNotification(LowMemoryResourceNotification)
        };
        if handle.is_null() {
            return Err(PressureError::OsError(format!(
                "CreateMemoryResourceNotification failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(handle)
    }

    #[allow(unsafe_code)]
    fn close_handle_raw(handle: HANDLE) {
        if !handle.is_null() {
            unsafe {
                // SAFETY: `handle` is a valid non-null Win32 handle owned by this sensor and
                // closed exactly once after the worker thread has joined.
                let _ = CloseHandle(handle);
            }
        }
    }

    #[allow(unsafe_code)]
    fn query_low_memory_state(low_mem_handle: HANDLE) -> bool {
        let mut is_low: i32 = 0;
        let ok = unsafe {
            // SAFETY: `low_mem_handle` is a live memory resource notification handle and
            // `is_low` is a valid mutable `BOOL` (`i32`) pointer.
            QueryMemoryResourceNotification(low_mem_handle, &raw mut is_low)
        };
        ok != 0 && is_low != 0
    }

    #[allow(unsafe_code)]
    fn wait_for_handles(handles: &[HANDLE; 2], timeout_ms: u32) -> u32 {
        unsafe {
            // SAFETY: `handles` contains two valid live Win32 handles (shutdown event and
            // low-memory notification); `bWaitAll = 0` wakes when either is signaled.
            WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout_ms)
        }
    }

    pub(super) fn start_sensor(
        poll_interval: Duration,
    ) -> Result<Win32MemoryPressureSensor, PressureError> {
        let shutdown_event = create_shutdown_event()?;
        let low_mem_handle = match create_low_memory_notification() {
            Ok(h) => h,
            Err(err) => {
                close_handle_raw(shutdown_event);
                return Err(err);
            }
        };

        let (tx, rx) = mpsc::sync_channel::<MemoryPressureLevel>(PRESSURE_CHANNEL_CAPACITY);
        let running = Arc::new(AtomicBool::new(true));
        let current_level = Arc::new(AtomicU8::new(encode_level(None)));

        let worker_running = Arc::clone(&running);
        let worker_level = Arc::clone(&current_level);
        let send_shutdown = SendHandle(shutdown_event);
        let send_low_mem = SendHandle(low_mem_handle);
        let timeout_ms = u32::try_from(poll_interval.as_millis()).unwrap_or(u32::MAX);

        let worker = std::thread::Builder::new()
            .name("petal-win32-pressure".to_owned())
            .spawn(move || {
                run_worker_loop(
                    send_shutdown,
                    send_low_mem,
                    timeout_ms,
                    &worker_running,
                    &worker_level,
                    &tx,
                );
            })
            .map_err(|err| {
                close_handle_raw(low_mem_handle);
                close_handle_raw(shutdown_event);
                PressureError::OsError(format!("failed to spawn win32 pressure thread: {err}"))
            })?;

        Ok(Win32MemoryPressureSensor {
            running,
            current_level,
            rx: Mutex::new(rx),
            native: Some(NativeHandles {
                shutdown_event,
                low_mem_handle,
                worker: Some(worker),
            }),
        })
    }

    fn run_worker_loop(
        shutdown_handle: SendHandle,
        low_mem_handle: SendHandle,
        timeout_ms: u32,
        running: &AtomicBool,
        current_level: &AtomicU8,
        tx: &mpsc::SyncSender<MemoryPressureLevel>,
    ) {
        let handles = [shutdown_handle.0, low_mem_handle.0];

        while running.load(Ordering::Acquire) {
            let wait_result = wait_for_handles(&handles, timeout_ms);
            if wait_result == WAIT_OBJECT_0 || wait_result == WAIT_FAILED {
                break;
            }

            let is_low = query_low_memory_state(low_mem_handle.0);
            if let Ok(info) = query_system_memory() {
                let next = classify_win32_memory_pressure(
                    is_low,
                    info.memory_load_percent,
                    info.commit_ratio(),
                );
                let prev = decode_level(current_level.load(Ordering::Acquire));
                if next != prev {
                    current_level.store(encode_level(next), Ordering::Release);
                    if let Some(level) = next {
                        let _ = tx.try_send(level);
                    }
                }
            }
        }

        running.store(false, Ordering::Release);
    }

    #[allow(unsafe_code)]
    pub(super) fn shutdown_sensor(
        sensor: &mut Win32MemoryPressureSensor,
    ) -> Result<(), PressureError> {
        sensor.running.store(false, Ordering::Release);
        let Some(mut handles) = sensor.native.take() else {
            return Ok(());
        };

        let set_ok = unsafe {
            // SAFETY: `handles.shutdown_event` is a valid manual-reset event owned by this
            // sensor and has not yet been closed.
            SetEvent(handles.shutdown_event)
        };

        if let Some(worker) = handles.worker.take() {
            let _ = worker.join();
        }

        close_handle_raw(handles.low_mem_handle);
        close_handle_raw(handles.shutdown_event);

        if set_ok == 0 {
            return Err(PressureError::OsError(format!(
                "SetEvent failed during shutdown: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_win32_system_memory_probe_and_sensor_lifecycle() {
        let info = query_win32_system_memory().expect("win32 system memory query must succeed");
        eprintln!(
            "live win32 memory: total={:.2} GiB ({} B), avail={} B, load={}%, commit={}/{} B (ratio={:.3})",
            info.total_gib(),
            info.total_physical_bytes,
            info.available_physical_bytes,
            info.memory_load_percent,
            info.commit_total_bytes,
            info.commit_limit_bytes,
            info.commit_ratio(),
        );
        assert!(info.total_physical_bytes > 0);
        assert!(info.available_physical_bytes <= info.total_physical_bytes);
        assert!(info.commit_limit_bytes >= info.commit_total_bytes || info.commit_limit_bytes > 0);
        assert!(info.memory_load_percent <= 100);

        let mut sensor =
            Win32MemoryPressureSensor::start_with_poll_interval(Duration::from_millis(25))
                .expect("win32 sensor should start");
        assert_eq!(sensor.backend_name(), "win32-memory-resource-notification");
        assert!(sensor.is_running());

        let snapshot = sensor
            .query_system_memory()
            .expect("sensor query_system_memory should succeed");
        assert!(snapshot.total_physical_bytes > 0);

        // Wait briefly for at least one loop tick, then test idempotent shutdown.
        let _ = sensor.recv_timeout(Duration::from_millis(40));
        sensor.shutdown().expect("first shutdown must succeed");
        assert!(!sensor.is_running());
        sensor
            .shutdown()
            .expect("second shutdown must be idempotent");
    }
}
