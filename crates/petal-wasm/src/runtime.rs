use std::fmt;

use crate::{MemoryError, MemoryGuard};

#[cfg(feature = "wamr-native")]
mod native;

#[cfg(feature = "wamr-native")]
use native::WamrRuntime;

#[cfg(not(feature = "wamr-native"))]
enum WamrRuntime {}

/// A Tier 1 plugin could not be instantiated.
#[derive(Debug)]
pub enum PluginError {
    /// The plugin did not pass WebAssembly validation.
    Validation(MemoryError),
    /// No plugins are enabled.
    Disabled,
    /// The binary was built without native WAMR.
    NativeUnavailable,
    /// The process-wide WAMR runtime is already owned by another manager.
    RuntimeInUse,
    /// WAMR could not initialize, load, or instantiate the module.
    Native(String),
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(error) => write!(f, "{error}"),
            Self::Disabled => f.write_str("no Tier 1 plugins are enabled"),
            Self::NativeUnavailable => f.write_str("wamr-native was not enabled"),
            Self::RuntimeInUse => f.write_str("another plugin manager owns WAMR"),
            Self::Native(message) => write!(f, "WAMR: {message}"),
        }
    }
}

impl std::error::Error for PluginError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Validation(error) => Some(error),
            _ => None,
        }
    }
}

/// Thread-local owner for the optional process-wide Tier 1 runtime.
#[derive(Default)]
pub struct Tier1PluginManager {
    enabled_plugins: usize,
    memory_guard: MemoryGuard,
    runtime: Option<WamrRuntime>,
}

impl Tier1PluginManager {
    /// Create a dormant manager with a per-module memory policy.
    pub const fn new(memory_guard: MemoryGuard) -> Self {
        Self {
            enabled_plugins: 0,
            memory_guard,
            runtime: None,
        }
    }

    /// Update the count from the browser's authorized plugin registry.
    ///
    /// The runtime starts on the first validated instantiation. Removing the
    /// last enabled plugin destroys it immediately.
    pub fn set_enabled_plugins(&mut self, count: usize) {
        self.enabled_plugins = count;
        if count == 0 {
            self.runtime = None;
        }
    }

    /// Whether this manager currently owns an initialized native runtime.
    pub const fn is_runtime_initialized(&self) -> bool {
        self.runtime.is_some()
    }

    /// Validate and instantiate an enabled plugin, then release the instance.
    ///
    /// Callers supply bytes selected from the authorized plugin registry.
    pub fn instantiate(&mut self, bytes: &[u8]) -> Result<(), PluginError> {
        if self.enabled_plugins == 0 {
            return Err(PluginError::Disabled);
        }
        let validated = self
            .memory_guard
            .validate(bytes)
            .map_err(PluginError::Validation)?;
        #[cfg(feature = "wamr-native")]
        {
            if let Some(runtime) = &self.runtime {
                return runtime.instantiate(&validated);
            }
            let runtime = WamrRuntime::new()?;
            runtime.instantiate(&validated)?;
            self.runtime = Some(runtime);
            Ok(())
        }
        #[cfg(not(feature = "wamr-native"))]
        {
            let _ = validated;
            Err(PluginError::NativeUnavailable)
        }
    }
}
