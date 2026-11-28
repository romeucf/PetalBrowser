//! Windows 11 physical memory (`PROCESS_MEMORY_COUNTERS_EX2`) and UMA GPU collector
//! (owned by `@metrics-win`).

use std::mem::size_of;

use crate::{GpuUmaSnapshot, MetricsError, ProcessKind, ProcessMemorySnapshot, TreeMemorySummary};

const UMA_DEDICATED_VRAM_THRESHOLD_BYTES: u64 = 512 * 1024 * 1024;

/// Rust `#[repr(C)]` mirror of Microsoft `psapi.h` `PROCESS_MEMORY_COUNTERS_EX2`.
///
/// On 64-bit Windows (`x86_64` / `aarch64`), this struct is 96 bytes and 8-byte aligned.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProcessMemoryCountersEx2 {
    /// Size of the structure, in bytes.
    pub cb: u32,
    /// Number of page faults.
    pub page_fault_count: u32,
    /// Peak working set size, in bytes.
    pub peak_working_set_size: usize,
    /// Current working set size, in bytes.
    pub working_set_size: usize,
    /// Peak paged pool usage, in bytes.
    pub quota_peak_paged_pool_usage: usize,
    /// Current paged pool usage, in bytes.
    pub quota_paged_pool_usage: usize,
    /// Peak nonpaged pool usage, in bytes.
    pub quota_peak_non_paged_pool_usage: usize,
    /// Current nonpaged pool usage, in bytes.
    pub quota_non_paged_pool_usage: usize,
    /// Commit charge value in bytes for this process.
    pub pagefile_usage: usize,
    /// Peak value in bytes of the commit charge during the lifetime of this process.
    pub peak_pagefile_usage: usize,
    /// Same as `pagefile_usage` (private committed virtual memory, in bytes).
    pub private_usage: usize,
    /// Current private working set size, in bytes (Windows 11 `PrivateWorkingSetSize`).
    pub private_working_set_size: usize,
    /// Current shared commit usage, in bytes.
    pub shared_commit_usage: u64,
}

/// Converts a raw [`ProcessMemoryCountersEx2`] struct into a [`ProcessMemorySnapshot`].
pub fn snapshot_from_win32_ex2(
    pid: u32,
    parent_pid: Option<u32>,
    kind: ProcessKind,
    label: impl Into<String>,
    counters: &ProcessMemoryCountersEx2,
    gpu_uma: GpuUmaSnapshot,
) -> ProcessMemorySnapshot {
    let private_working_set_bytes = usize_to_u64(counters.private_working_set_size);
    let working_set_bytes = usize_to_u64(counters.working_set_size);
    let private_commit_bytes = usize_to_u64(counters.private_usage);
    let shared_bytes = working_set_bytes.saturating_sub(private_working_set_bytes);

    ProcessMemorySnapshot {
        pid,
        parent_pid,
        kind,
        label: label.into(),
        private_working_set_bytes,
        working_set_bytes,
        pss_bytes: private_working_set_bytes,
        uss_bytes: private_working_set_bytes,
        private_commit_bytes,
        shared_bytes,
        gpu_uma,
        cpu_percent_tenths: 0,
        sampled_at_ms: 0,
        collector: "win32-ex2",
    }
}

/// Builds a [`GpuUmaSnapshot`] from Windows UMA GPU adapter counter values.
pub fn build_win32_uma_snapshot(
    pid: u32,
    dedicated_vram_bytes: u64,
    shared_system_bytes: u64,
    shared_usage_bytes: u64,
    purgeable_bytes: u64,
) -> GpuUmaSnapshot {
    let is_unified_memory =
        dedicated_vram_bytes <= UMA_DEDICATED_VRAM_THRESHOLD_BYTES && shared_system_bytes > 0;

    GpuUmaSnapshot {
        pid,
        backend: "win32-uma-counters",
        is_unified_memory,
        gpu_dedicated_bytes: dedicated_vram_bytes,
        gpu_shared_uma_bytes: shared_usage_bytes,
        gpu_purgeable_bytes: purgeable_bytes,
    }
}

fn usize_to_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

fn struct_size_u32<T>() -> u32 {
    u32::try_from(size_of::<T>()).unwrap_or(u32::MAX)
}

