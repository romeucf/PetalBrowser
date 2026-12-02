//! Windows STA browsing adapter.
#![cfg(windows)]
mod filter;
pub use filter::{ResourcePolicy, with_mapped_filter_bundle};
mod adapter;
mod autofill;
mod memory;
mod shutdown;
pub use adapter::*;
