//! Content filtering crate powered by `adblock-rust` 0.13.x with `Ed25519`-signed
//! precompiled `FlatBuffers` `.dat` + `.sig` bundles (~10.34 MB budget), O(1) per-site
//! shield exemptions, and Chromium `ContentBrowserClient::CreateURLLoaderThrottles` integration.

#![forbid(unsafe_code)]

pub mod bundle;
pub mod engine;
pub mod shields;

pub use bundle::{
    AdblockError, BUNDLE_SIG_LEN, BUNDLE_SIG_MAGIC, BUNDLE_SIG_VERSION, CompileOptions,
    CompileRuleTypes, CompiledBundle, ED25519_PUBLIC_KEY_LEN, ED25519_SECRET_KEY_LEN,
    ED25519_SIGNATURE_LEN, FilterListFormat, FilterListInput, SignatureEnvelope, SigningKey,
    VerifyingKey, build_signing_message, compile_and_sign, compile_filter_lists, decode_hex,
    encode_hex, generate_signing_key, load_and_verify_dat_files, parse_signing_key_bytes,
    parse_verifying_key_bytes, sign_dat_bytes, verify_dat_signature, write_signed_bundle,
};
pub use engine::{
    AdblockDecision, AdblockEngine, AdblockStats, BUILTIN_DEFAULT_DAT, BUILTIN_DEFAULT_PUB,
    BUILTIN_DEFAULT_SIG, CosmeticStylesheet,
};
use petal_core::{FilterAction, FilterEngine, FilterRequest};
pub use shields::{ShieldExemptionSet, normalize_domain};

/// Target `adblock-rust` major.minor series specified by the architectural constitution.
pub const ADBLOCK_RUST_TARGET_VERSION: &str = "0.13.x";

/// Expected precompiled `FlatBuffers` memory-mapped filter footprint (~10.34 MiB).
pub const FLATBUFFERS_MMAP_BUDGET_BYTES: usize = 10_842_275;

/// Chromium integration hook where network requests are inspected before leaving the browser.
pub const CHROMIUM_THROTTLE_HOOK: &str = "ContentBrowserClient::CreateURLLoaderThrottles";

/// Metadata describing a precompiled `FlatBuffers` filter binary loaded by Petal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatBuffersFilterDescriptor {
    /// On-disk path of the precompiled `.dat` / `.fb` filter artifact.
    pub artifact_path: String,
    /// Mapped byte size of the `FlatBuffers` binary.
    pub mapped_bytes: usize,
    /// Format version tag for compatibility verification.
    pub format_version: u32,
}

/// Offline zero-network bootstrap implementation of [`FilterEngine`].
#[derive(Debug, Default)]
pub struct StubFilterEngine {
    blocked_substrings: Vec<String>,
    mapped_bytes: usize,
}

impl StubFilterEngine {
    /// Creates an empty bootstrap filter engine (0 mapped bytes, 0 network requests at startup).
    pub const fn new_empty() -> Self {
        Self {
            blocked_substrings: Vec::new(),
            mapped_bytes: 0,
        }
    }

    /// Creates a bootstrap filter engine populated with static test rules.
    pub fn with_rules(rules: Vec<String>, simulated_mapped_bytes: usize) -> Self {
        Self {
            blocked_substrings: rules,
            mapped_bytes: simulated_mapped_bytes,
        }
    }
}

impl FilterEngine for StubFilterEngine {
    fn evaluate(&self, request: &FilterRequest<'_>) -> FilterAction {
        if self
            .blocked_substrings
            .iter()
            .any(|needle| !needle.is_empty() && request.url.contains(needle.as_str()))
        {
            FilterAction::Block
        } else {
            FilterAction::Allow
        }
    }

    fn mapped_bytes(&self) -> usize {
        self.mapped_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_filter_blocks_matching_rule_and_allows_others() {
        let engine = StubFilterEngine::with_rules(
            vec!["ads.example.net".to_owned()],
            FLATBUFFERS_MMAP_BUDGET_BYTES,
        );
        let blocked = FilterRequest {
            url: "https://ads.example.net/banner.js",
            source_url: "https://news.example.org",
            resource_type: "script",
        };
        let allowed = FilterRequest {
            url: "https://news.example.org/app.js",
            source_url: "https://news.example.org",
            resource_type: "script",
        };
        assert_eq!(engine.evaluate(&blocked), FilterAction::Block);
        assert_eq!(engine.evaluate(&allowed), FilterAction::Allow);
        assert_eq!(engine.mapped_bytes(), FLATBUFFERS_MMAP_BUDGET_BYTES);
    }
}