#[cfg(target_os = "windows")]
mod platform {
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::sync::OnceLock;
    use std::time::Instant;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
    };

    use super::{ProcessMemoryCountersEx2, snapshot_from_win32_ex2, struct_size_u32, usize_to_u64};
    use crate::{
        GpuUmaSnapshot, MetricsError, ProcessKind, ProcessMemorySnapshot, TreeMemorySummary,
    };

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                close_handle_raw(self.0);
            }
        }
    }

    #[allow(unsafe_code)]
    fn close_handle_raw(handle: HANDLE) {
        // SAFETY: `handle` is a valid, non-null, non-invalid owned Win32 handle.
        unsafe {
            CloseHandle(handle);
        }
    }

    #[allow(unsafe_code)]
    fn last_error_i32() -> i32 {
        // SAFETY: `GetLastError` reads the calling thread's last-error code with no preconditions.
        let code = unsafe { GetLastError() };
        i32::try_from(code).unwrap_or(i32::MAX)
    }

    #[allow(unsafe_code)]
    fn current_process_pseudo_handle() -> HANDLE {
        // SAFETY: `GetCurrentProcess` returns a pseudo-handle that must never be closed.
        unsafe { GetCurrentProcess() }
    }

    #[allow(unsafe_code)]
    fn open_process_raw(desired_access: u32, pid: u32) -> HANDLE {
        // SAFETY: `OpenProcess` is a standard Win32 call taking scalar access flags and PID.
        unsafe { OpenProcess(desired_access, 0, pid) }
    }

    #[allow(unsafe_code)]
    fn query_memory_ex2(handle: HANDLE, counters: &mut ProcessMemoryCountersEx2) -> bool {
        let cb = struct_size_u32::<ProcessMemoryCountersEx2>();
        counters.cb = cb;
        let ptr = std::ptr::from_mut(counters).cast::<PROCESS_MEMORY_COUNTERS>();
        // SAFETY: `handle` is a valid process handle and `counters` is a valid mutable
        // `ProcessMemoryCountersEx2` buffer whose `cb` matches its exact byte size.
        unsafe { K32GetProcessMemoryInfo(handle, ptr, cb) != 0 }
    }

    #[allow(unsafe_code)]
    fn query_memory_ex(handle: HANDLE, counters: &mut PROCESS_MEMORY_COUNTERS_EX) -> bool {
        let cb = struct_size_u32::<PROCESS_MEMORY_COUNTERS_EX>();
        counters.cb = cb;
        let ptr = std::ptr::from_mut(counters).cast::<PROCESS_MEMORY_COUNTERS>();
        // SAFETY: `handle` is a valid process handle and `counters` is a valid mutable
        // `PROCESS_MEMORY_COUNTERS_EX` buffer whose `cb` matches its exact byte size.
        unsafe { K32GetProcessMemoryInfo(handle, ptr, cb) != 0 }
    }

    #[allow(unsafe_code)]
    fn create_process_snapshot() -> Result<OwnedHandle, MetricsError> {
        // SAFETY: `CreateToolhelp32Snapshot` with `TH32CS_SNAPPROCESS` and `0` takes no pointers.
        let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            return Err(MetricsError::OsError {
                api: "CreateToolhelp32Snapshot",
                code: last_error_i32(),
                message: "failed to capture process snapshot".to_owned(),
            });
        }
        Ok(OwnedHandle(raw))
    }

    #[allow(unsafe_code)]
    fn process32_first(snapshot: &OwnedHandle, entry: &mut PROCESSENTRY32W) -> bool {
        // SAFETY: `snapshot.0` is a valid ToolHelp snapshot handle and `entry.dwSize` is initialized.
        unsafe { Process32FirstW(snapshot.0, std::ptr::from_mut(entry)) != 0 }
    }

    #[allow(unsafe_code)]
    fn process32_next(snapshot: &OwnedHandle, entry: &mut PROCESSENTRY32W) -> bool {
        // SAFETY: `snapshot.0` is a valid ToolHelp snapshot handle and `entry.dwSize` is initialized.
        unsafe { Process32NextW(snapshot.0, std::ptr::from_mut(entry)) != 0 }
    }

    fn monotonic_ms() -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        let start = START.get_or_init(Instant::now);
        u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn open_process_least_privilege(pid: u32) -> Result<OwnedHandle, MetricsError> {
        let primary = open_process_raw(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, pid);
        if !primary.is_null() {
            return Ok(OwnedHandle(primary));
        }

        let err = last_error_i32();
        if err == i32::try_from(ERROR_ACCESS_DENIED).unwrap_or(5) {
            let fallback = open_process_raw(PROCESS_QUERY_LIMITED_INFORMATION, pid);
            if !fallback.is_null() {
                return Ok(OwnedHandle(fallback));
            }
            let fallback_err = last_error_i32();
            return Err(map_open_process_error(pid, fallback_err));
        }

        Err(map_open_process_error(pid, err))
    }

    fn map_open_process_error(pid: u32, code: i32) -> MetricsError {
        if code == i32::try_from(ERROR_INVALID_PARAMETER).unwrap_or(87) {
            MetricsError::ProcessNotFound(pid)
        } else if code == i32::try_from(ERROR_ACCESS_DENIED).unwrap_or(5) {
            MetricsError::AccessDenied { pid, code }
        } else {
            MetricsError::OsError {
                api: "OpenProcess",
                code,
                message: format!("failed to open process {pid}"),
            }
        }
    }

    fn sample_handle(
        handle: HANDLE,
        pid: u32,
        parent_pid: Option<u32>,
        kind: ProcessKind,
        label: String,
    ) -> Result<ProcessMemorySnapshot, MetricsError> {
        let mut ex2 = ProcessMemoryCountersEx2::default();
        if query_memory_ex2(handle, &mut ex2) {
            let mut snap = snapshot_from_win32_ex2(
                pid,
                parent_pid,
                kind,
                label,
                &ex2,
                GpuUmaSnapshot {
                    pid,
                    ..GpuUmaSnapshot::default()
                },
            );
            snap.sampled_at_ms = monotonic_ms();
            return Ok(snap);
        }

        let err = last_error_i32();
        if err != i32::try_from(ERROR_INVALID_PARAMETER).unwrap_or(87) {
            if err == i32::try_from(ERROR_ACCESS_DENIED).unwrap_or(5) {
                return Err(MetricsError::AccessDenied { pid, code: err });
            }
            return Err(MetricsError::OsError {
                api: "K32GetProcessMemoryInfo",
                code: err,
                message: format!("failed to query PROCESS_MEMORY_COUNTERS_EX2 for PID {pid}"),
            });
        }

        let mut ex = PROCESS_MEMORY_COUNTERS_EX {
            cb: struct_size_u32::<PROCESS_MEMORY_COUNTERS_EX>(),
            PageFaultCount: 0,
            PeakWorkingSetSize: 0,
            WorkingSetSize: 0,
            QuotaPeakPagedPoolUsage: 0,
            QuotaPagedPoolUsage: 0,
            QuotaPeakNonPagedPoolUsage: 0,
            QuotaNonPagedPoolUsage: 0,
            PagefileUsage: 0,
            PeakPagefileUsage: 0,
            PrivateUsage: 0,
        };
        if !query_memory_ex(handle, &mut ex) {
            let ex_err = last_error_i32();
            if ex_err == i32::try_from(ERROR_ACCESS_DENIED).unwrap_or(5) {
                return Err(MetricsError::AccessDenied { pid, code: ex_err });
            }
            return Err(MetricsError::OsError {
                api: "K32GetProcessMemoryInfo",
                code: ex_err,
                message: format!("failed to query PROCESS_MEMORY_COUNTERS_EX for PID {pid}"),
            });
        }

        let working_set_bytes = usize_to_u64(ex.WorkingSetSize);
        let private_commit_bytes = usize_to_u64(ex.PrivateUsage);
        Ok(ProcessMemorySnapshot {
            pid,
            parent_pid,
            kind,
            label,
            private_working_set_bytes: 0,
            working_set_bytes,
            pss_bytes: 0,
            uss_bytes: 0,
            private_commit_bytes,
            shared_bytes: working_set_bytes,
            gpu_uma: GpuUmaSnapshot {
                pid,
                ..GpuUmaSnapshot::default()
            },
            cpu_percent_tenths: 0,
            sampled_at_ms: monotonic_ms(),
            collector: "win32-ex-fallback",
        })
    }

    pub(super) fn sample_current_process_win32() -> Result<ProcessMemorySnapshot, MetricsError> {
        let pid = std::process::id();
        let handle = current_process_pseudo_handle();
        sample_handle(
            handle,
            pid,
            None,
            ProcessKind::Browser,
            ProcessKind::Browser.label().to_owned(),
        )
    }

    pub(super) fn sample_process_win32(pid: u32) -> Result<ProcessMemorySnapshot, MetricsError> {
        if pid == std::process::id() {
            return sample_current_process_win32();
        }
        let handle = open_process_least_privilege(pid)?;
        sample_handle(
            handle.0,
            pid,
            None,
            ProcessKind::Other,
            ProcessKind::Other.label().to_owned(),
        )
    }

    struct ProcEntry {
        pid: u32,
        parent_pid: u32,
        exe_name: String,
    }

    fn decode_utf16_nul(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    fn enumerate_processes() -> Result<Vec<ProcEntry>, MetricsError> {
        let snapshot = create_process_snapshot()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: struct_size_u32::<PROCESSENTRY32W>(),
            cntUsage: 0,
            th32ProcessID: 0,
            th32DefaultHeapID: 0,
            th32ModuleID: 0,
            cntThreads: 0,
            th32ParentProcessID: 0,
            pcPriClassBase: 0,
            dwFlags: 0,
            szExeFile: [0; 260],
        };

        let mut results = Vec::new();
        if !process32_first(&snapshot, &mut entry) {
            return Ok(results);
        }

        loop {
            results.push(ProcEntry {
                pid: entry.th32ProcessID,
                parent_pid: entry.th32ParentProcessID,
                exe_name: decode_utf16_nul(&entry.szExeFile),
            });
            if !process32_next(&snapshot, &mut entry) {
                break;
            }
        }

        Ok(results)
    }

    pub(super) fn sample_process_tree_win32(
        root_pid: u32,
    ) -> Result<TreeMemorySummary, MetricsError> {
        let entries = enumerate_processes()?;
        let mut by_pid: HashMap<u32, &ProcEntry> = HashMap::with_capacity(entries.len());
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();

        for entry in &entries {
            by_pid.insert(entry.pid, entry);
            if entry.pid != entry.parent_pid {
                children
                    .entry(entry.parent_pid)
                    .or_default()
                    .push(entry.pid);
            }
        }

        if !by_pid.contains_key(&root_pid) {
            return Err(MetricsError::ProcessNotFound(root_pid));
        }

        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        visited.insert(root_pid);
        queue.push_back(root_pid);

        let mut snapshots = Vec::new();
        while let Some(pid) = queue.pop_front() {
            if let Some(kids) = children.get(&pid) {
                for &child_pid in kids {
                    if visited.insert(child_pid) {
                        queue.push_back(child_pid);
                    }
                }
            }

            let entry = by_pid.get(&pid);
            let is_root = pid == root_pid;
            let parent_pid = if is_root {
                entry.map(|e| e.parent_pid).filter(|&p| p != 0)
            } else {
                entry.map(|e| e.parent_pid)
            };
            let kind = if is_root {
                ProcessKind::Browser
            } else {
                ProcessKind::Other
            };
            let label = entry.map_or_else(|| kind.label().to_owned(), |e| e.exe_name.clone());

            let sampled = if pid == std::process::id() {
                sample_handle(
                    current_process_pseudo_handle(),
                    pid,
                    parent_pid,
                    kind,
                    label,
                )
            } else {
                open_process_least_privilege(pid)
                    .and_then(|h| sample_handle(h.0, pid, parent_pid, kind, label))
            };

            match sampled {
                Ok(snap) => snapshots.push(snap),
                Err(err) if is_root => return Err(err),
                Err(_) => {}
            }
        }

        Ok(TreeMemorySummary::from_snapshots(root_pid, snapshots))
    }
}

