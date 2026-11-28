//! Linux virtual-memory page reclamation wrapper (`madvise(MADV_FREE)` with `MADV_DONTNEED`
//! compatibility fallback).
//!
//! Prefers `MADV_FREE` (Linux 4.5+) so background tab pages are marked lazily reclaimable
//! without immediate zero-fill page faults if the user switches back quickly. Automatically
//! falls back to `MADV_DONTNEED` when the kernel or seccomp policy returns `EINVAL` or `ENOSYS`.

use crate::reclaim::contract::{
    PageRegion, ReclaimError, ReclaimOp, ReclaimOutcome, ReclaimStrategy,
};

/// Linux `MADV_DONTNEED` advice constant (`4`).
pub const LINUX_MADV_DONTNEED: i32 = 4;

/// Linux `MADV_FREE` advice constant (`8`).
pub const LINUX_MADV_FREE: i32 = 8;

/// Linux `EPERM` (`1`).
pub const LINUX_EPERM: i32 = 1;

/// Linux `EACCES` (`13`).
pub const LINUX_EACCES: i32 = 13;

/// Linux `EINVAL` (`22`).
pub const LINUX_EINVAL: i32 = 22;

/// Linux `ENOSYS` (`38`).
pub const LINUX_ENOSYS: i32 = 38;

/// Classifies a Linux `errno` from `madvise` into [`ReclaimError::AccessDenied`] or
/// [`ReclaimError::OsError`].
pub fn classify_linux_errno(errno: i32, advice: i32) -> ReclaimError {
    if matches!(errno, LINUX_EACCES | LINUX_EPERM) {
        ReclaimError::AccessDenied {
            api: "madvise",
            os_code: errno,
            message: format!("madvise(advice={advice}) denied by kernel/seccomp policy"),
        }
    } else {
        ReclaimError::OsError {
            api: "madvise",
            os_code: errno,
            message: format!("madvise(advice={advice}) failed with errno {errno}"),
        }
    }
}

/// Testable Linux `madvise` syscall boundary enabling deterministic unit tests across all OSes.
pub trait LinuxMadviseSyscalls {
    /// Invokes Linux `madvise(addr, len, advice)` and returns `Err(errno)` on failure.
    fn madvise(&mut self, addr: usize, len: usize, advice: i32) -> Result<(), i32>;
}

/// Reclaims a validated [`PageRegion`] using `MADV_FREE` with `MADV_DONTNEED` fallback on
/// `EINVAL` / `ENOSYS`.
pub fn reclaim_linux_region_with<S: LinuxMadviseSyscalls>(
    region: PageRegion,
    syscalls: &mut S,
) -> Result<ReclaimOutcome, ReclaimError> {
    let addr = region.addr();
    let len = region.len();
    let bytes_targeted = u64::try_from(len).unwrap_or(u64::MAX);

    let mut ops = Vec::with_capacity(2);
    ops.push(ReclaimOp::LinuxMadvise {
        addr,
        len,
        advice: LINUX_MADV_FREE,
    });

    match syscalls.madvise(addr, len, LINUX_MADV_FREE) {
        Ok(()) => Ok(ReclaimOutcome {
            platform: "linux",
            strategy: ReclaimStrategy::LinuxMadvFree,
            bytes_targeted,
            operations_executed: ops,
            fallback_used: false,
        }),
        Err(LINUX_EINVAL | LINUX_ENOSYS) => {
            ops.push(ReclaimOp::LinuxMadvise {
                addr,
                len,
                advice: LINUX_MADV_DONTNEED,
            });
            syscalls
                .madvise(addr, len, LINUX_MADV_DONTNEED)
                .map_err(|fb_errno| classify_linux_errno(fb_errno, LINUX_MADV_DONTNEED))?;
            Ok(ReclaimOutcome {
                platform: "linux",
                strategy: ReclaimStrategy::LinuxMadvDontNeedFallback,
                bytes_targeted,
                operations_executed: ops,
                fallback_used: true,
            })
        }
        Err(errno) => Err(classify_linux_errno(errno, LINUX_MADV_FREE)),
    }
}

/// Validates `(addr, len, page_size)` as a [`PageRegion`] and executes Linux reclamation via
/// `syscalls`.
pub fn reclaim_linux_range_with<S: LinuxMadviseSyscalls>(
    addr: usize,
    len: usize,
    page_size: usize,
    syscalls: &mut S,
) -> Result<ReclaimOutcome, ReclaimError> {
    let region = PageRegion::new(addr, len, page_size)?;
    reclaim_linux_region_with(region, syscalls)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reclaim::DEFAULT_PAGE_SIZE_BYTES;

    struct FakeLinux {
        madv_free_err: Option<i32>,
        madv_dontneed_err: Option<i32>,
        calls: Vec<i32>,
    }

    impl LinuxMadviseSyscalls for FakeLinux {
        fn madvise(&mut self, _addr: usize, _len: usize, advice: i32) -> Result<(), i32> {
            self.calls.push(advice);
            if advice == LINUX_MADV_FREE {
                self.madv_free_err.map_or(Ok(()), Err)
            } else {
                self.madv_dontneed_err.map_or(Ok(()), Err)
            }
        }
    }

    #[test]
    fn madv_free_falls_back_to_madv_dontneed_on_einval() {
        let mut fake = FakeLinux {
            madv_free_err: Some(LINUX_EINVAL),
            madv_dontneed_err: None,
            calls: Vec::new(),
        };
        let outcome = reclaim_linux_range_with(0x10_000, 8192, DEFAULT_PAGE_SIZE_BYTES, &mut fake)
            .expect("fallback should succeed");
        assert_eq!(outcome.strategy, ReclaimStrategy::LinuxMadvDontNeedFallback);
        assert!(outcome.fallback_used);
        assert_eq!(fake.calls, vec![LINUX_MADV_FREE, LINUX_MADV_DONTNEED]);
    }
}
