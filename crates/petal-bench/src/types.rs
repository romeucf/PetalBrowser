//! Shared configuration and raw data contract for benchmark workers.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// One of the four constitutional memory scenarios.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkloadId {
    /// Native Home at idle.
    IdleStartup,
    /// One foreground web tab.
    OneActiveTab,
    /// Ten foreground and background web tabs.
    TenMixedTabs,
    /// Thirty foreground and background web tabs.
    ThirtyMixedTabs,
}

impl WorkloadId {
    /// All workloads in budget order.
    pub const ALL: [Self; 4] = [
        Self::IdleStartup,
        Self::OneActiveTab,
        Self::TenMixedTabs,
        Self::ThirtyMixedTabs,
    ];

    /// Stable workload ID used by the CLI, driver and JSON.
    pub const fn id(self) -> &'static str {
        match self {
            Self::IdleStartup => "idle-startup",
            Self::OneActiveTab => "one-active-tab",
            Self::TenMixedTabs => "ten-mixed-tabs",
            Self::ThirtyMixedTabs => "thirty-mixed-tabs",
        }
    }
}

/// Content-blocking condition for a trial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DualMatrixMode {
    /// Content blocking disabled.
    AdblockOff,
    /// Content blocking enabled.
    AdblockOn,
}

impl DualMatrixMode {
    /// Both treatments.
    pub const ALL: [Self; 2] = [Self::AdblockOff, Self::AdblockOn];

    /// Stable treatment ID.
    pub const fn id(self) -> &'static str {
        match self {
            Self::AdblockOff => "adblock-off",
            Self::AdblockOn => "adblock-on",
        }
    }
}

/// Browser family managed by a replay driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BrowserTarget {
    /// Petal Browser.
    Petal,
    /// Google Chrome.
    Chrome,
    /// Microsoft Edge.
    Edge,
    /// Mozilla Firefox.
    Firefox,
    /// Brave Browser.
    Brave,
    /// Safari on macOS.
    Safari,
}

impl BrowserTarget {
    /// Supported browser IDs for driver selection.
    pub const ALL: [Self; 6] = [
        Self::Petal,
        Self::Chrome,
        Self::Edge,
        Self::Firefox,
        Self::Brave,
        Self::Safari,
    ];

    /// Stable browser ID.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Petal => "petal",
            Self::Chrome => "chrome",
            Self::Edge => "edge",
            Self::Firefox => "firefox",
            Self::Brave => "brave",
            Self::Safari => "safari",
        }
    }
}

/// Execution backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BenchmarkMode {
    /// Deterministic synthetic samples for testing the full pipeline.
    Mock,
    /// External browser replay driver with native memory collection.
    Replay,
}

/// Inputs shared by the scheduler, drivers and report generator.
#[derive(Debug, Clone)]
pub struct BenchmarkRunConfig {
    /// Benchmark backend.
    pub mode: BenchmarkMode,
    /// Workloads to schedule.
    pub workloads: Vec<WorkloadId>,
    /// Browsers to schedule.
    pub browsers: Vec<BrowserTarget>,
    /// Selected content-blocking conditions.
    pub matrix_modes: Vec<DualMatrixMode>,
    /// Independent trials per browser, workload and condition.
    pub runs: u32,
    /// Seed used for the randomized trial order and mock measurements.
    pub seed: u64,
    /// Warm-up duration after a real driver is ready, in milliseconds.
    pub warmup_ms: u64,
    /// Samples collected within each trial.
    pub samples_per_run: u32,
    /// Milliseconds between samples in real replay.
    pub sample_interval_ms: u64,
    /// Optional replay driver executable.
    pub replay_driver: Option<PathBuf>,
    /// Literal arguments passed to the replay driver.
    pub replay_args: Vec<String>,
    /// Timeout per replay driver message in seconds.
    pub timeout_secs: u64,
}

/// Stable identity for one independently executed trial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RunCase {
    /// Scenario under observation.
    pub workload: WorkloadId,
    /// Browser under observation.
    pub browser: BrowserTarget,
    /// Content-blocking condition.
    pub matrix: DualMatrixMode,
    /// One-based trial index in this cell.
    pub run: u32,
}

/// Raw measurement from one sampling instant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySample {
    /// Milliseconds since sampling began in this trial.
    pub elapsed_ms: u64,
    /// Process-tree PSS or a platform-labelled physical footprint proxy.
    pub pss_bytes: u64,
    /// Process-tree unique physical bytes.
    pub uss_bytes: u64,
    /// Process-tree private working set bytes.
    pub private_working_set_bytes: u64,
    /// Process-tree resident working set bytes.
    pub working_set_bytes: u64,
    /// Shared UMA GPU bytes, recorded separately.
    pub gpu_uma_bytes: u64,
    /// Number of sampled processes.
    pub process_count: u32,
    /// Number of sampled renderer processes.
    pub renderer_count: u32,
    /// Browser-wide cumulative outbound request count, if measured.
    pub network_requests: Option<u32>,
    /// Isolated chrome UI USS, if measured.
    pub chrome_ui_uss_bytes: Option<u64>,
    /// Collector identity, including the platform's measurement semantics.
    pub collector: String,
}

/// All samples collected in one trial.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleSeries {
    /// Trial identity.
    pub case: RunCase,
    /// Samples in collection order.
    pub samples: Vec<MemorySample>,
}

impl fmt::Display for WorkloadId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.id())
    }
}

impl fmt::Display for BrowserTarget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.id())
    }
}

impl fmt::Display for DualMatrixMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.id())
    }
}
