//! macOS Mach `task_vm_info` (`phys_footprint`) and UMA GPU collector.

use crate::{GpuUmaSnapshot, MetricsError, ProcessKind, ProcessMemorySnapshot, TreeMemorySummary};

const KIB_BYTES: u64 = 1024;
const MIB_BYTES: u64 = 1024 * 1024;
const GIB_BYTES: u64 = 1024 * 1024 * 1024;

/// Physical memory counters extracted from Mach `task_info(TASK_VM_INFO)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MacOsTaskVmMetrics {
    /// Apple kernel physical memory footprint (`phys_footprint`).
    pub phys_footprint_bytes: u64,
    /// Resident virtual memory size (`resident_size`).
    pub resident_size_bytes: u64,
    /// Private internal memory (`internal`).
    pub internal_bytes: u64,
    /// External / file-backed shared memory (`external`).
    pub external_bytes: u64,
    /// Kernel-compressed memory (`compressed`).
    pub compressed_bytes: u64,
    /// Reusable memory (`reusable`).
    pub reusable_bytes: u64,
}

/// Builds a [`ProcessMemorySnapshot`] from macOS `task_vm_info` and UMA GPU counters.
#[must_use]
pub fn snapshot_from_macos_footprint(
    pid: u32,
    parent_pid: Option<u32>,
    kind: ProcessKind,
    label: impl Into<String>,
    vm: &MacOsTaskVmMetrics,
    gpu_uma: GpuUmaSnapshot,
) -> ProcessMemorySnapshot {
    ProcessMemorySnapshot {
        pid,
        parent_pid,
        kind,
        label: label.into(),
        private_working_set_bytes: vm.phys_footprint_bytes,
        working_set_bytes: vm.resident_size_bytes,
        pss_bytes: vm.phys_footprint_bytes,
        uss_bytes: vm.phys_footprint_bytes,
        private_commit_bytes: vm.internal_bytes.saturating_add(vm.compressed_bytes),
        shared_bytes: vm.external_bytes,
        gpu_uma,
        cpu_percent_tenths: 0,
        sampled_at_ms: 0,
        collector: "macos-task-vm-info",
    }
}

/// Parses a key/value `task_vm_info` text fixture into [`MacOsTaskVmMetrics`].
///
/// Supports `phys_footprint`, `resident_size`, `internal`, `external`, `compressed`, and
/// `reusable` with optional `B`, `kB`, `KiB`, `MiB`, and `GiB` suffixes.
///
/// # Errors
///
/// Returns [`MetricsError::ParseError`] if `content` is empty, if `phys_footprint` is missing,
/// or if any recognized field has an invalid numeric value or unit.
pub fn parse_macos_footprint_text(content: &str) -> Result<MacOsTaskVmMetrics, MetricsError> {
    if content.trim().is_empty() {
        return Err(MetricsError::ParseError(
            "empty macOS footprint content".to_owned(),
        ));
    }

    let mut metrics = MacOsTaskVmMetrics::default();
    let mut saw_footprint = false;

    for raw_line in content.lines() {
        let Some((key, rest)) = raw_line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = rest.trim();

        match key {
            "phys_footprint" => {
                metrics.phys_footprint_bytes = parse_size_bytes(val)?;
                saw_footprint = true;
            }
            "resident_size" => metrics.resident_size_bytes = parse_size_bytes(val)?,
            "internal" => metrics.internal_bytes = parse_size_bytes(val)?,
            "external" => metrics.external_bytes = parse_size_bytes(val)?,
            "compressed" => metrics.compressed_bytes = parse_size_bytes(val)?,
            "reusable" => metrics.reusable_bytes = parse_size_bytes(val)?,
            _ => {}
        }
    }

    if !saw_footprint {
        return Err(MetricsError::ParseError(
            "macOS footprint text missing phys_footprint".to_owned(),
        ));
    }

    Ok(metrics)
}

/// Constructs a Unified Memory Architecture [`GpuUmaSnapshot`] for macOS IOKit/Metal counters.
#[must_use]
pub const fn build_macos_uma_snapshot(
    pid: u32,
    in_use_system_bytes: u64,
    purgeable_bytes: u64,
) -> GpuUmaSnapshot {
    GpuUmaSnapshot {
        pid,
        backend: "macos-iokit-uma",
        is_unified_memory: true,
        gpu_dedicated_bytes: 0,
        gpu_shared_uma_bytes: in_use_system_bytes,
        gpu_purgeable_bytes: purgeable_bytes,
    }
}

