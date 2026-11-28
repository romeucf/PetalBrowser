//! macOS (Darwin / XNU) virtual-memory reclamation wrapper enforcing strict
//! `MADV_FREE_REUSABLE` -> `PROT_NONE` syscall ordering.
//!
//! # Critical XNU Kernel Ordering Invariant
//!
//! On macOS, `madvise(addr, len, MADV_FREE_REUSABLE)` marks anonymous pages as reusable in Mach
//! VM (`VM_BEHAVIOR_REUSABLE`) and immediately reduces `phys_footprint` accounting ONLY while the
//! mapping still holds write permissions (`PROT_READ | PROT_WRITE`). If `mprotect(addr, len,
//! PROT_NONE)` is called *before* `madvise(MADV_FREE_REUSABLE)`, XNU silently ignores (or rejects)
//! the reusable hint and the pages remain billed to the process's physical footprint.
//!
//! Therefore:
//! - **Decommit (reclaim)**: MUST execute `madvise(MADV_FREE_REUSABLE)` **strictly before**
//!   `mprotect(PROT_NONE)`.
//! - **Recommit (restore)**: MUST execute `mprotect(PROT_READ | PROT_WRITE)` **strictly before**
//!   `madvise(MADV_FREE_REUSE)`.

use crate::reclaim::contract::{
    PageRegion, ReclaimError, ReclaimOp, ReclaimOutcome, ReclaimStrategy,
};

/// Darwin `<sys/mman.h>` `MADV_FREE_REUSABLE` constant (`7`).
pub const MACOS_MADV_FREE_REUSABLE: i32 = 7;

/// Darwin `<sys/mman.h>` `MADV_FREE_REUSE` constant (`8`).
pub const MACOS_MADV_FREE_REUSE: i32 = 8;

/// POSIX `PROT_NONE` protection mask (`0x0`).
pub const POSIX_PROT_NONE: i32 = 0x0;

/// POSIX `PROT_READ` protection mask (`0x1`).
pub const POSIX_PROT_READ: i32 = 0x1;

/// POSIX `PROT_WRITE` protection mask (`0x2`).
pub const POSIX_PROT_WRITE: i32 = 0x2;

/// Combined `PROT_READ | PROT_WRITE` protection mask (`0x3`).
pub const POSIX_PROT_READ_WRITE: i32 = POSIX_PROT_READ | POSIX_PROT_WRITE;

/// Darwin `EPERM` (`1`).
pub const DARWIN_EPERM: i32 = 1;

/// Darwin `EACCES` (`13`).
pub const DARWIN_EACCES: i32 = 13;

/// Classifies a Darwin `errno` into [`ReclaimError::AccessDenied`] or [`ReclaimError::OsError`].
pub fn classify_macos_errno(api: &'static str, errno: i32, detail: &str) -> ReclaimError {
    if matches!(errno, DARWIN_EACCES | DARWIN_EPERM) {
        ReclaimError::AccessDenied {
            api,
            os_code: errno,
            message: format!("{api} ({detail}) denied by Darwin VM protection policy"),
        }
    } else {
        ReclaimError::OsError {
            api,
            os_code: errno,
            message: format!("{api} ({detail}) failed with errno {errno}"),
        }
    }
}

/// Testable macOS VM syscall boundary enabling deterministic sequence assertions proving
/// `MADV_FREE_REUSABLE` precedes `PROT_NONE` on every host OS.
pub trait MacOsVmSyscalls {
    /// Invokes Darwin `madvise(addr, len, advice)` and returns `Err(errno)` on failure.
    fn madvise(&mut self, addr: usize, len: usize, advice: i32) -> Result<(), i32>;

    /// Invokes Darwin `mprotect(addr, len, prot)` and returns `Err(errno)` on failure.
    fn mprotect(&mut self, addr: usize, len: usize, prot: i32) -> Result<(), i32>;
}

/// Explicitly audits a macOS decommit syscall trace, proving the exact 2-step Darwin/XNU
/// invariant: `madvise(MADV_FREE_REUSABLE)` strictly precedes `mprotect(PROT_NONE)` for the exact
/// same `(addr, len)`, with zero preceding `mprotect` calls and zero extra/duplicate operations.
pub fn verify_macos_decommit_ordering(ops: &[ReclaimOp]) -> Result<(), ReclaimError> {
    match ops {
        [
            ReclaimOp::MacOsMadvise {
                addr: madv_addr,
                len: madv_len,
                advice: MACOS_MADV_FREE_REUSABLE,
            },
            ReclaimOp::MacOsMprotect {
                addr: prot_addr,
                len: prot_len,
                prot: POSIX_PROT_NONE,
            },
        ] => {
            if madv_addr != prot_addr || madv_len != prot_len {
                return Err(ReclaimError::OrderingViolation(
                    "macOS decommit madvise(MADV_FREE_REUSABLE) and mprotect(PROT_NONE) targeted mismatched regions",
                ));
            }
            Ok(())
        }
        [ReclaimOp::MacOsMprotect { .. }, ..] => Err(ReclaimError::OrderingViolation(
            "macOS decommit violated XNU invariant: madvise(MADV_FREE_REUSABLE) MUST precede any mprotect",
        )),
        [
            ReclaimOp::MacOsMadvise {
                advice: MACOS_MADV_FREE_REUSABLE,
                ..
            },
        ] => Err(ReclaimError::OrderingViolation(
            "macOS decommit trace missing mandatory mprotect(PROT_NONE)",
        )),
        [] => Err(ReclaimError::OrderingViolation(
            "macOS decommit trace is empty; expected madvise(MADV_FREE_REUSABLE) then mprotect(PROT_NONE)",
        )),
        _ => Err(ReclaimError::OrderingViolation(
            "macOS decommit trace must execute exactly [madvise(MADV_FREE_REUSABLE), mprotect(PROT_NONE)] with no extra or reordered syscalls",
        )),
    }
}

