//! Windows virtual-memory working-set reclamation wrapper.
//!
//! Trims process working sets using Win32 `K32EmptyWorkingSet` (`EmptyWorkingSet`) with
//! deterministic fallback to `SetProcessWorkingSetSizeEx(handle, SIZE_T(-1), SIZE_T(-1), 0)`
//! on non-permission errors. Enforces least-privilege `OpenProcess` access rights
//! (`PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA`), rejects reserved system PIDs (`0`, `4`),
//! never closes the current-process pseudo-handle, and guarantees `CloseHandle` on every
//! opened remote process handle even when errors occur.

use crate::reclaim::contract::{ReclaimError, ReclaimOp, ReclaimOutcome, ReclaimStrategy};

/// Win32 `PROCESS_QUERY_INFORMATION` access right (`0x0400`).
pub const WIN32_PROCESS_QUERY_INFORMATION: u32 = 0x0400;

/// Win32 `PROCESS_SET_QUOTA` access right (`0x0100`).
pub const WIN32_PROCESS_SET_QUOTA: u32 = 0x0100;

/// Minimum least-privilege Win32 `OpenProcess` access mask required by `EmptyWorkingSet`
/// and `SetProcessWorkingSetSizeEx` (`PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA`).
pub const WIN32_RECLAIM_ACCESS_MASK: u32 =
    WIN32_PROCESS_QUERY_INFORMATION | WIN32_PROCESS_SET_QUOTA;

/// Win32 `ERROR_ACCESS_DENIED` (`5`).
pub const WIN32_ERROR_ACCESS_DENIED: i32 = 5;

/// Win32 `ERROR_INVALID_HANDLE` (`6`).
pub const WIN32_ERROR_INVALID_HANDLE: i32 = 6;

/// Win32 `ERROR_INVALID_PARAMETER` (`87`).
pub const WIN32_ERROR_INVALID_PARAMETER: i32 = 87;

/// Win32 `ERROR_PRIVILEGE_NOT_HELD` (`1314`).
pub const WIN32_ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

/// Sentinel handle token passed to [`Win32ReclaimSyscalls`] for the current-process pseudo-handle.
pub const WIN32_CURRENT_PROCESS_PSEUDO_HANDLE: usize = usize::MAX;

/// Validates that `pid` is eligible for remote Win32 working-set reclamation.
///
/// Rejects PID `0` (System Idle Process) and PID `4` (Windows NT System kernel process) before
/// issuing any Win32 syscall.
pub const fn validate_win32_target_pid(pid: u32) -> Result<u32, ReclaimError> {
    if pid == 0 || pid == 4 {
        return Err(ReclaimError::InvalidTargetPid(pid));
    }
    Ok(pid)
}

/// Classifies a Win32 error code into [`ReclaimError::AccessDenied`] or [`ReclaimError::OsError`].
pub fn classify_win32_error(api: &'static str, os_code: i32, context: &str) -> ReclaimError {
    if matches!(
        os_code,
        WIN32_ERROR_ACCESS_DENIED | WIN32_ERROR_PRIVILEGE_NOT_HELD
    ) {
        ReclaimError::AccessDenied {
            api,
            os_code,
            message: format!(
                "{context} (insufficient privilege, protected process, or higher integrity level)"
            ),
        }
    } else {
        ReclaimError::OsError {
            api,
            os_code,
            message: context.to_owned(),
        }
    }
}

/// Testable Win32 working-set syscall boundary enabling deterministic unit tests of
/// `EmptyWorkingSet`, `SetProcessWorkingSetSizeEx` fallback, `ERROR_ACCESS_DENIED`, and
/// `CloseHandle` cleanup invariants on all host platforms.
pub trait Win32ReclaimSyscalls {
    /// Opens a remote process handle (`OpenProcess(desired_access, FALSE, pid)`).
    fn open_process(&mut self, desired_access: u32, pid: u32) -> Result<usize, i32>;

    /// Trims working set via `K32EmptyWorkingSet` / `EmptyWorkingSet`.
    fn empty_working_set(&mut self, handle: usize) -> Result<(), i32>;

    /// Fallback trim via `SetProcessWorkingSetSizeEx(handle, SIZE_T(-1), SIZE_T(-1), 0)`.
    fn set_process_working_set_size_ex_trim(&mut self, handle: usize) -> Result<(), i32>;

    /// Releases a handle obtained from [`Self::open_process`] (`CloseHandle`).
    fn close_handle(&mut self, handle: usize) -> Result<(), i32>;
}

/// Trims the current process's working set using `syscalls`.
///
/// Never calls `OpenProcess` or `CloseHandle` on the current-process pseudo-handle.
/// Falls back to `SetProcessWorkingSetSizeEx(h, -1, -1, 0)` ONLY on non-permission errors from
/// `EmptyWorkingSet`.
pub fn trim_current_process_working_set_with<S: Win32ReclaimSyscalls>(
    syscalls: &mut S,
) -> Result<ReclaimOutcome, ReclaimError> {
    trim_handle_with(WIN32_CURRENT_PROCESS_PSEUDO_HANDLE, true, syscalls)
}

