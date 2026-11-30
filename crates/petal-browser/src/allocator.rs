//! Global allocator configuration and same-thread discipline wiring for `petal-browser`.
//!
//! Production invariants:
//! - Default production allocator: `mimalloc` (`alloc-mimalloc`).
//! - Optional tuned Linux allocator: `jemalloc` (`alloc-jemalloc`) with
//!   `dirty_decay_ms:1000,muzzy_decay_ms:1000,narenas:2`.
//! - Early Windows 11 bootstrap delegates to `std::alloc::System` via [`PetalAllocator`] so
//!   `cargo check --workspace` and `cargo test -p petal-browser` run with zero C++ prerequisites.
//! - Chromium `//content` processes preserve `PartitionAlloc` untouched.

#[cfg(all(feature = "alloc-mimalloc", not(feature = "alloc-jemalloc")))]
use mimalloc::MiMalloc as InnerAllocator;
#[cfg(any(not(feature = "alloc-mimalloc"), feature = "alloc-jemalloc"))]
use std::alloc::System as InnerAllocator;
use std::alloc::{GlobalAlloc, Layout};

/// Mandatory `MALLOC_CONF` tuning string when the optional Linux `jemalloc` feature is enabled.
pub const JEMALLOC_LINUX_CONF: &str = "dirty_decay_ms:1000,muzzy_decay_ms:1000,narenas:2";

/// Active allocator mode compiled into `petal-browser`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllocatorKind {
    /// Zero-C++-prereq bootstrap allocator delegating to `std::alloc::System`.
    BootstrapSystem,
    /// Production default `mimalloc` global allocator.
    Mimalloc,
    /// Optional tuned Linux `jemalloc` global allocator.
    JemallocLinux,
}

impl AllocatorKind {
    /// Returns the compile-time selected allocator kind.
    pub const fn active() -> Self {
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

    /// Returns a concise identifier suitable for `--version` output.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BootstrapSystem => "bootstrap-system(mimalloc-ready)",
            Self::Mimalloc => "mimalloc",
            Self::JemallocLinux => "jemalloc-linux",
        }
    }
}

/// Thin `#[global_allocator]` wrapper providing a single allocator swap point in `petal-browser`.
pub struct PetalAllocator;

// SAFETY: Every operation delegates to the same allocator with the original pointer and layout.
unsafe impl GlobalAlloc for PetalAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Caller upholds `GlobalAlloc::alloc` preconditions.
        unsafe { InnerAllocator.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Caller upholds `GlobalAlloc::dealloc` preconditions.
        unsafe { InnerAllocator.dealloc(ptr, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Caller upholds `GlobalAlloc::alloc_zeroed` preconditions.
        unsafe { InnerAllocator.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: Caller upholds `GlobalAlloc::realloc` preconditions.
        unsafe { InnerAllocator.realloc(ptr, layout, new_size) }
    }
}

/// Collect deferred frees on the calling control-plane thread.
pub fn collect_idle() {
    #[cfg(all(feature = "alloc-mimalloc", not(feature = "alloc-jemalloc")))]
    unsafe {
        libmimalloc_sys::mi_collect(false);
    }
}
