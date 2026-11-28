//! Shared contracts for cross-platform OS virtual-memory reclamation.
//!
//! Defines page-aligned virtual-memory region validation (`4 KiB` on `x86_64` Windows/Linux,
//! `16 KiB` on Apple Silicon macOS), structured reclamation operation logs for deterministic
//! syscall-ordering assertions, and typed error diagnostics.

use std::fmt;

/// Standard `x86_64` hardware page size (`4,096` bytes).
pub const DEFAULT_PAGE_SIZE_BYTES: usize = 4096;

/// Apple Silicon (`aarch64` macOS) hardware page size (`16,384` bytes).
pub const MACOS_ARM64_PAGE_SIZE_BYTES: usize = 16_384;

/// Returns the compile-time default page size for the active target architecture.
pub const fn host_default_page_size() -> usize {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        MACOS_ARM64_PAGE_SIZE_BYTES
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        DEFAULT_PAGE_SIZE_BYTES
    }
}

/// Errors returned by OS virtual-memory reclamation wrappers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReclaimError {
    /// Native reclamation API is unavailable on the current operating system.
    UnsupportedPlatform(&'static str),
    /// Supplied virtual address or length failed page-alignment, non-zero, or overflow checks.
    InvalidRegion {
        /// Base address supplied by the caller.
        addr: usize,
        /// Byte length supplied by the caller.
        len: usize,
        /// Page size enforced for alignment validation.
        page_size: usize,
        /// Human-readable validation failure reason.
        reason: &'static str,
    },
    /// Supplied target PID is invalid or reserved (e.g., Windows PID `0` or PID `4`).
    InvalidTargetPid(u32),
    /// OS rejected the reclamation request due to insufficient privileges / integrity level.
    AccessDenied {
        /// Native OS API name (`OpenProcess`, `EmptyWorkingSet`, `mprotect`, `madvise`, etc.).
        api: &'static str,
        /// Raw platform error code (`GetLastError()` or `errno`).
        os_code: i32,
        /// Diagnostic description.
        message: String,
    },
    /// Native OS API failed with a non-permission error code.
    OsError {
        /// Native OS API name.
        api: &'static str,
        /// Raw platform error code (`GetLastError()` or `errno`).
        os_code: i32,
        /// Diagnostic description.
        message: String,
    },
    /// Syscall sequence violated a mandatory platform VM ordering invariant
    /// (for example, `PROT_NONE` invoked before `MADV_FREE_REUSABLE` on macOS).
    OrderingViolation(&'static str),
}

impl fmt::Display for ReclaimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform(os) => {
                write!(
                    f,
                    "virtual-memory reclamation unsupported on platform: {os}"
                )
            }
            Self::InvalidRegion {
                addr,
                len,
                page_size,
                reason,
            } => write!(
                f,
                "invalid VM region (addr=0x{addr:x}, len={len}, page_size={page_size}): {reason}"
            ),
            Self::InvalidTargetPid(pid) => write!(f, "invalid or reserved target PID: {pid}"),
            Self::AccessDenied {
                api,
                os_code,
                message,
            } => write!(f, "{api} access denied (code {os_code}): {message}"),
            Self::OsError {
                api,
                os_code,
                message,
            } => write!(f, "{api} failed (code {os_code}): {message}"),
            Self::OrderingViolation(msg) => write!(f, "VM reclaim ordering violation: {msg}"),
        }
    }
}

impl std::error::Error for ReclaimError {}

/// Validated, non-empty, overflow-free, page-aligned virtual-memory region descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PageRegion {
    addr: usize,
    len: usize,
    page_size: usize,
}

impl PageRegion {
    /// Validates and constructs a [`PageRegion`] aligned to `page_size`.
    ///
    /// Rejects non-power-of-two page sizes, null base addresses, zero lengths, unaligned
    /// addresses or lengths, and address-space wraparound (`addr + len` overflow).
    pub const fn new(addr: usize, len: usize, page_size: usize) -> Result<Self, ReclaimError> {
        if page_size == 0 || !page_size.is_power_of_two() {
            return Err(ReclaimError::InvalidRegion {
                addr,
                len,
                page_size,
                reason: "page_size must be a non-zero power of two",
            });
        }
        if addr == 0 {
            return Err(ReclaimError::InvalidRegion {
                addr,
                len,
                page_size,
                reason: "base address must be non-null",
            });
        }
        if len == 0 {
            return Err(ReclaimError::InvalidRegion {
                addr,
                len,
                page_size,
                reason: "region length must be non-zero",
            });
        }
        if !addr.is_multiple_of(page_size) {
            return Err(ReclaimError::InvalidRegion {
                addr,
                len,
                page_size,
                reason: "base address is not page-aligned",
            });
        }
        if !len.is_multiple_of(page_size) {
            return Err(ReclaimError::InvalidRegion {
                addr,
                len,
                page_size,
                reason: "region length is not a multiple of page_size",
            });
        }
        if addr.checked_add(len).is_none() {
            return Err(ReclaimError::InvalidRegion {
                addr,
                len,
                page_size,
                reason: "address range overflows virtual address space",
            });
        }
        Ok(Self {
            addr,
            len,
            page_size,
        })
    }

