//! Global allocator wiring for the Petal Rust control plane.
//!
//! Production invariants:
//! - Default production allocator: `mimalloc` (`alloc-mimalloc`).
//! - Optional tuned Linux allocator: `jemalloc` (`alloc-jemalloc`) configured with
//!   `dirty_decay_ms:1000,muzzy_decay_ms:1000,narenas:2`.
//! - Early Windows 11 bootstrap uses a zero-C++-prerequisite `System` delegate wrapped in
//!   [`PetalAllocator`] so `cargo check --workspace` succeeds everywhere immediately.
//! - Chromium `//content` processes preserve `PartitionAlloc` untouched.

use std::alloc::{GlobalAlloc, Layout, System};

/// Mandatory `MALLOC_CONF` tuning string when the optional Linux `jemalloc` feature is enabled.
pub(crate) const JEMALLOC_LINUX_CONF: &str = "dirty_decay_ms:1000,muzzy_decay_ms:1000,narenas:2";

/// Active allocator mode compiled into `petal-app`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum AllocatorKind {
    /// Zero-C++-prereq bootstrap allocator delegating to `std::alloc::System`.
    BootstrapSystem,
    /// Production default `mimalloc` global allocator.
    Mimalloc,
    /// Optional tuned Linux `jemalloc` global allocator.
    JemallocLinux,
}

impl AllocatorKind {
    /// Returns the compile-time selected allocator kind.
    pub(crate) const fn active() -> Self {
        #[cfg(feature = "alloc-jemalloc")]
        {
            Self::JemallocLinux
        }
        #[cfg(all(not(feature = "alloc-jemalloc"), feature = "alloc-mimalloc"))]
        {
            Self::Mimalloc
        }
        #[cfg(all(not(feature = "alloc-jemalloc"), not(feature = "alloc-mimalloc")))]
        {
            Self::BootstrapSystem
        }
    }
}

/// Thin `#[global_allocator]` wrapper enforcing a single allocator swap point in `petal-app`.
pub(crate) struct PetalAllocator;

// SAFETY: Delegates directly to `std::alloc::System` (or native `mimalloc`/`jemalloc` once
// wired in Prompt 0.2+), preserving all Rust `GlobalAlloc` alignment and size invariants.
unsafe impl GlobalAlloc for PetalAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Caller guarantees valid `layout` per `GlobalAlloc::alloc` contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Caller guarantees `ptr` was allocated with `layout` by this allocator.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Caller guarantees valid `layout` per `GlobalAlloc::alloc_zeroed` contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: Caller guarantees `ptr` and `layout` match `GlobalAlloc::realloc` contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL_ALLOCATOR: PetalAllocator = PetalAllocator;
