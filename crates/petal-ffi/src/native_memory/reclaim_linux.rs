//! Linux native page reclamation.

use petal_core::reclaim::{
    LinuxMadviseSyscalls, PageRegion, ReclaimError, ReclaimOutcome, reclaim_linux_region_with,
};

/// Reclaim the supplied anonymous memory pages.
///
/// # Safety
///
/// The region must consist of exclusively managed anonymous pages that can be discarded.
pub unsafe fn reclaim_linux_region(region: PageRegion) -> Result<ReclaimOutcome, ReclaimError> {
    reclaim_linux_region_with(region, &mut native_linux::NativeLinuxSyscalls)
}

mod native_linux {
    use std::ffi::c_void;

    use super::LinuxMadviseSyscalls;

    #[allow(unsafe_code)]
    unsafe extern "C" {
        fn madvise(addr: *mut c_void, length: usize, advice: i32) -> i32;
    }

    pub(super) struct NativeLinuxSyscalls;

    impl LinuxMadviseSyscalls for NativeLinuxSyscalls {
        #[allow(unsafe_code)]
        fn madvise(&mut self, addr: usize, len: usize, advice: i32) -> Result<(), i32> {
            let rc = unsafe {
                // SAFETY: `addr` and `len` were validated as a non-null, page-aligned,
                // overflow-free `PageRegion` by the caller; `advice` is either `MADV_FREE` or
                // `MADV_DONTNEED`.
                madvise(addr as *mut c_void, len, advice)
            };
            if rc != 0 {
                return Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(-1));
            }
            Ok(())
        }
    }
}
