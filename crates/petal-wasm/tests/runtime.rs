//! Tests the optional runtime lifecycle and validation ordering.
use petal_wasm::{MemoryError, PluginError, Tier1PluginManager};

#[test]
fn remains_dormant_until_a_valid_enabled_plugin_needs_wamr() {
    let mut manager = Tier1PluginManager::default();
    assert!(!manager.is_runtime_initialized());
    assert!(matches!(
        manager.instantiate(b"invalid"),
        Err(PluginError::Disabled)
    ));
    manager.set_enabled_plugins(1);
    assert!(matches!(
        manager.instantiate(b"invalid"),
        Err(PluginError::Validation(MemoryError::InvalidWasm(_)))
    ));
    assert!(!manager.is_runtime_initialized());

    let oversized = wat::parse_str("(module (memory 0 129))").unwrap();
    assert!(matches!(
        manager.instantiate(&oversized),
        Err(PluginError::Validation(MemoryError::LimitExceeded { .. }))
    ));
    assert!(!manager.is_runtime_initialized());

    let wasm = wat::parse_str("(module (memory 1 2))").unwrap();
    #[cfg(feature = "wamr-native")]
    {
        manager.instantiate(&wasm).unwrap();
        assert!(manager.is_runtime_initialized());
        let mut other = Tier1PluginManager::default();
        other.set_enabled_plugins(1);
        assert!(matches!(
            other.instantiate(&wasm),
            Err(PluginError::RuntimeInUse)
        ));
        manager.set_enabled_plugins(0);
        assert!(!manager.is_runtime_initialized());
        other.instantiate(&wasm).unwrap();
        assert!(other.is_runtime_initialized());
    }
    #[cfg(not(feature = "wamr-native"))]
    assert!(matches!(
        manager.instantiate(&wasm),
        Err(PluginError::NativeUnavailable)
    ));

    manager.set_enabled_plugins(0);
    assert!(!manager.is_runtime_initialized());
    assert!(matches!(
        manager.instantiate(&wasm),
        Err(PluginError::Disabled)
    ));
}
