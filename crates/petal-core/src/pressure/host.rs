//! Host memory capabilities supplied by the composition layer.

use std::sync::OnceLock;

use super::{MemoryPressureMonitor, PressureError, SystemMemoryInfo};
use crate::reclaim::{ReclaimError, ReclaimOutcome};

type TrimWorkingSet = fn(Option<u32>) -> Result<ReclaimOutcome, ReclaimError>;

/// Current process memory values from the macOS task port.
#[derive(Debug, Clone, Copy)]
pub struct MacOsTaskMemory {
    /// Parent process ID when available.
    pub parent_pid: Option<u32>,
    /// Physical footprint attributed to the task.
    pub phys_footprint_bytes: u64,
    /// Resident bytes, including shareable pages.
    pub resident_size_bytes: u64,
    /// Internal task memory.
    pub internal_bytes: u64,
    /// Externally backed task memory.
    pub external_bytes: u64,
    /// Compressed task memory.
    pub compressed_bytes: u64,
    /// Reusable task memory.
    pub reusable_bytes: u64,
}

/// Platform memory operations installed by the native host.
#[derive(Debug, Clone, Copy)]
pub struct HostMemoryBackend {
    /// Query available and committed system memory.
    pub query: fn() -> Result<SystemMemoryInfo, PressureError>,
    /// Start memory-pressure notifications.
    pub start: fn() -> Result<Box<dyn MemoryPressureMonitor>, PressureError>,
    /// Trim the working set of the current process or the specified PID.
    pub trim_working_set: Option<TrimWorkingSet>,
    /// Read macOS task memory or return a Mach error code.
    pub sample_macos_task: Option<fn() -> Result<MacOsTaskMemory, i32>>,
}

static HOST_MEMORY: OnceLock<HostMemoryBackend> = OnceLock::new();

/// Install the native host's memory capabilities once per process.
pub fn install_host_memory_backend(backend: HostMemoryBackend) {
    let _ = HOST_MEMORY.set(backend);
}

pub(crate) fn host_memory_backend() -> Option<&'static HostMemoryBackend> {
    HOST_MEMORY.get()
}

/// Read a macOS task snapshot when the native host provides the capability.
pub fn sample_macos_task_memory() -> Option<Result<MacOsTaskMemory, i32>> {
    let sample = host_memory_backend()?.sample_macos_task?;
    Some(sample())
}
