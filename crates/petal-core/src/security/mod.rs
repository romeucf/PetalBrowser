//! Security primitives for Petal Browser: pure-Rust `SHA-256`/`SHA-512`, `RFC 8032`
//! `Ed25519` verification, and compact delta-encoded `Safe Browsing v4` anti-phishing prefixes.

pub mod anti_phishing;
pub mod ed25519;
pub mod sha256;

pub use anti_phishing::{
    AntiPhishingError, CanonicalUrl, LOCAL_PREFIX_DB_MAGIC, LOCAL_PREFIX_DB_VERSION, LocalPrefixDb,
    PREFIX_BLOCK_SIZE, UrlSafetyVerdict, canonicalize_url, expand_host_path_expressions,
    expression_prefix_u32,
};
pub use ed25519::{ed25519_public_key_from_seed, ed25519_sign, ed25519_verify_strict};
pub use sha256::{Sha256, Sha512, hex_encode, sha256, sha256_prefix_u32, sha512};
