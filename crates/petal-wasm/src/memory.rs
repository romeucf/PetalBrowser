use std::fmt;

use wasmparser::{Encoding, ExternalKind, Parser, Payload, Validator, WasmFeatures};

/// Standard WebAssembly linear-memory page size in bytes.
pub const WASM_PAGE_BYTES: u64 = 65_536;

/// A validation or linear-memory policy failure.
#[derive(Debug, PartialEq, Eq)]
pub enum MemoryError {
    /// The input is malformed or uses features outside Tier 1.
    InvalidWasm(String),
    /// Only core WebAssembly modules can run.
    NotCoreModule,
    /// Tier 1 modules have no imports.
    ImportsUnsupported,
    /// Instantiation must have no implicit call into guest code.
    StartUnsupported,
    /// WAMR invokes this named export during instantiation.
    InstantiationHook,
    /// Linear memory needs an explicit maximum.
    MissingMaximum,
    /// The declared maximum exceeds the configured whole-page budget.
    LimitExceeded {
        /// Declared maximum in pages.
        maximum_pages: u64,
        /// Allowed maximum in pages.
        allowed_pages: u64,
    },
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidWasm(message) => write!(f, "invalid Wasm: {message}"),
            Self::NotCoreModule => f.write_str("expected a core Wasm module"),
            Self::ImportsUnsupported => f.write_str("Tier 1 plugins cannot import host resources"),
            Self::StartUnsupported => f.write_str("Tier 1 plugins cannot declare a start function"),
            Self::InstantiationHook => {
                f.write_str("Tier 1 plugins cannot export a WAMR instantiation hook")
            }
            Self::MissingMaximum => f.write_str("linear memory requires an explicit maximum"),
            Self::LimitExceeded {
                maximum_pages,
                allowed_pages,
            } => {
                write!(
                    f,
                    "linear memory declares {maximum_pages} pages, limit is {allowed_pages}"
                )
            }
        }
    }
}

impl std::error::Error for MemoryError {}

impl From<wasmparser::BinaryReaderError> for MemoryError {
    fn from(error: wasmparser::BinaryReaderError) -> Self {
        Self::InvalidWasm(error.to_string())
    }
}

/// Pre-instantiation policy for standalone core Wasm with at most one 32-bit memory.
#[derive(Debug, Clone, Copy)]
pub struct MemoryGuard {
    allowed_pages: u64,
}

impl Default for MemoryGuard {
    fn default() -> Self {
        Self::new(8 * 1024 * 1024)
    }
}

impl MemoryGuard {
    /// Set a byte budget, rounded down to whole WebAssembly pages.
    pub const fn new(maximum_bytes: u64) -> Self {
        Self {
            allowed_pages: maximum_bytes / WASM_PAGE_BYTES,
        }
    }

    /// Check the module and its declared limits before any native runtime call.
    pub fn validate(self, bytes: &[u8]) -> Result<ValidatedWasm<'_>, MemoryError> {
        for payload in Parser::new(0).parse_all(bytes) {
            match payload? {
                Payload::Version { encoding, .. } if encoding != Encoding::Module => {
                    return Err(MemoryError::NotCoreModule);
                }
                Payload::ImportSection(imports) if imports.count() != 0 => {
                    return Err(MemoryError::ImportsUnsupported);
                }
                Payload::StartSection { .. } => return Err(MemoryError::StartUnsupported),
                Payload::ExportSection(exports) => {
                    for export in exports {
                        let export = export?;
                        if export.kind == ExternalKind::Func
                            && matches!(export.name, "__post_instantiate" | "__wasm_call_ctors")
                        {
                            return Err(MemoryError::InstantiationHook);
                        }
                    }
                }
                Payload::MemorySection(memories) => {
                    for memory in memories {
                        let maximum_pages = memory?.maximum.ok_or(MemoryError::MissingMaximum)?;
                        if maximum_pages > self.allowed_pages {
                            return Err(MemoryError::LimitExceeded {
                                maximum_pages,
                                allowed_pages: self.allowed_pages,
                            });
                        }
                    }
                }
                _ => {}
            }
        }

        let features = WasmFeatures::WASM1
            | WasmFeatures::SIGN_EXTENSION
            | WasmFeatures::SATURATING_FLOAT_TO_INT
            | WasmFeatures::BULK_MEMORY;
        Validator::new_with_features(features).validate_all(bytes)?;
        Ok(ValidatedWasm(bytes))
    }
}

/// A borrow of the exact bytes accepted by a memory guard.
#[derive(Debug)]
pub struct ValidatedWasm<'a>(&'a [u8]);

impl<'a> ValidatedWasm<'a> {
    /// Access the original, fully validated Wasm bytecode.
    pub const fn as_bytes(&self) -> &'a [u8] {
        self.0
    }
}
