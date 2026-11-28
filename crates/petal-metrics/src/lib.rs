//! Exact cross-platform OS physical memory and Unified Memory Architecture (UMA) GPU
//! telemetry for Petal Browser.
//!
//! Platform collectors:
//! - **Windows (`win32`)**: `PROCESS_MEMORY_COUNTERS_EX2` (`PrivateWorkingSetSize`,
//!   `WorkingSetSize`, `PrivateUsage`), `ToolHelp` process-tree traversal, and UMA GPU counters.
//! - **Linux (`linux`)**: `/proc/<pid>/smaps_rollup` (`Pss`, `Pss_Anon`, `Private_Dirty`,
//!   `Private_Clean`, `Rss`, `SwapPss`) and `/proc/<pid>/fdinfo/*` DRM `fdinfo` counters.
//! - **macOS (`macos`)**: Mach `task_info(TASK_VM_INFO)` `phys_footprint` and IOKit/Metal UMA
//!   counters.

#![deny(unsafe_code)]

pub mod linux;
pub mod macos;
pub mod win32;

use std::fmt;
use std::fmt::Write as _;

/// Logical browser role of a sampled OS process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ProcessKind {
    /// Main Petal browser control-plane + `//content` browser process (never user-killable).
    Browser,
    /// Blink/V8 web tab renderer process.
    Renderer,
    /// Skia Graphite / video decode GPU process.
    Gpu,
    /// Network service utility process.
    Network,
    /// Auxiliary utility process (audio, storage, etc.).
    Utility,
    /// Extension background service worker process.
    Extension,
    /// Unclassified child or test harness process.
    #[default]
    Other,
}

impl ProcessKind {
    /// Returns a compact human-readable label for Task Manager display and telemetry.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Browser => "Browser",
            Self::Renderer => "Tab Renderer",
            Self::Gpu => "GPU Process",
            Self::Network => "Network Service",
            Self::Utility => "Utility",
            Self::Extension => "Extension",
            Self::Other => "Process",
        }
    }

    /// Returns `true` if a user is allowed to terminate this process from the Task Manager.
    ///
    /// The main [`Self::Browser`] process cannot be terminated from inside the Task Manager.
    pub const fn is_killable(self) -> bool {
        !matches!(self, Self::Browser)
    }
}

/// Errors returned by OS physical-memory and GPU/UMA telemetry collectors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetricsError {
    /// Collector is unsupported on the current target OS.
    UnsupportedPlatform(&'static str),
    /// Target process ID does not exist or has already exited.
    ProcessNotFound(u32),
    /// OS denied permission to inspect the target process.
    AccessDenied {
        /// Target process ID.
        pid: u32,
        /// Raw OS error code (`GetLastError()` or `errno`).
        code: i32,
    },
    /// Native OS API call failed.
    OsError {
        /// OS API or syscall name.
        api: &'static str,
        /// Raw OS error code.
        code: i32,
        /// Diagnostic error detail.
        message: String,
    },
    /// Failed to parse `/proc`, `fdinfo`, or platform counter text.
    ParseError(String),
}

impl fmt::Display for MetricsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform(os) => {
                write!(f, "memory metrics collector unsupported on platform: {os}")
            }
            Self::ProcessNotFound(pid) => write!(f, "process {pid} not found"),
            Self::AccessDenied { pid, code } => {
                write!(
                    f,
                    "access denied reading memory metrics for PID {pid} (code {code})"
                )
            }
            Self::OsError { api, code, message } => {
                write!(f, "{api} failed (code {code}): {message}")
            }
            Self::ParseError(msg) => write!(f, "metrics parse error: {msg}"),
        }
    }
}

impl std::error::Error for MetricsError {}

/// Per-process (or aggregated) Unified Memory Architecture (UMA) & GPU memory telemetry.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GpuUmaSnapshot {
    /// Associated process ID (`0` when aggregated across a process tree).
    pub pid: u32,
    /// Collector backend label (e.g., `"win32-uma-dxgi"`, `"linux-drm-fdinfo"`, `"macos-iokit-uma"`).
    pub backend: &'static str,
    /// `true` when GPU memory shares host physical RAM (APU / integrated GPU / Apple Silicon UMA).
    pub is_unified_memory: bool,
    /// Dedicated discrete VRAM bytes (typically `0` on pure UMA hardware).
    pub gpu_dedicated_bytes: u64,
    /// GPU-resident / shared system RAM bytes drawn from host physical memory.
    pub gpu_shared_uma_bytes: u64,
    /// Purgeable / lazily reclaimable GPU cache bytes.
    pub gpu_purgeable_bytes: u64,
}

impl GpuUmaSnapshot {
    /// Returns the host physical RAM impact of GPU allocations on Unified Memory systems.
    pub const fn physical_ram_impact_bytes(&self) -> u64 {
        self.gpu_shared_uma_bytes
    }
}