/// Explicitly audits a macOS recommit syscall trace, proving the exact 2-step Darwin/XNU
/// invariant: `mprotect(PROT_READ | PROT_WRITE)` strictly precedes `madvise(MADV_FREE_REUSE)` for
/// the exact same `(addr, len)`, with zero preceding `madvise` calls and zero extra/duplicate
/// operations.
pub fn verify_macos_recommit_ordering(ops: &[ReclaimOp]) -> Result<(), ReclaimError> {
    match ops {
        [
            ReclaimOp::MacOsMprotect {
                addr: prot_addr,
                len: prot_len,
                prot: POSIX_PROT_READ_WRITE,
            },
            ReclaimOp::MacOsMadvise {
                addr: madv_addr,
                len: madv_len,
                advice: MACOS_MADV_FREE_REUSE,
            },
        ] => {
            if prot_addr != madv_addr || prot_len != madv_len {
                return Err(ReclaimError::OrderingViolation(
                    "macOS recommit mprotect(PROT_READ | PROT_WRITE) and madvise(MADV_FREE_REUSE) targeted mismatched regions",
                ));
            }
            Ok(())
        }
        [ReclaimOp::MacOsMadvise { .. }, ..] => Err(ReclaimError::OrderingViolation(
            "macOS recommit violated XNU invariant: mprotect(PROT_READ | PROT_WRITE) MUST precede any madvise",
        )),
        [
            ReclaimOp::MacOsMprotect {
                prot: POSIX_PROT_READ_WRITE,
                ..
            },
        ] => Err(ReclaimError::OrderingViolation(
            "macOS recommit trace missing mandatory madvise(MADV_FREE_REUSE)",
        )),
        [] => Err(ReclaimError::OrderingViolation(
            "macOS recommit trace is empty; expected mprotect(PROT_READ | PROT_WRITE) then madvise(MADV_FREE_REUSE)",
        )),
        _ => Err(ReclaimError::OrderingViolation(
            "macOS recommit trace must execute exactly [mprotect(PROT_READ | PROT_WRITE), madvise(MADV_FREE_REUSE)] with no extra or reordered syscalls",
        )),
    }
}

/// Decommits a validated [`PageRegion`] on macOS by executing:
/// 1. `madvise(addr, len, MADV_FREE_REUSABLE)` (while pages are still writable)
/// 2. `mprotect(addr, len, PROT_NONE)` (only if step 1 succeeds)
///
/// Self-audits the recorded operation sequence via [`verify_macos_decommit_ordering`].
pub fn decommit_macos_region_with<S: MacOsVmSyscalls>(
    region: PageRegion,
    syscalls: &mut S,
) -> Result<ReclaimOutcome, ReclaimError> {
    let addr = region.addr();
    let len = region.len();
    let bytes_targeted = u64::try_from(len).unwrap_or(u64::MAX);

    let mut ops = Vec::with_capacity(2);

    // Step 1 (MANDATORY FIRST): mark pages reusable while writable so XNU credits phys_footprint.
    ops.push(ReclaimOp::MacOsMadvise {
        addr,
        len,
        advice: MACOS_MADV_FREE_REUSABLE,
    });
    syscalls
        .madvise(addr, len, MACOS_MADV_FREE_REUSABLE)
        .map_err(|errno| classify_macos_errno("madvise", errno, "MADV_FREE_REUSABLE"))?;

    // Step 2 (MANDATORY SECOND): remove read/write permissions to trap stale accesses.
    ops.push(ReclaimOp::MacOsMprotect {
        addr,
        len,
        prot: POSIX_PROT_NONE,
    });
    syscalls
        .mprotect(addr, len, POSIX_PROT_NONE)
        .map_err(|errno| classify_macos_errno("mprotect", errno, "PROT_NONE"))?;

    verify_macos_decommit_ordering(&ops)?;

    Ok(ReclaimOutcome {
        platform: "macos",
        strategy: ReclaimStrategy::MacOsMadvFreeReusableThenProtNone,
        bytes_targeted,
        operations_executed: ops,
        fallback_used: false,
    })
}

