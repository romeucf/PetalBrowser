//! Tier 1 plugin runtime and userscript URL scope checks.
#![forbid(unsafe_code)]

mod memory;
mod request_path;
mod runtime;
mod userscript;

pub use memory::{MemoryError, MemoryGuard, ValidatedWasm, WASM_PAGE_BYTES};
pub use runtime::{PluginError, Tier1PluginManager};
pub use userscript::{Activation, MatchPattern, PatternError, RunMode, UserscriptRules};
