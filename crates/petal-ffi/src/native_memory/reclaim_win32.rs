//! Win32 working set system calls.

use petal_core::reclaim::{
    ReclaimError, ReclaimOutcome, WIN32_CURRENT_PROCESS_PSEUDO_HANDLE, Win32ReclaimSyscalls,
    trim_current_process_working_set_with, trim_process_working_set_with,
};

/// Trims this process's working set with the native Win32 backend.
pub fn trim_current_process_working_set() -> Result<ReclaimOutcome, ReclaimError> {
    trim_current_process_working_set_with(&mut native_win32::NativeWin32Syscalls)
}

/// Trims a process's working set using the minimum required Win32 access mask.
pub fn trim_process_working_set(pid: u32) -> Result<ReclaimOutcome, ReclaimError> {
    trim_process_working_set_with(pid, &mut native_win32::NativeWin32Syscalls)
}

mod native_win32 {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
    use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;
    use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcess};

    use super::{WIN32_CURRENT_PROCESS_PSEUDO_HANDLE, Win32ReclaimSyscalls};

    pub(super) struct NativeWin32Syscalls;

    #[allow(unsafe_code)]
    fn last_win32_error_i32() -> i32 {
        let code = unsafe {
            // SAFETY: `GetLastError` reads thread-local Win32 error state with no preconditions.
            GetLastError()
        };
        i32::try_from(code).unwrap_or(i32::MAX)
    }

    #[allow(unsafe_code)]
    fn resolve_handle(token: usize) -> HANDLE {
        if token == WIN32_CURRENT_PROCESS_PSEUDO_HANDLE {
            unsafe {
                // SAFETY: `GetCurrentProcess` returns the process pseudo-handle (`-1`) and never
                // allocates or requires `CloseHandle`.
                GetCurrentProcess()
            }
        } else {
            token as HANDLE
        }
    }

    impl Win32ReclaimSyscalls for NativeWin32Syscalls {
        #[allow(unsafe_code)]
        fn open_process(&mut self, desired_access: u32, pid: u32) -> Result<usize, i32> {
            let handle = unsafe {
                // SAFETY: `bInheritHandle = 0` (FALSE); `desired_access` is validated to least
                // privilege and `pid` is validated non-reserved before calling.
                OpenProcess(desired_access, 0, pid)
            };
            if handle.is_null() {
                return Err(last_win32_error_i32());
            }
            Ok(handle as usize)
        }

        #[allow(unsafe_code)]
        fn empty_working_set(&mut self, handle: usize) -> Result<(), i32> {
            let raw = resolve_handle(handle);
            let ok = unsafe {
                // SAFETY: `raw` is either `GetCurrentProcess()` pseudo-handle or a live handle
                // returned by `OpenProcess` with `PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA`.
                K32EmptyWorkingSet(raw)
            };
            if ok == 0 {
                return Err(last_win32_error_i32());
            }
            Ok(())
        }

        #[allow(unsafe_code)]
        fn set_process_working_set_size_ex_trim(&mut self, handle: usize) -> Result<(), i32> {
            let raw = resolve_handle(handle);
            let ok = unsafe {
                // SAFETY: Passing `usize::MAX` (`SIZE_T(-1)`) for both min and max working set
                // sizes with `flags = 0` is the documented Win32 API to empty the working set.
                SetProcessWorkingSetSizeEx(raw, usize::MAX, usize::MAX, 0)
            };
            if ok == 0 {
                return Err(last_win32_error_i32());
            }
            Ok(())
        }

        #[allow(unsafe_code)]
        fn close_handle(&mut self, handle: usize) -> Result<(), i32> {
            if handle == WIN32_CURRENT_PROCESS_PSEUDO_HANDLE || handle == 0 {
                return Ok(());
            }
            let ok = unsafe {
                // SAFETY: `handle` is a non-null remote process handle obtained from `OpenProcess`
                // and closed exactly once after trim attempts complete.
                CloseHandle(handle as HANDLE)
            };
            if ok == 0 {
                return Err(last_win32_error_i32());
            }
            Ok(())
        }
    }
}