/// Recommits a previously decommitted [`PageRegion`] on macOS by executing:
/// 1. `mprotect(addr, len, PROT_READ | PROT_WRITE)` (restore write access first)
/// 2. `madvise(addr, len, MADV_FREE_REUSE)` (only if step 1 succeeds)
///
/// Self-audits the recorded operation sequence via [`verify_macos_recommit_ordering`].
pub fn recommit_macos_region_with<S: MacOsVmSyscalls>(
    region: PageRegion,
    syscalls: &mut S,
) -> Result<ReclaimOutcome, ReclaimError> {
    let addr = region.addr();
    let len = region.len();
    let bytes_targeted = u64::try_from(len).unwrap_or(u64::MAX);

    let mut ops = Vec::with_capacity(2);

    // Step 1 (MANDATORY FIRST): restore read/write permissions before notifying Mach VM.
    ops.push(ReclaimOp::MacOsMprotect {
        addr,
        len,
        prot: POSIX_PROT_READ_WRITE,
    });
    syscalls
        .mprotect(addr, len, POSIX_PROT_READ_WRITE)
        .map_err(|errno| classify_macos_errno("mprotect", errno, "PROT_READ|PROT_WRITE"))?;

    // Step 2 (MANDATORY SECOND): clear reusable state now that the mapping is writable.
    ops.push(ReclaimOp::MacOsMadvise {
        addr,
        len,
        advice: MACOS_MADV_FREE_REUSE,
    });
    syscalls
        .madvise(addr, len, MACOS_MADV_FREE_REUSE)
        .map_err(|errno| classify_macos_errno("madvise", errno, "MADV_FREE_REUSE"))?;

    verify_macos_recommit_ordering(&ops)?;

    Ok(ReclaimOutcome {
        platform: "macos",
        strategy: ReclaimStrategy::MacOsProtReadWriteThenMadvFreeReuse,
        bytes_targeted,
        operations_executed: ops,
        fallback_used: false,
    })
}

/// Validates `(addr, len, page_size)` as a [`PageRegion`] and executes macOS decommit via
/// `syscalls`.
pub fn decommit_macos_range_with<S: MacOsVmSyscalls>(
    addr: usize,
    len: usize,
    page_size: usize,
    syscalls: &mut S,
) -> Result<ReclaimOutcome, ReclaimError> {
    let region = PageRegion::new(addr, len, page_size)?;
    decommit_macos_region_with(region, syscalls)
}

/// Validates `(addr, len, page_size)` as a [`PageRegion`] and executes macOS recommit via
/// `syscalls`.
pub fn recommit_macos_range_with<S: MacOsVmSyscalls>(
    addr: usize,
    len: usize,
    page_size: usize,
    syscalls: &mut S,
) -> Result<ReclaimOutcome, ReclaimError> {
    let region = PageRegion::new(addr, len, page_size)?;
    recommit_macos_region_with(region, syscalls)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reclaim::MACOS_ARM64_PAGE_SIZE_BYTES;

    struct RecordingMacOs {
        ops: Vec<ReclaimOp>,
    }

    impl MacOsVmSyscalls for RecordingMacOs {
        fn madvise(&mut self, addr: usize, len: usize, advice: i32) -> Result<(), i32> {
            self.ops.push(ReclaimOp::MacOsMadvise { addr, len, advice });
            Ok(())
        }

        fn mprotect(&mut self, addr: usize, len: usize, prot: i32) -> Result<(), i32> {
            self.ops.push(ReclaimOp::MacOsMprotect { addr, len, prot });
            Ok(())
        }
    }

    #[test]
    fn decommit_executes_madv_free_reusable_before_prot_none() {
        let mut rec = RecordingMacOs { ops: Vec::new() };
        let outcome = decommit_macos_range_with(
            0x40_000,
            MACOS_ARM64_PAGE_SIZE_BYTES * 2,
            MACOS_ARM64_PAGE_SIZE_BYTES,
            &mut rec,
        )
        .expect("macOS decommit must succeed");
        assert_eq!(outcome.operations_executed, rec.ops);
        assert!(verify_macos_decommit_ordering(&rec.ops).is_ok());
    }

    #[test]
    fn verifier_rejects_prot_none_before_madv_free_reusable() {
        let wrong_order = vec![
            ReclaimOp::MacOsMprotect {
                addr: 0x40_000,
                len: 16_384,
                prot: POSIX_PROT_NONE,
            },
            ReclaimOp::MacOsMadvise {
                addr: 0x40_000,
                len: 16_384,
                advice: MACOS_MADV_FREE_REUSABLE,
            },
        ];
        assert!(matches!(
            verify_macos_decommit_ordering(&wrong_order),
            Err(ReclaimError::OrderingViolation(_))
        ));
    }
}