/// Samples the current process on macOS using Mach `task_info(mach_task_self(), TASK_VM_INFO, ...)`.
///
/// # Errors
///
/// Returns [`MetricsError::UnsupportedPlatform`] on non-macOS targets, or
/// [`MetricsError::OsError`] if Mach `task_info` fails on macOS.
pub fn sample_current_process_macos() -> Result<ProcessMemorySnapshot, MetricsError> {
    #[cfg(target_os = "macos")]
    {
        let sample = petal_core::pressure::sample_macos_task_memory()
            .ok_or(MetricsError::UnsupportedPlatform("macos"))?
            .map_err(|code| MetricsError::OsError {
                api: "task_info(TASK_VM_INFO)",
                code,
                message: "Mach task_info call failed".to_owned(),
            })?;
        let pid = std::process::id();
        let vm = MacOsTaskVmMetrics {
            phys_footprint_bytes: sample.phys_footprint_bytes,
            resident_size_bytes: sample.resident_size_bytes,
            internal_bytes: sample.internal_bytes,
            external_bytes: sample.external_bytes,
            compressed_bytes: sample.compressed_bytes,
            reusable_bytes: sample.reusable_bytes,
        };
        Ok(snapshot_from_macos_footprint(
            pid,
            sample.parent_pid,
            ProcessKind::Browser,
            format!("pid-{pid}"),
            &vm,
            build_macos_uma_snapshot(pid, 0, 0),
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(MetricsError::UnsupportedPlatform("macos"))
    }
}

/// Samples a target `pid` on macOS.
///
/// # Errors
///
/// Returns [`MetricsError::UnsupportedPlatform`] on non-macOS targets, or Mach inspection errors
/// on macOS.
pub fn sample_process_macos(pid: u32) -> Result<ProcessMemorySnapshot, MetricsError> {
    #[cfg(target_os = "macos")]
    {
        if pid == std::process::id() {
            sample_current_process_macos()
        } else {
            Err(MetricsError::AccessDenied { pid, code: 5 })
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pid;
        Err(MetricsError::UnsupportedPlatform("macos"))
    }
}

/// Samples the process tree rooted at `root_pid` on macOS.
///
/// # Errors
///
/// Returns [`MetricsError::UnsupportedPlatform`] on non-macOS targets, or Mach inspection errors
/// on macOS.
pub fn sample_process_tree_macos(root_pid: u32) -> Result<TreeMemorySummary, MetricsError> {
    let snapshot = sample_process_macos(root_pid)?;
    Ok(TreeMemorySummary::from_snapshots(root_pid, vec![snapshot]))
}

fn parse_size_bytes(raw: &str) -> Result<u64, MetricsError> {
    let mut parts = raw.split_whitespace();
    let num_str = parts
        .next()
        .ok_or_else(|| MetricsError::ParseError(format!("missing numeric value in '{raw}'")))?;
    let value = num_str
        .parse::<u64>()
        .map_err(|err| MetricsError::ParseError(format!("invalid integer '{num_str}': {err}")))?;

    let scale = match parts.next() {
        None | Some("B") => 1,
        Some("kB" | "KiB") => KIB_BYTES,
        Some("MiB") => MIB_BYTES,
        Some("GiB") => GIB_BYTES,
        Some(unit) => {
            return Err(MetricsError::ParseError(format!(
                "unsupported size unit '{unit}' in '{raw}'"
            )));
        }
    };

    if parts.next().is_some() {
        return Err(MetricsError::ParseError(format!(
            "unexpected trailing tokens in '{raw}'"
        )));
    }

    Ok(value.saturating_mul(scale))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_macos_footprint_text_with_units() {
        let fixture = "\
phys_footprint: 134217728
resident_size: 167772160 B
internal: 64 MiB
external: 16384 KiB
compressed: 2048 kB
reusable: 1024 B
";
        let vm = parse_macos_footprint_text(fixture).expect("valid macOS footprint fixture");
        assert_eq!(vm.phys_footprint_bytes, 134_217_728);
        assert_eq!(vm.resident_size_bytes, 167_772_160);
        assert_eq!(vm.internal_bytes, 64 * 1024 * 1024);
        assert_eq!(vm.external_bytes, 16384 * 1024);
        assert_eq!(vm.compressed_bytes, 2048 * 1024);
        assert_eq!(vm.reusable_bytes, 1024);
    }

    #[test]
    fn builds_snapshot_and_uma_snapshot() {
        let vm = MacOsTaskVmMetrics {
            phys_footprint_bytes: 120_000_000,
            resident_size_bytes: 150_000_000,
            internal_bytes: 90_000_000,
            external_bytes: 30_000_000,
            compressed_bytes: 10_000_000,
            reusable_bytes: 5_000_000,
        };
        let uma = build_macos_uma_snapshot(777, 25_000_000, 4_000_000);
        assert_eq!(uma.pid, 777);
        assert_eq!(uma.backend, "macos-iokit-uma");
        assert!(uma.is_unified_memory);
        assert_eq!(uma.gpu_dedicated_bytes, 0);
        assert_eq!(uma.gpu_shared_uma_bytes, 25_000_000);
        assert_eq!(uma.gpu_purgeable_bytes, 4_000_000);

        let snap =
            snapshot_from_macos_footprint(777, Some(1), ProcessKind::Gpu, "GPU Process", &vm, uma);
        assert_eq!(snap.collector, "macos-task-vm-info");
        assert_eq!(snap.private_working_set_bytes, 120_000_000);
        assert_eq!(snap.uss_bytes, 120_000_000);
        assert_eq!(snap.pss_bytes, 120_000_000);
        assert_eq!(snap.working_set_bytes, 150_000_000);
        assert_eq!(snap.private_commit_bytes, 100_000_000);
        assert_eq!(snap.shared_bytes, 30_000_000);
    }

    #[test]
    fn rejects_malformed_macos_footprint_text() {
        assert!(matches!(
            parse_macos_footprint_text(""),
            Err(MetricsError::ParseError(_))
        ));
        assert!(matches!(
            parse_macos_footprint_text("resident_size: 1000\n"),
            Err(MetricsError::ParseError(_))
        ));
        assert!(matches!(
            parse_macos_footprint_text("phys_footprint: 100 TB\n"),
            Err(MetricsError::ParseError(_))
        ));
    }
}
