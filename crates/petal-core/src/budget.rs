//! Target PSS/USS memory budgets and CI regression thresholds.

/// Maximum permitted CI PSS regression ratio (5%). Any regression strictly above this fails CI.
pub const CI_PSS_REGRESSION_MAX_RATIO: f64 = 0.05;

/// Target idle startup USS ceiling in bytes (64.0 MiB decimal MB = 64,000,000 bytes; tracked in MB).
pub const IDLE_STARTUP_USS_TARGET_MB: f64 = 64.0;

/// Chrome UI minimum USS target in bytes (2 MB).
pub const CHROME_UI_USS_MIN_BYTES: usize = 2 * 1024 * 1024;

/// Chrome UI maximum USS target in bytes (6 MB).
pub const CHROME_UI_USS_MAX_BYTES: usize = 6 * 1024 * 1024;

/// Canonical CPU-rendered top chrome strip width in pixels.
pub const CHROME_STRIP_WIDTH_PX: u32 = 1920;

/// Canonical CPU-rendered top chrome strip height in pixels.
pub const CHROME_STRIP_HEIGHT_PX: u32 = 72;

/// Backing framebuffer size for a 1920x72 RGBA8/BGRA8 strip (~540 KiB = 552,960 bytes).
pub const CHROME_STRIP_BYTES: usize =
    (CHROME_STRIP_WIDTH_PX as usize) * (CHROME_STRIP_HEIGHT_PX as usize) * 4;

/// Minimum allowed HTTP `MemoryCache` cap (8 MiB).
pub const HTTP_MEMORY_CACHE_MIN_BYTES: usize = 8 * 1024 * 1024;

/// Default HTTP `MemoryCache` cap (8 MiB).
pub const HTTP_MEMORY_CACHE_DEFAULT_BYTES: usize = 8 * 1024 * 1024;

/// Maximum allowed HTTP `MemoryCache` cap (16 MiB).
pub const HTTP_MEMORY_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Benchmark scenario for system-wide PSS budget enforcement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PssScenario {
    /// Idle startup: 0 renderers, 0 network requests, native Home surface.
    IdleStartup,
    /// Single active web tab.
    OneActiveTab,
    /// Ten mixed web tabs with lifecycle management.
    TenMixedTabs,
    /// Thirty mixed web tabs with aggressive discarding/freezing.
    ThirtyMixedTabs,
}

/// Immutable memory budget contract for a [`PssScenario`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemoryBudget {
    /// Benchmark scenario identifier.
    pub scenario: PssScenario,
    /// Target Proportional Set Size (PSS) in megabytes.
    pub target_pss_mb: f64,
    /// Optional Unique Set Size (USS) target in megabytes.
    pub target_uss_mb: Option<f64>,
    /// Maximum allowed renderer processes (if strictly bounded).
    pub max_renderers: Option<u32>,
    /// Maximum allowed outbound network requests (if strictly bounded).
    pub max_network_requests: Option<u32>,
}

impl MemoryBudget {
    /// Returns the hard CI failure ceiling (`target_pss_mb * 1.05`).
    pub fn ci_max_pss_mb(self) -> f64 {
        self.target_pss_mb * (1.0 + CI_PSS_REGRESSION_MAX_RATIO)
    }

    /// Evaluates whether an observed PSS measurement passes the 5% CI regression gate.
    pub fn passes_ci_pss(self, observed_pss_mb: f64) -> bool {
        observed_pss_mb <= self.ci_max_pss_mb()
    }
}

/// Non-negotiable PSS targets encoded in `AGENTS.md`.
pub const PSS_TARGETS: [MemoryBudget; 4] = [
    MemoryBudget {
        scenario: PssScenario::IdleStartup,
        target_pss_mb: 116.0,
        target_uss_mb: Some(IDLE_STARTUP_USS_TARGET_MB),
        max_renderers: Some(0),
        max_network_requests: Some(0),
    },
    MemoryBudget {
        scenario: PssScenario::OneActiveTab,
        target_pss_mb: 192.0,
        target_uss_mb: None,
        max_renderers: None,
        max_network_requests: None,
    },
    MemoryBudget {
        scenario: PssScenario::TenMixedTabs,
        target_pss_mb: 427.0,
        target_uss_mb: None,
        max_renderers: None,
        max_network_requests: None,
    },
    MemoryBudget {
        scenario: PssScenario::ThirtyMixedTabs,
        target_pss_mb: 437.0,
        target_uss_mb: None,
        max_renderers: None,
        max_network_requests: None,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_strip_is_540_kib() {
        assert_eq!(CHROME_STRIP_BYTES, 552_960);
        assert_eq!(CHROME_STRIP_BYTES / 1024, 540);
    }

    #[test]
    fn idle_startup_enforces_zero_renderers_and_network() {
        let idle = PSS_TARGETS[0];
        assert_eq!(idle.scenario, PssScenario::IdleStartup);
        assert!((idle.target_pss_mb - 116.0).abs() < f64::EPSILON);
        assert_eq!(idle.target_uss_mb, Some(64.0));
        assert_eq!(idle.max_renderers, Some(0));
        assert_eq!(idle.max_network_requests, Some(0));
        assert!(idle.passes_ci_pss(121.8));
        assert!(!idle.passes_ci_pss(121.81));
    }
}