/// Samples the current process on Windows using `PROCESS_MEMORY_COUNTERS_EX2`.
pub fn sample_current_process_win32() -> Result<ProcessMemorySnapshot, MetricsError> {
    #[cfg(target_os = "windows")]
    {
        platform::sample_current_process_win32()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err(MetricsError::UnsupportedPlatform("windows"))
    }
}

/// Samples a target PID on Windows using `PROCESS_MEMORY_COUNTERS_EX2`.
pub fn sample_process_win32(pid: u32) -> Result<ProcessMemorySnapshot, MetricsError> {
    #[cfg(target_os = "windows")]
    {
        platform::sample_process_win32(pid)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = pid;
        Err(MetricsError::UnsupportedPlatform("windows"))
    }
}

/// Samples the process tree rooted at `root_pid` on Windows.
pub fn sample_process_tree_win32(root_pid: u32) -> Result<TreeMemorySummary, MetricsError> {
    #[cfg(target_os = "windows")]
    {
        platform::sample_process_tree_win32(root_pid)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = root_pid;
        Err(MetricsError::UnsupportedPlatform("windows"))
    }
}

#[cfg(test)]
mod tests {
    use std::mem::{align_of, offset_of, size_of};

    use super::*;

    #[test]
    fn process_memory_counters_ex2_abi_layout() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(size_of::<ProcessMemoryCountersEx2>(), 96);
            assert_eq!(align_of::<ProcessMemoryCountersEx2>(), 8);
            assert_eq!(offset_of!(ProcessMemoryCountersEx2, cb), 0);
            assert_eq!(offset_of!(ProcessMemoryCountersEx2, page_fault_count), 4);
            assert_eq!(
                offset_of!(ProcessMemoryCountersEx2, peak_working_set_size),
                8
            );
            assert_eq!(offset_of!(ProcessMemoryCountersEx2, working_set_size), 16);
            assert_eq!(offset_of!(ProcessMemoryCountersEx2, private_usage), 72);
            assert_eq!(
                offset_of!(ProcessMemoryCountersEx2, private_working_set_size),
                80
            );
            assert_eq!(
                offset_of!(ProcessMemoryCountersEx2, shared_commit_usage),
                88
            );
        }
    }

    #[test]
    fn snapshot_from_win32_ex2_maps_fields_correctly() {
        let counters = ProcessMemoryCountersEx2 {
            cb: struct_size_u32::<ProcessMemoryCountersEx2>(),
            page_fault_count: 120,
            peak_working_set_size: 48 * 1024 * 1024,
            working_set_size: 40 * 1024 * 1024,
            quota_peak_paged_pool_usage: 0,
            quota_paged_pool_usage: 0,
            quota_peak_non_paged_pool_usage: 0,
            quota_non_paged_pool_usage: 0,
            pagefile_usage: 24 * 1024 * 1024,
            peak_pagefile_usage: 28 * 1024 * 1024,
            private_usage: 24 * 1024 * 1024,
            private_working_set_size: 22 * 1024 * 1024,
            shared_commit_usage: 4 * 1024 * 1024,
        };
        let gpu = build_win32_uma_snapshot(
            4242,
            128 * 1024 * 1024,
            8 * 1024 * 1024 * 1024,
            6 * 1024 * 1024,
            1024 * 1024,
        );
        let snap = snapshot_from_win32_ex2(
            4242,
            Some(100),
            ProcessKind::Browser,
            "petal.exe",
            &counters,
            gpu,
        );

        assert_eq!(snap.pid, 4242);
        assert_eq!(snap.parent_pid, Some(100));
        assert_eq!(snap.kind, ProcessKind::Browser);
        assert_eq!(snap.label, "petal.exe");
        assert_eq!(snap.collector, "win32-ex2");
        assert_eq!(snap.private_working_set_bytes, 22 * 1024 * 1024);
        assert_eq!(snap.working_set_bytes, 40 * 1024 * 1024);
        assert_eq!(snap.uss_bytes, 22 * 1024 * 1024);
        assert_eq!(snap.pss_bytes, 22 * 1024 * 1024);
        assert_eq!(snap.private_commit_bytes, 24 * 1024 * 1024);
        assert_eq!(snap.shared_bytes, 18 * 1024 * 1024);
        assert!(snap.gpu_uma.is_unified_memory);
    }

    #[test]
    fn build_win32_uma_snapshot_detects_uma_and_discrete() {
        let uma = build_win32_uma_snapshot(
            10,
            512 * 1024 * 1024,
            4 * 1024 * 1024 * 1024,
            12 * 1024 * 1024,
            2 * 1024 * 1024,
        );
        assert_eq!(uma.pid, 10);
        assert_eq!(uma.backend, "win32-uma-counters");
        assert!(uma.is_unified_memory);
        assert_eq!(uma.gpu_dedicated_bytes, 512 * 1024 * 1024);
        assert_eq!(uma.gpu_shared_uma_bytes, 12 * 1024 * 1024);
        assert_eq!(uma.gpu_purgeable_bytes, 2 * 1024 * 1024);

        let discrete = build_win32_uma_snapshot(
            11,
            8 * 1024 * 1024 * 1024,
            16 * 1024 * 1024 * 1024,
            1024 * 1024,
            0,
        );
        assert!(!discrete.is_unified_memory);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn live_sample_current_process_and_tree_win32() {
        let current = sample_current_process_win32().expect("current process sample");
        assert_eq!(current.pid, std::process::id());
        assert_eq!(current.collector, "win32-ex2");
        assert!(current.private_working_set_bytes > 0);
        assert!(current.working_set_bytes >= current.private_working_set_bytes);

        let tree = sample_process_tree_win32(std::process::id()).expect("process tree sample");
        assert!(tree.process_count >= 1);
        let root = tree
            .processes
            .iter()
            .find(|p| p.pid == std::process::id())
            .expect("root process present in tree");
        assert!(tree.total_private_working_set_bytes >= root.private_working_set_bytes);
        eprintln!(
            "live win32 PrivateWorkingSetSize={} bytes ({:.2} MiB), WorkingSetSize={} bytes, collector={}",
            current.private_working_set_bytes,
            current.private_working_set_mib(),
            current.working_set_bytes,
            current.collector,
        );
    }
}
