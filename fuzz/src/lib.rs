//! Parser entry points shared with the stable corpus tests.

#![forbid(unsafe_code)]

use petal_core::extensions::{CompatibilityReport, SupportedMv3ApiRegistry};
use petal_core::{
    LocalPrefixDb, UrlSafetyVerdict, apply_delta_patch, expand_host_path_expressions,
};

const DELTA_BASE: &[u8] = b"Petal synthetic base";

/// Inspect an MV3 manifest with the production compatibility registry.
pub fn mv3_manifest(data: &[u8]) -> Option<CompatibilityReport> {
    let text = std::str::from_utf8(data).ok()?;
    let report = SupportedMv3ApiRegistry::phase4_target()
        .inspect(text)
        .ok()?;
    assert!(!report.version.is_empty());
    assert!(
        report
            .unsupported
            .windows(2)
            .all(|warnings| { warnings[0].capability < warnings[1].capability })
    );
    Some(report)
}

/// Expand production anti-phishing lookup keys for a URL.
pub fn url_canonicalization(data: &[u8]) -> Vec<String> {
    let Ok(url) = std::str::from_utf8(data) else {
        return Vec::new();
    };
    let expressions = expand_host_path_expressions(url);
    assert!(expressions.iter().all(|expression| !expression.is_empty()));
    expressions
}

/// Validate a local prefix database and exercise lookups in its compressed blocks.
pub fn prefix_database(data: &[u8]) -> Option<UrlSafetyVerdict> {
    let db = LocalPrefixDb::from_bytes(data).ok()?;
    assert_eq!(db.as_bytes(), data);
    let _ = db.contains_prefix(0);
    let _ = db.contains_prefix(u32::MAX);
    Some(db.check_url("https://example.invalid/test"))
}

/// Apply the same parser as the signed updater using a fixed synthetic base.
pub fn update_delta(data: &[u8]) -> Option<Vec<u8>> {
    apply_delta_patch(DELTA_BASE, data).ok()
}
