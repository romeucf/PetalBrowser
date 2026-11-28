//! Linux `/proc/<pid>/smaps_rollup` and DRM `fdinfo` memory collector.

use std::collections::HashSet;

use crate::{GpuUmaSnapshot, MetricsError, ProcessKind, ProcessMemorySnapshot, TreeMemorySummary};

const KIB_BYTES: u64 = 1024;
const MIB_BYTES: u64 = 1024 * 1024;
const GIB_BYTES: u64 = 1024 * 1024 * 1024;

/// Parsed physical memory counters from `/proc/<pid>/smaps_rollup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SmapsRollupMetrics {
    /// Total resident set size (`Rss:`).
    pub rss_bytes: u64,
    /// Proportional set size (`Pss:`).
    pub pss_bytes: u64,
    /// Anonymous proportional set size (`Pss_Anon:`).
    pub pss_anon_bytes: u64,
    /// File-backed proportional set size (`Pss_File:`).
    pub pss_file_bytes: u64,
    /// Shared-memory proportional set size (`Pss_Shmem:`).
    pub pss_shmem_bytes: u64,
    /// Clean shared resident memory (`Shared_Clean:`).
    pub shared_clean_bytes: u64,
    /// Dirty shared resident memory (`Shared_Dirty:`).
    pub shared_dirty_bytes: u64,
    /// Clean private resident memory (`Private_Clean:`).
    pub private_clean_bytes: u64,
    /// Dirty private resident memory (`Private_Dirty:`).
    pub private_dirty_bytes: u64,
    /// Swapped-out private memory (`Swap:`).
    pub swap_bytes: u64,
    /// Proportional swap usage (`SwapPss:`).
    pub swap_pss_bytes: u64,
}

impl SmapsRollupMetrics {
    /// Returns the Unique Set Size (`Private_Clean + Private_Dirty`) in bytes.
    #[must_use]
    pub const fn uss_bytes(&self) -> u64 {
        self.private_clean_bytes
            .saturating_add(self.private_dirty_bytes)
    }
}

/// Parsed DRM client memory counters from `/proc/<pid>/fdinfo/<fd>`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DrmFdinfoMetrics {
    /// DRM kernel driver name (e.g., `"i915"`, `"xe"`, `"amdgpu"`).
    pub driver: String,
    /// DRM client identifier (`drm-client-id:`), used to deduplicate shared file descriptors.
    pub client_id: Option<u64>,
    /// Resident GPU/UMA memory in bytes.
    pub resident_memory_bytes: u64,
    /// Total allocated GPU memory in bytes.
    pub total_memory_bytes: u64,
    /// Shared GPU memory in bytes.
    pub shared_memory_bytes: u64,
    /// Purgeable GPU memory in bytes.
    pub purgeable_memory_bytes: u64,
    /// `true` when the DRM driver operates on Unified Memory Architecture (APU/integrated GPU).
    pub is_unified_memory: bool,
}