/// Exact physical memory and UMA GPU telemetry snapshot for a single OS process.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcessMemorySnapshot {
    /// OS process identifier.
    pub pid: u32,
    /// Parent OS process identifier, when discoverable.
    pub parent_pid: Option<u32>,
    /// Logical browser role of this process.
    pub kind: ProcessKind,
    /// Human-readable label shown in the native Task Manager.
    pub label: String,
    /// Exact private physical working set bytes:
    /// - Windows 11: `PROCESS_MEMORY_COUNTERS_EX2::PrivateWorkingSetSize`
    /// - Linux: `smaps_rollup` `Private_Clean + Private_Dirty` (`USS`)
    /// - macOS: `task_vm_info::phys_footprint`
    pub private_working_set_bytes: u64,
    /// Total resident working set bytes (`WorkingSetSize` / `Rss` / `resident_size`).
    pub working_set_bytes: u64,
    /// Proportional Set Size (`Pss` on Linux; exact `PrivateWorkingSetSize` or `phys_footprint`
    /// floor on Windows/macOS where the kernel bills physical private footprint directly).
    pub pss_bytes: u64,
    /// Unique Set Size (`USS` — memory exclusively owned by this process).
    pub uss_bytes: u64,
    /// Private committed virtual memory bytes (`PrivateUsage` / `Private_Dirty + Swap` / `internal`).
    pub private_commit_bytes: u64,
    /// Shared resident bytes (`WorkingSet - PrivateWorkingSet` / `Shared_Clean + Shared_Dirty`).
    pub shared_bytes: u64,
    /// Per-process UMA / GPU memory counters.
    pub gpu_uma: GpuUmaSnapshot,
    /// CPU utilization in tenths of a percent (`125` = `12.5%`).
    pub cpu_percent_tenths: u32,
    /// Monotonic sample timestamp in milliseconds (`0` for fixture/unit samples).
    pub sampled_at_ms: u64,
    /// Collector tag (e.g., `"win32-ex2"`, `"win32-ex-fallback"`, `"linux-smaps-rollup"`, `"macos-task-vm-info"`).
    pub collector: &'static str,
}

impl ProcessMemorySnapshot {
    /// Returns the effective physical memory charge in bytes (`max(pss_bytes, private_working_set_bytes)`).
    pub const fn effective_physical_bytes(&self) -> u64 {
        if self.pss_bytes >= self.private_working_set_bytes {
            self.pss_bytes
        } else {
            self.private_working_set_bytes
        }
    }

    /// Returns total physical RAM charge including shared UMA GPU allocations.
    pub const fn total_ram_plus_uma_bytes(&self) -> u64 {
        self.effective_physical_bytes()
            .saturating_add(self.gpu_uma.gpu_shared_uma_bytes)
    }

    /// Returns [`Self::private_working_set_bytes`] in MiB using integer-KiB conversion.
    pub fn private_working_set_mib(&self) -> f64 {
        bytes_to_mib(self.private_working_set_bytes)
    }

    /// Returns [`Self::pss_bytes`] in MiB using integer-KiB conversion.
    pub fn pss_mib(&self) -> f64 {
        bytes_to_mib(self.pss_bytes)
    }
}

/// Aggregated physical memory and UMA GPU telemetry across a browser process tree.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TreeMemorySummary {
    /// Root browser process ID.
    pub root_pid: u32,
    /// Total number of sampled processes in the tree.
    pub process_count: usize,
    /// Number of [`ProcessKind::Renderer`] processes in the tree.
    pub renderer_count: u32,
    /// Sum of [`ProcessMemorySnapshot::private_working_set_bytes`] across the tree.
    pub total_private_working_set_bytes: u64,
    /// Sum of [`ProcessMemorySnapshot::working_set_bytes`] across the tree.
    pub total_working_set_bytes: u64,
    /// Sum of [`ProcessMemorySnapshot::pss_bytes`] across the tree.
    pub total_pss_bytes: u64,
    /// Sum of [`ProcessMemorySnapshot::uss_bytes`] across the tree.
    pub total_uss_bytes: u64,
    /// Sum of [`ProcessMemorySnapshot::private_commit_bytes`] across the tree.
    pub total_private_commit_bytes: u64,
    /// Sum of [`GpuUmaSnapshot::gpu_shared_uma_bytes`] across the tree.
    pub total_gpu_uma_bytes: u64,
    /// Sum of [`GpuUmaSnapshot::gpu_dedicated_bytes`] across the tree.
    pub total_gpu_dedicated_bytes: u64,
    /// Individual process snapshots sorted deterministically by PID.
    pub processes: Vec<ProcessMemorySnapshot>,
}