/// Trims a remote process's working set (`pid`) using `syscalls`.
///
/// Validates `pid` (rejecting `0` and `4`), opens with [`WIN32_RECLAIM_ACCESS_MASK`], attempts
/// `EmptyWorkingSet` with fallback to `SetProcessWorkingSetSizeEx` on non-permission failures,
/// and unconditionally invokes `CloseHandle` on every exit path once the handle is opened.
pub fn trim_process_working_set_with<S: Win32ReclaimSyscalls>(
    pid: u32,
    syscalls: &mut S,
) -> Result<ReclaimOutcome, ReclaimError> {
    validate_win32_target_pid(pid)?;

    let mut ops = Vec::with_capacity(4);
    ops.push(ReclaimOp::Win32OpenProcess {
        pid,
        desired_access: WIN32_RECLAIM_ACCESS_MASK,
    });

    let handle = syscalls
        .open_process(WIN32_RECLAIM_ACCESS_MASK, pid)
        .map_err(|code| {
            classify_win32_error(
                "OpenProcess",
                code,
                &format!("failed to open target PID {pid} for working-set trim"),
            )
        })?;

    if handle == 0 {
        return Err(ReclaimError::OsError {
            api: "OpenProcess",
            os_code: WIN32_ERROR_INVALID_HANDLE,
            message: format!("OpenProcess returned null handle for PID {pid}"),
        });
    }

    let result = trim_opened_handle_with(handle, false, ops, syscalls);
    let _ = syscalls.close_handle(handle);

    match result {
        Ok(mut outcome) => {
            outcome
                .operations_executed
                .push(ReclaimOp::Win32CloseHandle);
            Ok(outcome)
        }
        Err(err) => Err(err),
    }
}

fn trim_handle_with<S: Win32ReclaimSyscalls>(
    handle: usize,
    handle_is_current: bool,
    syscalls: &mut S,
) -> Result<ReclaimOutcome, ReclaimError> {
    trim_opened_handle_with(handle, handle_is_current, Vec::with_capacity(2), syscalls)
}

fn trim_opened_handle_with<S: Win32ReclaimSyscalls>(
    handle: usize,
    handle_is_current: bool,
    mut ops: Vec<ReclaimOp>,
    syscalls: &mut S,
) -> Result<ReclaimOutcome, ReclaimError> {
    ops.push(ReclaimOp::Win32EmptyWorkingSet { handle_is_current });
    match syscalls.empty_working_set(handle) {
        Ok(()) => Ok(ReclaimOutcome {
            platform: "windows",
            strategy: ReclaimStrategy::Win32EmptyWorkingSet,
            bytes_targeted: 0,
            operations_executed: ops,
            fallback_used: false,
        }),
        Err(code)
            if matches!(
                code,
                WIN32_ERROR_ACCESS_DENIED | WIN32_ERROR_PRIVILEGE_NOT_HELD
            ) =>
        {
            Err(classify_win32_error(
                "EmptyWorkingSet",
                code,
                "EmptyWorkingSet denied by Windows process security policy",
            ))
        }
        Err(WIN32_ERROR_INVALID_HANDLE) => Err(classify_win32_error(
            "EmptyWorkingSet",
            WIN32_ERROR_INVALID_HANDLE,
            "EmptyWorkingSet received an invalid or already-closed process handle",
        )),
        Err(primary_err) => {
            ops.push(ReclaimOp::Win32SetProcessWorkingSetSizeExFallback { handle_is_current });
            syscalls
                .set_process_working_set_size_ex_trim(handle)
                .map_err(|fb_code| {
                    classify_win32_error(
                        "SetProcessWorkingSetSizeEx",
                        fb_code,
                        &format!(
                            "SetProcessWorkingSetSizeEx(-1, -1, 0) fallback trim failed after EmptyWorkingSet error {primary_err}"
                        ),
                    )
                })?;
            Ok(ReclaimOutcome {
                platform: "windows",
                strategy: ReclaimStrategy::Win32SetProcessWorkingSetSizeExFallback,
                bytes_targeted: 0,
                operations_executed: ops,
                fallback_used: true,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeWin32 {
        open_result: Result<usize, i32>,
        empty_result: Result<(), i32>,
        fallback_result: Result<(), i32>,
        closed_handles: Vec<usize>,
    }

    impl Win32ReclaimSyscalls for FakeWin32 {
        fn open_process(&mut self, _desired_access: u32, _pid: u32) -> Result<usize, i32> {
            self.open_result
        }

        fn empty_working_set(&mut self, _handle: usize) -> Result<(), i32> {
            self.empty_result
        }

        fn set_process_working_set_size_ex_trim(&mut self, _handle: usize) -> Result<(), i32> {
            self.fallback_result
        }

        fn close_handle(&mut self, handle: usize) -> Result<(), i32> {
            self.closed_handles.push(handle);
            Ok(())
        }
    }

    #[test]
    fn rejects_reserved_pids_before_open_process() {
        let mut fake = FakeWin32 {
            open_result: Ok(0x1234),
            empty_result: Ok(()),
            fallback_result: Ok(()),
            closed_handles: Vec::new(),
        };
        assert_eq!(
            trim_process_working_set_with(0, &mut fake),
            Err(ReclaimError::InvalidTargetPid(0))
        );
        assert_eq!(
            trim_process_working_set_with(4, &mut fake),
            Err(ReclaimError::InvalidTargetPid(4))
        );
        assert!(fake.closed_handles.is_empty());
    }

    #[test]
    fn closes_remote_handle_even_on_access_denied() {
        let mut fake = FakeWin32 {
            open_result: Ok(0x42),
            empty_result: Err(WIN32_ERROR_ACCESS_DENIED),
            fallback_result: Ok(()),
            closed_handles: Vec::new(),
        };
        let err = trim_process_working_set_with(4321, &mut fake).unwrap_err();
        assert!(matches!(
            err,
            ReclaimError::AccessDenied {
                api: "EmptyWorkingSet",
                os_code: WIN32_ERROR_ACCESS_DENIED,
                ..
            }
        ));
        assert_eq!(fake.closed_handles, vec![0x42]);
    }
}
