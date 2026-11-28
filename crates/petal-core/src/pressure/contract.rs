//! Shared contracts for OS memory pressure monitoring and RAM-adaptive hardware profiling.
//!
//! Defined by the Swarm Coordinator before workers implement platform-specific sensors
//! (`win32.rs`, `linux.rs`, `macos.rs`) and the adaptive process model (`process_model.rs`).

use std::fmt;
use std::time::Duration;

use crate::engine::MemoryPressureLevel;

/// Bounded channel capacity for OS memory pressure transition notifications.
pub const PRESSURE_CHANNEL_CAPACITY: usize = 32;

/// One gibibyte (`1,073,741,824` bytes).
pub const GIB: u64 = 1024 * 1024 * 1024;

/// Upper threshold (`5 GiB`) for [`RamTier::ExtremeLowRam`] (covers 4 GB systems).
pub const EXTREME_LOW_RAM_MAX_BYTES: u64 = 5 * GIB;

/// Upper threshold (`10 GiB`) for [`RamTier::UltraLowRam`] (covers ~8 GB systems, including
/// Windows 11 machines reporting ~7.6–8.0 GiB usable physical memory).
pub const ULTRA_LOW_RAM_MAX_BYTES: u64 = 10 * GIB;

/// Lower threshold (`14.5 GiB`) for [`RamTier::StrictIsolation`] (covers 16 GB+ systems,
/// including machines with hardware-reserved memory reporting ~15.5–15.9 GiB).
pub const STRICT_ISOLATION_MIN_BYTES: u64 = (14 * GIB) + (512 * 1024 * 1024);

/// Errors returned by OS memory pressure sensors and hardware RAM probes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PressureError {
    /// Sensor or probe is unavailable on the current operating system.
    UnsupportedPlatform(&'static str),
    /// Native OS API call failed.
    OsError(String),
    /// Sensor was already shut down.
    AlreadyStopped,
    /// Failed to parse kernel/cgroup telemetry text.
    ParseError(String),
}

impl fmt::Display for PressureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform(os) => {
                write!(f, "memory pressure sensor unsupported on platform: {os}")
            }
            Self::OsError(msg) => write!(f, "OS memory pressure error: {msg}"),
            Self::AlreadyStopped => write!(f, "memory pressure sensor has already stopped"),
            Self::ParseError(msg) => write!(f, "failed to parse memory pressure telemetry: {msg}"),
        }
    }
}

impl std::error::Error for PressureError {}

/// Point-in-time snapshot of host physical and committed virtual memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SystemMemoryInfo {
    /// Total usable physical RAM reported by the OS in bytes.
    pub total_physical_bytes: u64,
    /// Currently available physical RAM in bytes.
    pub available_physical_bytes: u64,
    /// Current system-wide committed memory in bytes (`0` if unavailable).
    pub commit_total_bytes: u64,
    /// System-wide commit limit in bytes (`0` if unavailable).
    pub commit_limit_bytes: u64,
    /// OS-reported memory load percentage (`0..=100`).
    pub memory_load_percent: u32,
}

impl SystemMemoryInfo {
    /// Returns total physical RAM in `GiB` (truncated to integer `MiB` precision to avoid lossy `u64` casts).
    pub fn total_gib(self) -> f64 {
        let mib = u32::try_from(self.total_physical_bytes / (1024 * 1024)).unwrap_or(u32::MAX);
        f64::from(mib) / 1024.0
    }

    /// Returns the committed memory ratio (`commit_total / commit_limit`) in `0.0..=1.0+`,
    /// or `0.0` when `commit_limit_bytes == 0`.
    pub fn commit_ratio(self) -> f64 {
        if self.commit_limit_bytes == 0 {
            return 0.0;
        }
        // Scale down to KiB/MiB buckets so ratio conversion fits cleanly into f64.
        let total_kib = u32::try_from(self.commit_total_bytes / 1024).unwrap_or(u32::MAX);
        let limit_kib = u32::try_from(self.commit_limit_bytes / 1024).unwrap_or(u32::MAX);
        if limit_kib == 0 {
            return 0.0;
        }
        f64::from(total_kib) / f64::from(limit_kib)
    }
}

/// Hardware RAM classification driving Petal's adaptive process model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RamTier {
    /// `<= 5 GiB` (e.g., 4 GB systems): tightest renderer pool; optional opt-in in-process
    /// network service allowed only when explicitly enabled.
    ExtremeLowRam,
    /// `> 5 GiB` and `<= 10 GiB` (e.g., ~8 GB Windows 11 laptops): `max_renderers = 4`,
    /// selective site isolation.
    UltraLowRam,
    /// `> 10 GiB` and `< 14.5 GiB` (e.g., 12 GB systems): `max_renderers = 6`,
    /// selective site isolation.
    Balanced,
    /// `>= 14.5 GiB` (16 GB+ systems): `StrictSiteIsolation` enabled, `max_live_tabs = 6`.
    StrictIsolation,
}

/// Site-isolation strategy selected by [`HardwareProfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProcessIsolationMode {
    /// Isolates banking, `COOP`, extension, authenticated, and `Incognito` origins into dedicated
    /// renderer processes while pooling public unauthenticated tabs.
    SelectiveIsolation,
    /// Strict site-per-process isolation across all web origins.
    StrictSiteIsolation,
}