impl TreeMemorySummary {
    /// Aggregates a list of [`ProcessMemorySnapshot`] records into a deterministic
    /// [`TreeMemorySummary`].
    pub fn from_snapshots(root_pid: u32, mut processes: Vec<ProcessMemorySnapshot>) -> Self {
        processes.sort_by_key(|p| p.pid);
        let mut summary = Self {
            root_pid,
            process_count: processes.len(),
            ..Self::default()
        };

        for proc_snap in &processes {
            if proc_snap.kind == ProcessKind::Renderer {
                summary.renderer_count = summary.renderer_count.saturating_add(1);
            }
            summary.total_private_working_set_bytes = summary
                .total_private_working_set_bytes
                .saturating_add(proc_snap.private_working_set_bytes);
            summary.total_working_set_bytes = summary
                .total_working_set_bytes
                .saturating_add(proc_snap.working_set_bytes);
            summary.total_pss_bytes = summary.total_pss_bytes.saturating_add(proc_snap.pss_bytes);
            summary.total_uss_bytes = summary.total_uss_bytes.saturating_add(proc_snap.uss_bytes);
            summary.total_private_commit_bytes = summary
                .total_private_commit_bytes
                .saturating_add(proc_snap.private_commit_bytes);
            summary.total_gpu_uma_bytes = summary
                .total_gpu_uma_bytes
                .saturating_add(proc_snap.gpu_uma.gpu_shared_uma_bytes);
            summary.total_gpu_dedicated_bytes = summary
                .total_gpu_dedicated_bytes
                .saturating_add(proc_snap.gpu_uma.gpu_dedicated_bytes);
        }

        summary.processes = processes;
        summary
    }

    /// Returns total PSS in decimal-compatible MiB (`bytes / (1024 * 1024)`).
    pub fn total_pss_mb(&self) -> f64 {
        bytes_to_mib(self.total_pss_bytes)
    }

    /// Returns total USS in MiB.
    pub fn total_uss_mb(&self) -> f64 {
        bytes_to_mib(self.total_uss_bytes)
    }

    /// Returns total Private Working Set in MiB.
    pub fn total_private_working_set_mb(&self) -> f64 {
        bytes_to_mib(self.total_private_working_set_bytes)
    }

    /// Returns total UMA shared GPU RAM in MiB.
    pub fn total_gpu_uma_mb(&self) -> f64 {
        bytes_to_mib(self.total_gpu_uma_bytes)
    }

    /// Formats a JSON snippet compatible with `scripts/ci/check_ram_regression.py` and
    /// `.agents/skills/audit-memory-budget/scripts/check_memory_budget.py`.
    pub fn to_benchmark_metric_json(
        &self,
        metric_key: &str,
        idle_network_requests: Option<u32>,
        chrome_ui_uss_bytes: Option<u64>,
    ) -> String {
        let mut out = String::with_capacity(256);
        let _ = write!(
            out,
            "{{\"{metric_key}\":{:.2},\"process_count\":{},\"renderer_count\":{},\"total_uss_mb\":{:.2},\"total_private_working_set_mb\":{:.2},\"total_gpu_uma_mb\":{:.2}",
            self.total_pss_mb(),
            self.process_count,
            self.renderer_count,
            self.total_uss_mb(),
            self.total_private_working_set_mb(),
            self.total_gpu_uma_mb(),
        );
        if metric_key == "idle_pss_mb" {
            let _ = write!(
                out,
                ",\"idle_uss_mb\":{:.2},\"idle_renderers\":{}",
                self.total_uss_mb(),
                self.renderer_count
            );
            if let Some(net) = idle_network_requests {
                let _ = write!(out, ",\"idle_network_requests\":{net}");
            }
        }
        if let Some(ui_bytes) = chrome_ui_uss_bytes {
            let _ = write!(out, ",\"chrome_ui_uss_mb\":{:.2}", bytes_to_mib(ui_bytes));
        }
        out.push('}');
        out
    }
}

/// Converts a byte count to MiB using integer KiB precision to avoid lossy `u64 as f64` casts.
pub fn bytes_to_mib(bytes: u64) -> f64 {
    let kib = u32::try_from(bytes / 1024).unwrap_or(u32::MAX);
    f64::from(kib) / 1024.0
}

/// Samples exact physical memory for the current process on the active OS.
pub fn sample_current_process() -> Result<ProcessMemorySnapshot, MetricsError> {
    #[cfg(target_os = "windows")]
    {
        win32::sample_current_process_win32()
    }
    #[cfg(target_os = "linux")]
    {
        linux::sample_current_process_linux()
    }
    #[cfg(target_os = "macos")]
    {
        macos::sample_current_process_macos()
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        Err(MetricsError::UnsupportedPlatform("unknown"))
    }
}

/// Samples exact physical memory for `pid` on the active OS.
pub fn sample_process(pid: u32) -> Result<ProcessMemorySnapshot, MetricsError> {
    #[cfg(target_os = "windows")]
    {
        win32::sample_process_win32(pid)
    }
    #[cfg(target_os = "linux")]
    {
        linux::sample_process_linux(pid)
    }
    #[cfg(target_os = "macos")]
    {
        macos::sample_process_macos(pid)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        Err(MetricsError::UnsupportedPlatform("unknown"))
    }
}

/// Samples the entire process tree rooted at `root_pid` on the active OS.
pub fn sample_process_tree(root_pid: u32) -> Result<TreeMemorySummary, MetricsError> {
    #[cfg(target_os = "windows")]
    {
        win32::sample_process_tree_win32(root_pid)
    }
    #[cfg(target_os = "linux")]
    {
        linux::sample_process_tree_linux(root_pid)
    }
    #[cfg(target_os = "macos")]
    {
        macos::sample_process_tree_macos(root_pid)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = root_pid;
        Err(MetricsError::UnsupportedPlatform("unknown"))
    }
}
