use std::sync::{Mutex, MutexGuard, TryLockError};

use wamr_rust_sdk::{instance::Instance, module::Module, runtime::Runtime};

use super::PluginError;
use crate::ValidatedWasm;

static RUNTIME_OWNER: Mutex<()> = Mutex::new(());
const STACK_BYTES: u32 = 64 * 1024;

pub(super) struct WamrRuntime {
    runtime: Runtime,
    // Field order keeps the owner lock held through WAMR teardown.
    _owner: MutexGuard<'static, ()>,
}

impl WamrRuntime {
    pub(super) fn new() -> Result<Self, PluginError> {
        let owner = match RUNTIME_OWNER.try_lock() {
            Ok(owner) => owner,
            Err(TryLockError::Poisoned(error)) => error.into_inner(),
            Err(TryLockError::WouldBlock) => return Err(PluginError::RuntimeInUse),
        };
        let runtime = Runtime::builder()
            .use_system_allocator()
            .run_as_interpreter()
            .build()
            .map_err(|error| PluginError::Native(error.to_string()))?;
        Ok(Self {
            runtime,
            _owner: owner,
        })
    }

    pub(super) fn instantiate(&self, validated: &ValidatedWasm<'_>) -> Result<(), PluginError> {
        let bytes = validated.as_bytes();
        let image = bundled_aot(bytes).unwrap_or(bytes);
        u32::try_from(image.len())
            .map_err(|_| PluginError::Native("module exceeds WAMR's input size".into()))?;
        let module = Module::from_vec(&self.runtime, image.to_vec(), "petal-tier1")
            .map_err(|error| PluginError::Native(error.to_string()))?;
        let _instance = Instance::new_with_args(&self.runtime, &module, STACK_BYTES, 0)
            .map_err(|error| PluginError::Native(error.to_string()))?;
        Ok(())
    }
}

fn bundled_aot(bytes: &[u8]) -> Option<&'static [u8]> {
    // The build controls the provenance of both artifacts. Plugin bytes can
    // select this image only by matching the validated source module exactly.
    BUNDLED_AOT
        .filter(|(wasm, _)| *wasm == bytes)
        .map(|(_, aot)| aot)
}

const BUNDLED_AOT: Option<(&[u8], &[u8])> = include!(concat!(env!("OUT_DIR"), "/bundled_aot.rs"));

#[cfg(all(test, petal_bundled_aot))]
mod tests {
    use super::{BUNDLED_AOT, bundled_aot};
    use crate::Tier1PluginManager;

    #[test]
    fn loads_the_build_owned_aot_only_for_its_validated_wasm() {
        let (wasm, aot) = BUNDLED_AOT.expect("build configured an AOT fixture");
        assert_eq!(bundled_aot(wasm), Some(aot));
        assert_eq!(bundled_aot(aot), None);
        let mut manager = Tier1PluginManager::default();
        manager.set_enabled_plugins(1);
        manager.instantiate(wasm).unwrap();
        assert!(manager.is_runtime_initialized());
    }
}