/// RAM-adaptive hardware profile governing renderer pool bounds, live tab budgets, site
/// isolation mode, and optional `NetworkServiceInProcess` opt-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HardwareProfile {
    /// Detected total physical RAM in bytes.
    pub total_ram_bytes: u64,
    /// Detected available physical RAM in bytes at startup.
    pub available_ram_bytes: u64,
    /// Classified [`RamTier`].
    pub ram_tier: RamTier,
    /// Active [`ProcessIsolationMode`].
    pub isolation_mode: ProcessIsolationMode,
    /// Maximum concurrent web renderer processes permitted in the process pool.
    pub max_renderers: usize,
    /// Maximum live (non-discarded) background+foreground tabs kept resident before discarding.
    pub max_live_tabs: usize,
    /// Whether Chromium's optional `NetworkServiceInProcess` is enabled (STRICTLY `false` unless
    /// running on [`RamTier::ExtremeLowRam`] AND explicitly opted-in).
    pub network_service_in_process: bool,
}

impl HardwareProfile {
    /// Classifies `total_ram_bytes` into a deterministic [`HardwareProfile`].
    ///
    /// - `<= 5 GiB` (4 GB): [`RamTier::ExtremeLowRam`], `max_renderers = 3`, `max_live_tabs = 3`,
    ///   `SelectiveIsolation`, `network_service_in_process = opt_in_in_process_network_service`.
    /// - `<= 10 GiB` (~8 GB): [`RamTier::UltraLowRam`], `max_renderers = 4`, `max_live_tabs = 4`,
    ///   `SelectiveIsolation`, `network_service_in_process = false`.
    /// - `< 14.5 GiB` (~12 GB): [`RamTier::Balanced`], `max_renderers = 6`, `max_live_tabs = 5`,
    ///   `SelectiveIsolation`, `network_service_in_process = false`.
    /// - `>= 14.5 GiB` (16 GB+): [`RamTier::StrictIsolation`], `max_renderers = 10`,
    ///   `max_live_tabs = 6`, `StrictSiteIsolation`, `network_service_in_process = false`.
    pub const fn from_ram_bytes(
        total_ram_bytes: u64,
        available_ram_bytes: u64,
        opt_in_in_process_network_service: bool,
    ) -> Self {
        if total_ram_bytes <= EXTREME_LOW_RAM_MAX_BYTES {
            Self {
                total_ram_bytes,
                available_ram_bytes,
                ram_tier: RamTier::ExtremeLowRam,
                isolation_mode: ProcessIsolationMode::SelectiveIsolation,
                max_renderers: 3,
                max_live_tabs: 3,
                network_service_in_process: opt_in_in_process_network_service,
            }
        } else if total_ram_bytes <= ULTRA_LOW_RAM_MAX_BYTES {
            Self {
                total_ram_bytes,
                available_ram_bytes,
                ram_tier: RamTier::UltraLowRam,
                isolation_mode: ProcessIsolationMode::SelectiveIsolation,
                max_renderers: 4,
                max_live_tabs: 4,
                network_service_in_process: false,
            }
        } else if total_ram_bytes < STRICT_ISOLATION_MIN_BYTES {
            Self {
                total_ram_bytes,
                available_ram_bytes,
                ram_tier: RamTier::Balanced,
                isolation_mode: ProcessIsolationMode::SelectiveIsolation,
                max_renderers: 6,
                max_live_tabs: 5,
                network_service_in_process: false,
            }
        } else {
            Self {
                total_ram_bytes,
                available_ram_bytes,
                ram_tier: RamTier::StrictIsolation,
                isolation_mode: ProcessIsolationMode::StrictSiteIsolation,
                max_renderers: 10,
                max_live_tabs: 6,
                network_service_in_process: false,
            }
        }
    }

    /// Builds a [`HardwareProfile`] directly from a [`SystemMemoryInfo`] probe result.
    pub const fn from_system_memory(
        memory: SystemMemoryInfo,
        opt_in_in_process_network_service: bool,
    ) -> Self {
        Self::from_ram_bytes(
            memory.total_physical_bytes,
            memory.available_physical_bytes,
            opt_in_in_process_network_service,
        )
    }
}

/// Cross-platform OS memory pressure monitor contract implemented by Windows, Linux, and macOS
/// native sensors (`win32`, `linux`, `macos`).
pub trait MemoryPressureMonitor {
    /// Human-readable backend identifier (e.g., `"win32-memory-resource-notification"`,
    /// `"linux-psi-cgroupv2"`, `"macos-dispatch-memorypressure"`).
    fn backend_name(&self) -> &'static str;

    /// Returns `true` while the background monitoring loop / dispatch source is active.
    fn is_running(&self) -> bool;

    /// Returns the most recently observed [`MemoryPressureLevel`] (`None` when nominal).
    fn current_level(&self) -> Option<MemoryPressureLevel>;

    /// Non-blocking receive of the next emitted [`MemoryPressureLevel`] transition.
    fn try_recv(&self) -> Option<MemoryPressureLevel>;

    /// Blocks up to `timeout` waiting for the next [`MemoryPressureLevel`] transition.
    fn recv_timeout(&self, timeout: Duration) -> Option<MemoryPressureLevel>;

    /// Queries the current host physical/commit memory snapshot.
    fn query_system_memory(&self) -> Result<SystemMemoryInfo, PressureError>;

    /// Cleanly cancels the native OS monitor, wakes/joins any worker thread, and releases handles.
    fn shutdown(&mut self) -> Result<(), PressureError>;
}
