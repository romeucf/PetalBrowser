//! Read-only Mach task footprint query.

use petal_core::pressure::MacOsTaskMemory;
use std::ffi::c_int;

const KERN_SUCCESS: c_int = 0;
const TASK_VM_INFO: u32 = 22;

#[repr(C)]
#[derive(Default)]
struct TaskVmInfo {
    virtual_size: u64,
    region_count: i32,
    page_size: i32,
    resident_size: u64,
    resident_size_peak: u64,
    device: u64,
    device_peak: u64,
    internal: u64,
    internal_peak: u64,
    external: u64,
    external_peak: u64,
    reusable: u64,
    reusable_peak: u64,
    purgeable_volatile_pmap: u64,
    purgeable_volatile_resident: u64,
    purgeable_volatile_virtual: u64,
    compressed: u64,
    compressed_peak: u64,
    compressed_lifetime: u64,
    phys_footprint: u64,
    min_address: u64,
    max_address: u64,
}

unsafe extern "C" {
    static mach_task_self_: u32;
    fn getppid() -> c_int;
    fn task_info(
        target_task: u32,
        flavor: u32,
        task_info_out: *mut TaskVmInfo,
        task_info_out_cnt: *mut u32,
    ) -> c_int;
}

pub(super) fn sample_current() -> Result<MacOsTaskMemory, i32> {
    let mut info = TaskVmInfo::default();
    let mut count = u32::try_from(size_of::<TaskVmInfo>() / size_of::<u32>()).unwrap_or(0);

    // SAFETY: This task port belongs to the current process and both buffers are
    // writable for the declared number of words.
    let kr = unsafe { task_info(mach_task_self_, TASK_VM_INFO, &raw mut info, &raw mut count) };
    if kr != KERN_SUCCESS {
        return Err(kr);
    }

    // SAFETY: getppid is thread-safe and has no pointer parameters.
    let parent_pid = u32::try_from(unsafe { getppid() })
        .ok()
        .filter(|&pid| pid > 0);
    Ok(MacOsTaskMemory {
        parent_pid,
        phys_footprint_bytes: info.phys_footprint,
        resident_size_bytes: info.resident_size,
        internal_bytes: info.internal,
        external_bytes: info.external,
        compressed_bytes: info.compressed,
        reusable_bytes: info.reusable,
    })
}
