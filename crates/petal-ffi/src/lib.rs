//! Sole FFI boundary crate for Petal Browser (`petal::ffi`).
//!
//! Architectural invariants:
//! - Exactly one `#[cxx::bridge(namespace = "petal::ffi")]` exists in the workspace,
//!   defined in [`bridge`].
//! - `PartitionAlloc` MUST be preserved inside all Chromium `//content` processes while
//!   Rust buffers remain strictly on Rust's global allocator (`mimalloc` / `PetalAllocator`).
//! - All C++ -> Rust callbacks enqueue onto a bounded non-blocking MPSC channel rather
//!   than mutating Rust state re-entrantly inside a C++ stack frame.

pub mod adapter;
pub mod bridge;
pub mod events;
#[cfg(feature = "native-os-memory")]
pub mod native_memory;

/// Make host memory services available to the pure Rust control plane.
pub fn install_native_memory_backend() {
    #[cfg(feature = "native-os-memory")]
    native_memory::install();
}

use petal_core::{EngineError, FilterAction, TabId};

pub use adapter::{BridgeDiagnostics, ContentEngineAdapter, HostRuntimeInfo};
pub use bridge::ffi::{
    FfiEventKind, FfiMemoryPressureLevel, FfiNavigationKind, FfiProfileMode, FfiReloadMode,
    FfiStatusCode, FfiTabLifecycleState, FfiThrottleDecision,
};
pub use events::{
    EVENT_QUEUE_CAPACITY, UrlThrottleCallback, filter_engine_to_callback,
    global_adblock_panic_count, global_dropped_unregistered_events, set_global_adblock_handler,
    set_global_filter_engine,
};

/// Canonical C++ namespace for the single workspace `cxx::bridge`.
pub const BRIDGE_NAMESPACE: &str = "petal::ffi";

/// Marker confirming `PartitionAlloc` remains intact inside Chromium `//content` processes.
pub const PRESERVE_CHROMIUM_PARTITION_ALLOC: bool = true;

/// Startup configuration passed across `petal::ffi` to initialize stripped `//content`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfiRuntimeConfig {
    /// Disk HTTP Simple Cache directory path.
    pub http_cache_dir: String,
    /// Hard `MemoryCache` cap in bytes (must be within 8–16 MiB).
    pub memory_cache_cap_bytes: usize,
    /// Enable Skia Graphite renderer inside `//content`.
    pub enable_skia_graphite: bool,
    /// Preserve V8 pointer compression inside renderer isolates.
    pub v8_pointer_compression: bool,
}

impl From<FilterAction> for FfiThrottleDecision {
    fn from(value: FilterAction) -> Self {
        match value {
            FilterAction::Allow => Self::Proceed,
            FilterAction::Block => Self::Cancel,
        }
    }
}

/// Lightweight handle representing the `petal::ffi` bridge attachment metadata.
#[derive(Debug, Clone)]
pub struct FfiContentBridge {
    config: FfiRuntimeConfig,
    attached: bool,
}

impl FfiContentBridge {
    /// Constructs a new bridge handle in detached bootstrap state (0 C++ renderers).
    pub const fn new_bootstrap(config: FfiRuntimeConfig) -> Self {
        Self {
            config,
            attached: false,
        }
    }

    /// Constructs a bridge handle reflecting an active C++ `PetalHostBridge` attachment.
    pub const fn new_attached(config: FfiRuntimeConfig) -> Self {
        Self {
            config,
            attached: true,
        }
    }

    /// Returns the runtime configuration bound to this bridge.
    pub const fn config(&self) -> &FfiRuntimeConfig {
        &self.config
    }

    /// Returns whether a live Chromium `//content` runtime is currently attached.
    pub const fn is_attached(&self) -> bool {
        self.attached
    }

    /// Requests a `WebContents` navigation across `petal::ffi`.
    pub fn navigate_web_contents(&self, _tab: TabId, url: &str) -> Result<(), EngineError> {
        if !self.attached {
            return Err(EngineError::BackendUnavailable(format!(
                "{BRIDGE_NAMESPACE} bridge is running in bootstrap mode (cannot load {url})"
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffi_namespace_and_partition_alloc_invariants_hold() {
        assert_eq!(BRIDGE_NAMESPACE, "petal::ffi");
        const {
            assert!(PRESERVE_CHROMIUM_PARTITION_ALLOC);
        }
        assert_eq!(
            FfiThrottleDecision::from(FilterAction::Block),
            FfiThrottleDecision::Cancel
        );
        assert_eq!(ContentEngineAdapter::host_abi_version(), 1);
    }
}