/// Parses a `/proc/<pid>/smaps_rollup` text payload into [`SmapsRollupMetrics`].
///
/// # Errors
///
/// Returns [`MetricsError::ParseError`] if `content` is empty, if either `Rss:` or `Pss:` is
/// missing, or if any recognized field has a malformed numeric value or unit.
pub fn parse_smaps_rollup(content: &str) -> Result<SmapsRollupMetrics, MetricsError> {
    if content.trim().is_empty() {
        return Err(MetricsError::ParseError(
            "empty smaps_rollup content".to_owned(),
        ));
    }

    let mut metrics = SmapsRollupMetrics::default();
    let mut has_resident_set = false;
    let mut has_proportional_set = false;

    for raw_line in content.lines() {
        let Some((key, rest)) = raw_line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = rest.trim();

        match key {
            "Rss" => {
                metrics.rss_bytes = parse_size_bytes(val, KIB_BYTES)?;
                has_resident_set = true;
            }
            "Pss" => {
                metrics.pss_bytes = parse_size_bytes(val, KIB_BYTES)?;
                has_proportional_set = true;
            }
            "Pss_Anon" => metrics.pss_anon_bytes = parse_size_bytes(val, KIB_BYTES)?,
            "Pss_File" => metrics.pss_file_bytes = parse_size_bytes(val, KIB_BYTES)?,
            "Pss_Shmem" => metrics.pss_shmem_bytes = parse_size_bytes(val, KIB_BYTES)?,
            "Shared_Clean" => metrics.shared_clean_bytes = parse_size_bytes(val, KIB_BYTES)?,
            "Shared_Dirty" => metrics.shared_dirty_bytes = parse_size_bytes(val, KIB_BYTES)?,
            "Private_Clean" => metrics.private_clean_bytes = parse_size_bytes(val, KIB_BYTES)?,
            "Private_Dirty" => metrics.private_dirty_bytes = parse_size_bytes(val, KIB_BYTES)?,
            "Swap" => metrics.swap_bytes = parse_size_bytes(val, KIB_BYTES)?,
            "SwapPss" => metrics.swap_pss_bytes = parse_size_bytes(val, KIB_BYTES)?,
            _ => {}
        }
    }

    if !has_resident_set || !has_proportional_set {
        return Err(MetricsError::ParseError(
            "smaps_rollup missing required Rss or Pss field".to_owned(),
        ));
    }

    Ok(metrics)
}

/// Parses a `/proc/<pid>/fdinfo/<fd>` text payload into [`DrmFdinfoMetrics`].
///
/// Supports Intel (`i915`, `xe`), AMD APU (`amdgpu`), and generic DRM `fdinfo` keys with
/// `B`, `kB`, `KiB`, `MiB`, and `GiB` suffixes.
///
/// # Errors
///
/// Returns [`MetricsError::ParseError`] if `content` is empty, lacks a valid `drm-driver:` line,
/// or contains a malformed integer/size value.
pub fn parse_drm_fdinfo(content: &str) -> Result<DrmFdinfoMetrics, MetricsError> {
    if content.trim().is_empty() {
        return Err(MetricsError::ParseError(
            "empty drm fdinfo content".to_owned(),
        ));
    }

    let mut metrics = DrmFdinfoMetrics::default();
    let mut saw_driver = false;

    for raw_line in content.lines() {
        let Some((key, rest)) = raw_line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = rest.trim();

        match key {
            "drm-driver" => {
                if val.is_empty() {
                    return Err(MetricsError::ParseError(
                        "empty drm-driver value".to_owned(),
                    ));
                }
                val.clone_into(&mut metrics.driver);
                metrics.is_unified_memory = matches!(val, "i915" | "xe" | "amdgpu");
                saw_driver = true;
            }
            "drm-client-id" => {
                let id = val.parse::<u64>().map_err(|err| {
                    MetricsError::ParseError(format!("invalid drm-client-id '{val}': {err}"))
                })?;
                metrics.client_id = Some(id);
            }
            "drm-memory-system"
            | "drm-resident-system"
            | "drm-resident-memory"
            | "drm-memory-gtt"
            | "drm-resident-gtt" => {
                let bytes = parse_size_bytes(val, 1)?;
                metrics.resident_memory_bytes = metrics.resident_memory_bytes.saturating_add(bytes);
            }
            "drm-total-memory" => {
                let bytes = parse_size_bytes(val, 1)?;
                metrics.total_memory_bytes = metrics.total_memory_bytes.saturating_add(bytes);
            }
            "drm-shared-memory" => {
                let bytes = parse_size_bytes(val, 1)?;
                metrics.shared_memory_bytes = metrics.shared_memory_bytes.saturating_add(bytes);
            }
            "drm-purgeable-memory" => {
                let bytes = parse_size_bytes(val, 1)?;
                metrics.purgeable_memory_bytes =
                    metrics.purgeable_memory_bytes.saturating_add(bytes);
            }
            _ => {}
        }
    }

    if !saw_driver {
        return Err(MetricsError::ParseError(
            "fdinfo missing drm-driver field".to_owned(),
        ));
    }

    Ok(metrics)
}

