//! OS-native CPU-rendered browser chrome backends and optional Slint software fallback.

#[cfg(target_os = "windows")]
pub mod win32;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(feature = "slint-cpu")]
pub mod slint_cpu;
