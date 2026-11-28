//! MV3 manifest inspection and thread-local extension lifecycle policy.
#![forbid(unsafe_code)]

mod json;
mod lifecycle;
mod manifest;

pub use lifecycle::{DEFAULT_IDLE_TIMEOUT, ExtensionLifecycle, WorkerStop};
pub use manifest::{
    CapabilityWarning, CompatibilityReport, ManifestError, SupportedMv3ApiRegistry,
};
