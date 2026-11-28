//! Win32 memory pressure classification and polling defaults.

use std::time::Duration;

use crate::engine::MemoryPressureLevel;

/// Default polling interval used by the native Win32 sensor as a bounded
/// `WaitForMultipleObjects` timeout so `GlobalMemoryStatusEx` / `GetPerformanceInfo`
/// thresholds are also evaluated periodically.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Classifies Win32 memory pressure signals into a [`MemoryPressureLevel`].
///
/// - Returns `Some(MemoryPressureLevel::Critical)` when `low_memory_signaled` and
///   (`memory_load_percent >= 92` or `commit_ratio >= 0.92`), or when
///   `memory_load_percent >= 95` or `commit_ratio >= 0.95`.
/// - Returns `Some(MemoryPressureLevel::Moderate)` when `low_memory_signaled`,
///   `memory_load_percent >= 82`, or `commit_ratio >= 0.85`.
/// - Returns `None` otherwise.
pub fn classify_win32_memory_pressure(
    low_memory_signaled: bool,
    memory_load_percent: u32,
    commit_ratio: f64,
) -> Option<MemoryPressureLevel> {
    let critical = (low_memory_signaled && (memory_load_percent >= 92 || commit_ratio >= 0.92))
        || memory_load_percent >= 95
        || commit_ratio >= 0.95;
    if critical {
        return Some(MemoryPressureLevel::Critical);
    }

    let moderate = low_memory_signaled || memory_load_percent >= 82 || commit_ratio >= 0.85;
    if moderate {
        return Some(MemoryPressureLevel::Moderate);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_pressure_levels_across_thresholds() {
        assert_eq!(classify_win32_memory_pressure(false, 50, 0.50), None);
        assert_eq!(classify_win32_memory_pressure(false, 81, 0.84), None);

        assert_eq!(
            classify_win32_memory_pressure(true, 40, 0.40),
            Some(MemoryPressureLevel::Moderate)
        );
        assert_eq!(
            classify_win32_memory_pressure(false, 82, 0.40),
            Some(MemoryPressureLevel::Moderate)
        );
        assert_eq!(
            classify_win32_memory_pressure(false, 50, 0.85),
            Some(MemoryPressureLevel::Moderate)
        );

        assert_eq!(
            classify_win32_memory_pressure(true, 92, 0.40),
            Some(MemoryPressureLevel::Critical)
        );
        assert_eq!(
            classify_win32_memory_pressure(true, 50, 0.92),
            Some(MemoryPressureLevel::Critical)
        );
        assert_eq!(
            classify_win32_memory_pressure(false, 95, 0.40),
            Some(MemoryPressureLevel::Critical)
        );
        assert_eq!(
            classify_win32_memory_pressure(false, 50, 0.95),
            Some(MemoryPressureLevel::Critical)
        );
    }
}
