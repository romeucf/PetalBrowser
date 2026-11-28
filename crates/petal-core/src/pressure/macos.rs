//! Classification of macOS memory pressure notifications.

use crate::engine::MemoryPressureLevel;

/// `libdispatch` memory pressure flag indicating nominal system memory availability.
pub const DISPATCH_MEMORYPRESSURE_NORMAL: usize = 0x01;

/// `libdispatch` memory pressure flag indicating warning/moderate memory pressure.
pub const DISPATCH_MEMORYPRESSURE_WARN: usize = 0x02;

/// `libdispatch` memory pressure flag indicating critical memory pressure.
pub const DISPATCH_MEMORYPRESSURE_CRITICAL: usize = 0x04;

/// Classifies `libdispatch` memory pressure flags into [`MemoryPressureLevel`].
///
/// - `(flags & DISPATCH_MEMORYPRESSURE_CRITICAL) != 0` -> `Some(MemoryPressureLevel::Critical)`
/// - `(flags & DISPATCH_MEMORYPRESSURE_WARN) != 0` -> `Some(MemoryPressureLevel::Moderate)`
/// - otherwise -> `None`
pub const fn classify_macos_memory_pressure_flags(flags: usize) -> Option<MemoryPressureLevel> {
    if (flags & DISPATCH_MEMORYPRESSURE_CRITICAL) != 0 {
        Some(MemoryPressureLevel::Critical)
    } else if (flags & DISPATCH_MEMORYPRESSURE_WARN) != 0 {
        Some(MemoryPressureLevel::Moderate)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_macos_dispatch_memory_pressure_flags() {
        assert_eq!(
            classify_macos_memory_pressure_flags(DISPATCH_MEMORYPRESSURE_NORMAL),
            None
        );
        assert_eq!(
            classify_macos_memory_pressure_flags(DISPATCH_MEMORYPRESSURE_WARN),
            Some(MemoryPressureLevel::Moderate)
        );
        assert_eq!(
            classify_macos_memory_pressure_flags(DISPATCH_MEMORYPRESSURE_CRITICAL),
            Some(MemoryPressureLevel::Critical)
        );
        assert_eq!(
            classify_macos_memory_pressure_flags(
                DISPATCH_MEMORYPRESSURE_WARN | DISPATCH_MEMORYPRESSURE_CRITICAL
            ),
            Some(MemoryPressureLevel::Critical)
        );
        assert_eq!(classify_macos_memory_pressure_flags(0), None);
    }
}