    /// Returns the validated page-aligned base address.
    pub const fn addr(self) -> usize {
        self.addr
    }

    /// Returns the validated page-aligned byte length.
    pub const fn len(self) -> usize {
        self.len
    }

    /// Returns `false` because [`PageRegion`] enforces `len > 0` at construction time.
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    /// Returns the page size against which this region was validated.
    pub const fn page_size(self) -> usize {
        self.page_size
    }
}

/// Platform reclamation strategy executed by a wrapper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReclaimStrategy {
    /// Windows `EmptyWorkingSet` / `K32EmptyWorkingSet`.
    Win32EmptyWorkingSet,
    /// Windows `SetProcessWorkingSetSizeEx(h, -1, -1, 0)` fallback.
    Win32SetProcessWorkingSetSizeExFallback,
    /// Linux `madvise(MADV_FREE)` lazy reclamation.
    LinuxMadvFree,
    /// Linux `madvise(MADV_DONTNEED)` compatibility fallback when `MADV_FREE` returns `EINVAL`/`ENOSYS`.
    LinuxMadvDontNeedFallback,
    /// macOS `madvise(MADV_FREE_REUSABLE)` strictly followed by `mprotect(PROT_NONE)`.
    MacOsMadvFreeReusableThenProtNone,
    /// macOS `mprotect(PROT_READ | PROT_WRITE)` strictly followed by `madvise(MADV_FREE_REUSE)`.
    MacOsProtReadWriteThenMadvFreeReuse,
}

/// Auditable trace record of a single OS virtual-memory syscall executed by a reclaim wrapper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReclaimOp {
    /// Win32 `OpenProcess(desired_access, FALSE, pid)`.
    Win32OpenProcess {
        /// Target process ID.
        pid: u32,
        /// Win32 access mask requested.
        desired_access: u32,
    },
    /// Win32 `EmptyWorkingSet` / `K32EmptyWorkingSet`.
    Win32EmptyWorkingSet {
        /// `true` when invoked on the current-process pseudo-handle.
        handle_is_current: bool,
    },
    /// Win32 `SetProcessWorkingSetSizeEx(handle, SIZE_T(-1), SIZE_T(-1), 0)` fallback.
    Win32SetProcessWorkingSetSizeExFallback {
        /// `true` when invoked on the current-process pseudo-handle.
        handle_is_current: bool,
    },
    /// Win32 `CloseHandle` on an opened remote process handle (never called on current pseudo-handle).
    Win32CloseHandle,
    /// Linux `madvise(addr, len, advice)`.
    LinuxMadvise {
        /// Page-aligned base address.
        addr: usize,
        /// Page-aligned length in bytes.
        len: usize,
        /// Kernel advice constant (`MADV_FREE = 8` or `MADV_DONTNEED = 4`).
        advice: i32,
    },
    /// macOS `madvise(addr, len, advice)`.
    MacOsMadvise {
        /// Page-aligned base address.
        addr: usize,
        /// Page-aligned length in bytes.
        len: usize,
        /// Darwin advice constant (`MADV_FREE_REUSABLE = 7` or `MADV_FREE_REUSE = 8`).
        advice: i32,
    },
    /// macOS `mprotect(addr, len, prot)`.
    MacOsMprotect {
        /// Page-aligned base address.
        addr: usize,
        /// Page-aligned length in bytes.
        len: usize,
        /// POSIX protection mask (`PROT_NONE = 0` or `PROT_READ | PROT_WRITE = 3`).
        prot: i32,
    },
}

/// Structured result of an OS virtual-memory reclamation operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReclaimOutcome {
    /// Platform label (`"windows"`, `"linux"`, or `"macos"`).
    pub platform: &'static str,
    /// Strategy that completed the reclamation.
    pub strategy: ReclaimStrategy,
    /// Targeted byte span (`0` for whole-process working-set trims where the kernel decides).
    pub bytes_targeted: u64,
    /// Exact ordered trace of OS operations executed.
    pub operations_executed: Vec<ReclaimOp>,
    /// `true` when a compatibility fallback path was taken.
    pub fallback_used: bool,
}
