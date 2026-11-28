//! Cross-platform OS memory pressure sensors and hardware RAM profiling (owned by `@verifier`).
//!
//! Unifies `Win32`, `Linux` (`PSI` + `cgroups` v2), and `macOS` (`libdispatch`) memory pressure
//! monitors behind [`MemoryPressureMonitor`] and exposes host RAM hardware tier detection via
//! [`query_local_system_memory`] and [`detect_local_hardware_profile`].

pub mod contract;
mod host;
pub mod linux;
pub mod macos;
pub mod win32;

pub use contract::{
    EXTREME_LOW_RAM_MAX_BYTES, GIB, HardwareProfile, MemoryPressureMonitor,
    PRESSURE_CHANNEL_CAPACITY, PressureError, ProcessIsolationMode, RamTier,
    STRICT_ISOLATION_MIN_BYTES, SystemMemoryInfo, ULTRA_LOW_RAM_MAX_BYTES,
};
pub(crate) use host::host_memory_backend;
pub use host::{
    HostMemoryBackend, MacOsTaskMemory, install_host_memory_backend, sample_macos_task_memory,
};
pub use linux::{
    LINUX_POLL_INTERVAL, LinuxMemoryPressureSensor, PsiMemoryMetrics, PsiMetricLine,
    classify_linux_memory_pressure, parse_cgroup_v2_limit, parse_cgroup_v2_ratio,
    parse_proc_meminfo, parse_psi_memory,
};
pub use macos::{
    DISPATCH_MEMORYPRESSURE_CRITICAL, DISPATCH_MEMORYPRESSURE_NORMAL, DISPATCH_MEMORYPRESSURE_WARN,
    classify_macos_memory_pressure_flags,
};
pub use win32::{DEFAULT_POLL_INTERVAL, classify_win32_memory_pressure};

/// Queries a point-in-time snapshot of local host physical and committed memory.
///
/// - On Windows and macOS, uses the installed host memory backend.
/// - On Linux, reads `/proc/meminfo` and parses it via [`linux::parse_proc_meminfo`].
/// - On other targets, returns [`PressureError::UnsupportedPlatform`].
pub fn query_local_system_memory() -> Result<SystemMemoryInfo, PressureError> {
    #[cfg(target_os = "linux")]
    {
        let content = std::fs::read_to_string("/proc/meminfo").map_err(|err| {
            PressureError::OsError(format!("failed to read /proc/meminfo: {err}"))
        })?;
        linux::parse_proc_meminfo(&content)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let backend = host_memory_backend()
            .ok_or(PressureError::UnsupportedPlatform(std::env::consts::OS))?;
        (backend.query)()
    }
}

/// Probes the local host's physical RAM and classifies it into a [`HardwareProfile`].
///
/// `opt_in_in_process_network_service` only takes effect on [`RamTier::ExtremeLowRam`] (`<= 5 GiB`);
/// higher RAM tiers unconditionally keep `network_service_in_process == false`.
pub fn detect_local_hardware_profile(
    opt_in_in_process_network_service: bool,
) -> Result<HardwareProfile, PressureError> {
    let memory = query_local_system_memory()?;
    Ok(HardwareProfile::from_system_memory(
        memory,
        opt_in_in_process_network_service,
    ))
}

/// Starts the native OS memory pressure monitor for the active target platform.
///
/// Selects [`LinuxMemoryPressureSensor`] on Linux and the host backend on Windows and macOS.
pub fn start_platform_pressure_monitor() -> Result<Box<dyn MemoryPressureMonitor>, PressureError> {
    #[cfg(target_os = "linux")]
    {
        let sensor = linux::LinuxMemoryPressureSensor::start()?;
        Ok(Box::new(sensor))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let backend = host_memory_backend()
            .ok_or(PressureError::UnsupportedPlatform(std::env::consts::OS))?;
        (backend.start)()
    }
}
