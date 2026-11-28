//! Cross-platform OS virtual-memory reclamation wrappers for Petal Browser.
//!
//! Provides deterministic, unit-testable platform wrappers and live native OS backends:
//! - **Windows** ([`win32`]): `EmptyWorkingSet` (`K32EmptyWorkingSet`) with
//!   `SetProcessWorkingSetSizeEx(-1, -1, 0)` fallback, least-privilege `OpenProcess`,
//!   `ERROR_ACCESS_DENIED` classification, and guaranteed `CloseHandle` cleanup.
//! - **Linux** ([`linux`]): `madvise(MADV_FREE)` with automatic `MADV_DONTNEED` fallback on
//!   `EINVAL` / `ENOSYS`.
//! - **macOS** ([`macos`]): Strict XNU-safe ordering enforcing `madvise(MADV_FREE_REUSABLE)`
//!   before `mprotect(PROT_NONE)` on decommit, and `mprotect(PROT_READ | PROT_WRITE)` before
//!   `madvise(MADV_FREE_REUSE)` on recommit, with explicit sequence verifiers.

pub mod contract;
pub mod linux;
pub mod macos;
pub mod win32;

pub use contract::{
    DEFAULT_PAGE_SIZE_BYTES, MACOS_ARM64_PAGE_SIZE_BYTES, PageRegion, ReclaimError, ReclaimOp,
    ReclaimOutcome, ReclaimStrategy, host_default_page_size,
};
pub use linux::{
    LINUX_EACCES, LINUX_EINVAL, LINUX_ENOSYS, LINUX_EPERM, LINUX_MADV_DONTNEED, LINUX_MADV_FREE,
    LinuxMadviseSyscalls, classify_linux_errno, reclaim_linux_range_with,
    reclaim_linux_region_with,
};
pub use macos::{
    DARWIN_EACCES, DARWIN_EPERM, MACOS_MADV_FREE_REUSABLE, MACOS_MADV_FREE_REUSE, MacOsVmSyscalls,
    POSIX_PROT_NONE, POSIX_PROT_READ, POSIX_PROT_READ_WRITE, POSIX_PROT_WRITE,
    classify_macos_errno, decommit_macos_range_with, decommit_macos_region_with,
    recommit_macos_range_with, recommit_macos_region_with, verify_macos_decommit_ordering,
    verify_macos_recommit_ordering,
};
pub use win32::{
    WIN32_CURRENT_PROCESS_PSEUDO_HANDLE, WIN32_ERROR_ACCESS_DENIED, WIN32_ERROR_INVALID_HANDLE,
    WIN32_ERROR_INVALID_PARAMETER, WIN32_ERROR_PRIVILEGE_NOT_HELD, WIN32_PROCESS_QUERY_INFORMATION,
    WIN32_PROCESS_SET_QUOTA, WIN32_RECLAIM_ACCESS_MASK, Win32ReclaimSyscalls, classify_win32_error,
    trim_current_process_working_set_with, trim_process_working_set_with,
    validate_win32_target_pid,
};

/// Reclaims working-set memory for the current process on platforms that expose whole-process
/// working-set trimming (Windows `EmptyWorkingSet`).
///
/// Requires a host backend with working-set trimming support.
pub fn reclaim_current_process_working_set() -> Result<ReclaimOutcome, ReclaimError> {
    trim_current_process_working_set()
}

/// Trim the current process working set through the installed host.
pub fn trim_current_process_working_set() -> Result<ReclaimOutcome, ReclaimError> {
    trim_working_set(None)
}

/// Trim a specified process working set through the installed host.
pub fn trim_process_working_set(pid: u32) -> Result<ReclaimOutcome, ReclaimError> {
    trim_working_set(Some(pid))
}

fn trim_working_set(pid: Option<u32>) -> Result<ReclaimOutcome, ReclaimError> {
    let trim = crate::pressure::host_memory_backend()
        .and_then(|backend| backend.trim_working_set)
        .ok_or(ReclaimError::UnsupportedPlatform(std::env::consts::OS))?;
    trim(pid)
}
