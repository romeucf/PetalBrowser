//! macOS native page reclamation.

use petal_core::reclaim::{
    MacOsVmSyscalls, PageRegion, ReclaimError, ReclaimOutcome, decommit_macos_region_with,
    recommit_macos_region_with,
};

/// Decommit anonymous memory pages.
///
/// # Safety
///
/// The region must consist of exclusively managed anonymous pages that can be discarded
/// and made inaccessible.
pub unsafe fn decommit_macos_region(region: PageRegion) -> Result<ReclaimOutcome, ReclaimError> {
    decommit_macos_region_with(region, &mut native_macos::NativeMacOsSyscalls)
}

/// Restore access to decommitted anonymous memory pages.
///
/// # Safety
///
/// The region must have been decommitted using the same allocator and remain exclusively managed.
pub unsafe fn recommit_macos_region(region: PageRegion) -> Result<ReclaimOutcome, ReclaimError> {
    recommit_macos_region_with(region, &mut native_macos::NativeMacOsSyscalls)
}

mod native_macos {
    use std::ffi::c_void;

    use super::MacOsVmSyscalls;

    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn madvise(addr: *mut c_void, len: usize, advice: i32) -> i32;
        fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
    }

    pub(super) struct NativeMacOsSyscalls;

    impl MacOsVmSyscalls for NativeMacOsSyscalls {
        #[allow(unsafe_code)]
        fn madvise(&mut self, addr: usize, len: usize, advice: i32) -> Result<(), i32> {
            let rc = unsafe {
                // SAFETY: `addr` and `len` were validated as a non-null, page-aligned,
                // overflow-free `PageRegion` by the caller; `advice` is `MADV_FREE_REUSABLE` or
                // `MADV_FREE_REUSE`.
                madvise(addr as *mut c_void, len, advice)
            };
            if rc != 0 {
                return Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(-1));
            }
            Ok(())
        }

        #[allow(unsafe_code)]
        fn mprotect(&mut self, addr: usize, len: usize, prot: i32) -> Result<(), i32> {
            let rc = unsafe {
                // SAFETY: `addr` and `len` were validated as a non-null, page-aligned,
                // overflow-free `PageRegion` by the caller; `prot` is `PROT_NONE` or
                // `PROT_READ | PROT_WRITE`.
                mprotect(addr as *mut c_void, len, prot)
            };
            if rc != 0 {
                return Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(-1));
            }
            Ok(())
        }
    }
}
