//! Host OS memory services. Callers in Layer 0 only receive Rust values and traits.

#[cfg(target_os = "macos")]
mod macos_task;
#[cfg(target_os = "macos")]
mod pressure_macos;
#[cfg(target_os = "windows")]
mod pressure_win32;
#[cfg(target_os = "linux")]
mod reclaim_linux;
#[cfg(target_os = "macos")]
mod reclaim_macos;
#[cfg(target_os = "windows")]
mod reclaim_win32;

#[cfg(target_os = "macos")]
pub use pressure_macos::MacOsMemoryPressureSensor;
#[cfg(target_os = "windows")]
pub use pressure_win32::{Win32MemoryPressureSensor, query_win32_system_memory};
#[cfg(target_os = "linux")]
pub use reclaim_linux::reclaim_linux_region;
#[cfg(target_os = "macos")]
pub use reclaim_macos::{decommit_macos_region, recommit_macos_region};
#[cfg(target_os = "windows")]
pub use reclaim_win32::{trim_current_process_working_set, trim_process_working_set};

/// Install the memory services used by the control plane without starting a sensor.
pub fn install() {
    #[cfg(target_os = "windows")]
    petal_core::pressure::install_host_memory_backend(petal_core::pressure::HostMemoryBackend {
        query: query_win32_system_memory,
        start: || Ok(Box::new(Win32MemoryPressureSensor::start()?)),
        trim_working_set: Some(|pid| match pid {
            Some(pid) => trim_process_working_set(pid),
            None => trim_current_process_working_set(),
        }),
        sample_macos_task: None,
    });
    #[cfg(target_os = "macos")]
    petal_core::pressure::install_host_memory_backend(petal_core::pressure::HostMemoryBackend {
        query: MacOsMemoryPressureSensor::query_system_memory,
        start: || Ok(Box::new(MacOsMemoryPressureSensor::start()?)),
        trim_working_set: None,
        sample_macos_task: Some(macos_task::sample_current),
    });
}