/// Aggregates parsed DRM `fdinfo` entries for `pid` into a [`GpuUmaSnapshot`], deduplicating
/// by `(driver, client_id)` so duplicate file descriptors for the same DRM client are never
/// double-counted.
#[must_use]
pub fn aggregate_drm_fdinfo(pid: u32, entries: &[DrmFdinfoMetrics]) -> GpuUmaSnapshot {
    let mut seen_clients: HashSet<(&str, u64)> = HashSet::new();
    let mut shared_uma_bytes: u64 = 0;
    let mut purgeable_bytes: u64 = 0;
    let mut is_unified = false;

    for entry in entries {
        if let Some(client_id) = entry.client_id
            && !seen_clients.insert((entry.driver.as_str(), client_id))
        {
            continue;
        }
        if entry.is_unified_memory {
            is_unified = true;
        }
        shared_uma_bytes = shared_uma_bytes.saturating_add(entry.resident_memory_bytes);
        purgeable_bytes = purgeable_bytes.saturating_add(entry.purgeable_memory_bytes);
    }

    GpuUmaSnapshot {
        pid,
        backend: "linux-drm-fdinfo",
        is_unified_memory: is_unified,
        gpu_dedicated_bytes: 0,
        gpu_shared_uma_bytes: shared_uma_bytes,
        gpu_purgeable_bytes: purgeable_bytes,
    }
}

/// Builds a [`ProcessMemorySnapshot`] from parsed Linux `smaps_rollup` and DRM `fdinfo` metrics.
#[must_use]
pub fn snapshot_from_linux_metrics(
    pid: u32,
    parent_pid: Option<u32>,
    kind: ProcessKind,
    label: impl Into<String>,
    smaps: &SmapsRollupMetrics,
    gpu_uma: GpuUmaSnapshot,
) -> ProcessMemorySnapshot {
    let uss_bytes = smaps.uss_bytes();
    ProcessMemorySnapshot {
        pid,
        parent_pid,
        kind,
        label: label.into(),
        private_working_set_bytes: uss_bytes,
        working_set_bytes: smaps.rss_bytes,
        pss_bytes: smaps.pss_bytes,
        uss_bytes,
        private_commit_bytes: smaps.private_dirty_bytes.saturating_add(smaps.swap_bytes),
        shared_bytes: smaps
            .shared_clean_bytes
            .saturating_add(smaps.shared_dirty_bytes),
        gpu_uma,
        cpu_percent_tenths: 0,
        sampled_at_ms: 0,
        collector: "linux-smaps-rollup",
    }
}

/// Samples the current process on Linux via `/proc/self/smaps_rollup` and `/proc/self/fdinfo`.
///
/// # Errors
///
/// Returns [`MetricsError::UnsupportedPlatform`] on non-Linux targets, or I/O/parse errors on
/// Linux if `/proc` cannot be read.
pub fn sample_current_process_linux() -> Result<ProcessMemorySnapshot, MetricsError> {
    #[cfg(target_os = "linux")]
    {
        sample_process_linux(std::process::id())
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(MetricsError::UnsupportedPlatform("linux"))
    }
}

/// Samples a target `pid` on Linux via `/proc/<pid>/smaps_rollup` and `/proc/<pid>/fdinfo`.
///
/// # Errors
///
/// Returns [`MetricsError::UnsupportedPlatform`] on non-Linux targets, or
/// [`MetricsError::ProcessNotFound`] / [`MetricsError::AccessDenied`] /
/// [`MetricsError::ParseError`] on Linux.
pub fn sample_process_linux(pid: u32) -> Result<ProcessMemorySnapshot, MetricsError> {
    #[cfg(target_os = "linux")]
    {
        linux_proc::sample_pid(pid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        Err(MetricsError::UnsupportedPlatform("linux"))
    }
}

/// Samples the process tree rooted at `root_pid` on Linux.
///
/// # Errors
///
/// Returns [`MetricsError::UnsupportedPlatform`] on non-Linux targets, or an error if `root_pid`
/// cannot be sampled on Linux.
pub fn sample_process_tree_linux(root_pid: u32) -> Result<TreeMemorySummary, MetricsError> {
    #[cfg(target_os = "linux")]
    {
        linux_proc::sample_tree(root_pid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = root_pid;
        Err(MetricsError::UnsupportedPlatform("linux"))
    }
}

fn parse_size_bytes(raw: &str, default_scale: u64) -> Result<u64, MetricsError> {
    let mut parts = raw.split_whitespace();
    let num_str = parts
        .next()
        .ok_or_else(|| MetricsError::ParseError(format!("missing numeric value in '{raw}'")))?;
    let value = num_str
        .parse::<u64>()
        .map_err(|err| MetricsError::ParseError(format!("invalid integer '{num_str}': {err}")))?;

    let scale = match parts.next() {
        None => default_scale,
        Some("B") => 1,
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

#[cfg(target_os = "linux")]
mod linux_proc {
    use std::collections::{HashMap, VecDeque};
    use std::fs;
    use std::io::ErrorKind;

    use super::{
        DrmFdinfoMetrics, aggregate_drm_fdinfo, parse_drm_fdinfo, parse_smaps_rollup,
        snapshot_from_linux_metrics,
    };
    use crate::{MetricsError, ProcessKind, ProcessMemorySnapshot, TreeMemorySummary};

    pub(super) fn sample_pid(pid: u32) -> Result<ProcessMemorySnapshot, MetricsError> {
        let smaps_path = format!("/proc/{pid}/smaps_rollup");
        let smaps_text = read_proc_file(pid, &smaps_path, "open smaps_rollup")?;
        let smaps = parse_smaps_rollup(&smaps_text)?;

        let (parent_pid, name) = read_status_meta(pid).unwrap_or((None, String::new()));
        let label = if name.is_empty() {
            format!("pid-{pid}")
        } else {
            name
        };

        let drm_entries = read_drm_fdinfos(pid);
        let gpu_uma = aggregate_drm_fdinfo(pid, &drm_entries);

        Ok(snapshot_from_linux_metrics(
            pid,
            parent_pid,
            ProcessKind::Other,
            label,
            &smaps,
            gpu_uma,
        ))
    }

    pub(super) fn sample_tree(root_pid: u32) -> Result<TreeMemorySummary, MetricsError> {
        let mut children_map: HashMap<u32, Vec<u32>> = HashMap::new();
        if let Ok(entries) = fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                let Ok(pid) = name.parse::<u32>() else {
                    continue;
                };
                if let Ok((Some(ppid), _)) = read_status_meta(pid) {
                    children_map.entry(ppid).or_default().push(pid);
                }
            }
        }

        let mut queue = VecDeque::from([root_pid]);
        let mut snapshots = Vec::new();
        while let Some(pid) = queue.pop_front() {
            match sample_pid(pid) {
                Ok(snap) => snapshots.push(snap),
                Err(err) if pid == root_pid => return Err(err),
                Err(_) => continue,
            }
            if let Some(children) = children_map.get(&pid) {
                queue.extend(children.iter().copied());
            }
        }

        Ok(TreeMemorySummary::from_snapshots(root_pid, snapshots))
    }

    fn read_proc_file(pid: u32, path: &str, api: &'static str) -> Result<String, MetricsError> {
        fs::read_to_string(path).map_err(|err| match err.kind() {
            ErrorKind::NotFound => MetricsError::ProcessNotFound(pid),
            ErrorKind::PermissionDenied => MetricsError::AccessDenied {
                pid,
                code: err.raw_os_error().unwrap_or(13),
            },
            _ => MetricsError::OsError {
                api,
                code: err.raw_os_error().unwrap_or(0),
                message: err.to_string(),
            },
        })
    }

    fn read_status_meta(pid: u32) -> Result<(Option<u32>, String), MetricsError> {
        let path = format!("/proc/{pid}/status");
        let text = read_proc_file(pid, &path, "open status")?;
        let mut ppid = None;
        let mut name = String::new();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("PPid:") {
                ppid = rest.trim().parse::<u32>().ok().filter(|&p| p > 0);
            } else if let Some(rest) = line.strip_prefix("Name:") {
                rest.trim().clone_into(&mut name);
            }
        }
        Ok((ppid, name))
    }

    fn read_drm_fdinfos(pid: u32) -> Vec<DrmFdinfoMetrics> {
        let dir_path = format!("/proc/{pid}/fdinfo");
        let Ok(entries) = fs::read_dir(dir_path) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            if let Ok(content) = fs::read_to_string(entry.path())
                && let Ok(parsed) = parse_drm_fdinfo(&content)
            {
                out.push(parsed);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMAPS_FIXTURE: &str = "\
555555554000-7ffffffff000 ---p 00000000 00:00 0                          [rollup]
Rss:               65536 kB
Pss:               32768 kB
Pss_Anon:          20480 kB
Pss_File:          10240 kB
Pss_Shmem:          2048 kB
Shared_Clean:      24576 kB
Shared_Dirty:       8192 kB
Private_Clean:      4096 kB
Private_Dirty:     28672 kB
Swap:               1024 kB
SwapPss:             512 kB
";

    #[test]
    fn parses_smaps_rollup_and_computes_uss() {
        let parsed = parse_smaps_rollup(SMAPS_FIXTURE).expect("valid smaps_rollup fixture");
        assert_eq!(parsed.rss_bytes, 65536 * 1024);
        assert_eq!(parsed.pss_bytes, 32768 * 1024);
        assert_eq!(parsed.pss_anon_bytes, 20480 * 1024);
        assert_eq!(parsed.pss_file_bytes, 10240 * 1024);
        assert_eq!(parsed.pss_shmem_bytes, 2048 * 1024);
        assert_eq!(parsed.shared_clean_bytes, 24576 * 1024);
        assert_eq!(parsed.shared_dirty_bytes, 8192 * 1024);
        assert_eq!(parsed.private_clean_bytes, 4096 * 1024);
        assert_eq!(parsed.private_dirty_bytes, 28672 * 1024);
        assert_eq!(parsed.swap_bytes, 1024 * 1024);
        assert_eq!(parsed.swap_pss_bytes, 512 * 1024);
        assert_eq!(parsed.uss_bytes(), (4096 + 28672) * 1024);
    }

    #[test]
    fn parses_drm_fdinfo_i915_amdgpu_and_xe() {
        let i915 = "\
pos:\t0
drm-driver:\ti915
drm-client-id:\t42
drm-memory-system:\t4096 KiB
drm-purgeable-memory:\t512 KiB
";
        let i915_parsed = parse_drm_fdinfo(i915).expect("valid i915 fdinfo");
        assert_eq!(i915_parsed.driver, "i915");
        assert_eq!(i915_parsed.client_id, Some(42));
        assert_eq!(i915_parsed.resident_memory_bytes, 4096 * 1024);
        assert_eq!(i915_parsed.purgeable_memory_bytes, 512 * 1024);
        assert!(i915_parsed.is_unified_memory);

        let amdgpu = "\
drm-driver:\tamdgpu
drm-client-id:\t7
drm-memory-gtt:\t16 MiB
drm-total-memory:\t32 MiB
drm-shared-memory:\t2048 kB
";
        let amd_parsed = parse_drm_fdinfo(amdgpu).expect("valid amdgpu fdinfo");
        assert_eq!(amd_parsed.driver, "amdgpu");
        assert_eq!(amd_parsed.client_id, Some(7));
        assert_eq!(amd_parsed.resident_memory_bytes, 16 * 1024 * 1024);
        assert_eq!(amd_parsed.total_memory_bytes, 32 * 1024 * 1024);
        assert_eq!(amd_parsed.shared_memory_bytes, 2048 * 1024);
        assert!(amd_parsed.is_unified_memory);

        let xe = "\
drm-driver:\txe
drm-client-id:\t99
drm-resident-system:\t1 GiB
drm-resident-gtt:\t1024 B
";
        let xe_parsed = parse_drm_fdinfo(xe).expect("valid xe fdinfo");
        assert_eq!(xe_parsed.driver, "xe");
        assert_eq!(xe_parsed.client_id, Some(99));
        assert_eq!(xe_parsed.resident_memory_bytes, 1024 * 1024 * 1024 + 1024);
        assert!(xe_parsed.is_unified_memory);
    }

    #[test]
    fn deduplicates_drm_clients_by_driver_and_client_id() {
        let dup_a = parse_drm_fdinfo(
            "drm-driver: i915\ndrm-client-id: 12\ndrm-resident-memory: 8 MiB\ndrm-purgeable-memory: 1 MiB\n",
        )
        .expect("dup_a");
        let dup_b = parse_drm_fdinfo(
            "drm-driver: i915\ndrm-client-id: 12\ndrm-resident-memory: 8 MiB\ndrm-purgeable-memory: 1 MiB\n",
        )
        .expect("dup_b");
        let other =
            parse_drm_fdinfo("drm-driver: amdgpu\ndrm-client-id: 12\ndrm-resident-memory: 4 MiB\n")
                .expect("other driver same id");

        let uma = aggregate_drm_fdinfo(1001, &[dup_a, dup_b, other]);
        assert_eq!(uma.pid, 1001);
        assert_eq!(uma.backend, "linux-drm-fdinfo");
        assert!(uma.is_unified_memory);
        assert_eq!(uma.gpu_dedicated_bytes, 0);
        assert_eq!(uma.gpu_shared_uma_bytes, 12 * 1024 * 1024);
        assert_eq!(uma.gpu_purgeable_bytes, 1024 * 1024);
    }

    #[test]
    fn builds_snapshot_from_linux_metrics() {
        let smaps = parse_smaps_rollup(SMAPS_FIXTURE).expect("smaps");
        let uma = GpuUmaSnapshot {
            pid: 42,
            backend: "linux-drm-fdinfo",
            is_unified_memory: true,
            gpu_dedicated_bytes: 0,
            gpu_shared_uma_bytes: 4 * 1024 * 1024,
            gpu_purgeable_bytes: 0,
        };
        let snap = snapshot_from_linux_metrics(
            42,
            Some(1),
            ProcessKind::Renderer,
            "Tab Renderer",
            &smaps,
            uma,
        );
        assert_eq!(snap.collector, "linux-smaps-rollup");
        assert_eq!(snap.uss_bytes, (4096 + 28672) * 1024);
        assert_eq!(snap.private_working_set_bytes, snap.uss_bytes);
        assert_eq!(snap.working_set_bytes, 65536 * 1024);
        assert_eq!(snap.pss_bytes, 32768 * 1024);
        assert_eq!(snap.private_commit_bytes, (28672 + 1024) * 1024);
        assert_eq!(snap.shared_bytes, (24576 + 8192) * 1024);
    }

    #[test]
    fn rejects_malformed_inputs() {
        assert!(matches!(
            parse_smaps_rollup(""),
            Err(MetricsError::ParseError(_))
        ));
        assert!(matches!(
            parse_smaps_rollup("Rss: 100 kB\n"),
            Err(MetricsError::ParseError(_))
        ));
        assert!(matches!(
            parse_smaps_rollup("Rss: nope kB\nPss: 10 kB\n"),
            Err(MetricsError::ParseError(_))
        ));
        assert!(matches!(
            parse_drm_fdinfo(""),
            Err(MetricsError::ParseError(_))
        ));
        assert!(matches!(
            parse_drm_fdinfo("pos: 0\nflags: 02000002\n"),
            Err(MetricsError::ParseError(_))
        ));
        assert!(matches!(
            parse_drm_fdinfo("drm-driver: i915\ndrm-client-id: abc\n"),
            Err(MetricsError::ParseError(_))
        ));
    }
}
