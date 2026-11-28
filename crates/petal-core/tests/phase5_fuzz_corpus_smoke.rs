//! Deterministic parser corpus replay using the same code as nightly fuzzing.

#[path = "../../../fuzz/src/lib.rs"]
pub mod targets;

#[test]
fn mv3_manifest_corpus() {
    let good = include_bytes!("../../../fuzz/corpus/mv3_manifest/active-tab.json");
    let duplicate = include_bytes!("../../../fuzz/corpus/mv3_manifest/duplicate-key.json");
    assert!(targets::mv3_manifest(good).unwrap().unsupported.is_empty());
    assert!(targets::mv3_manifest(duplicate).is_none());
    println!("MV3 manifest corpus: accepted valid activeTab and rejected duplicate keys");
}

#[test]
fn url_canonicalization_corpus() {
    let good = include_bytes!("../../../fuzz/corpus/url_canonicalization/normalized.txt");
    let non_web = include_bytes!("../../../fuzz/corpus/url_canonicalization/non-web-scheme.txt");
    assert!(
        targets::url_canonicalization(good)
            .iter()
            .any(|key| key == "example.invalid/test")
    );
    assert!(targets::url_canonicalization(non_web).is_empty());
    println!("URL corpus: normalized the HTTPS seed and rejected the file scheme");
}

#[test]
fn prefix_database_corpus() {
    let good = include_bytes!("../../../fuzz/corpus/prefix_database/known-prefix.ppdb");
    let truncated = include_bytes!("../../../fuzz/corpus/prefix_database/truncated.ppdb");
    assert!(matches!(
        targets::prefix_database(good),
        Some(petal_core::UrlSafetyVerdict::PrefixMatch { .. })
    ));
    assert!(targets::prefix_database(truncated).is_none());
    println!("Prefix DB corpus: found the known prefix and rejected a truncated header");
}

#[test]
fn update_delta_corpus() {
    let good = include_bytes!("../../../fuzz/corpus/update_delta/copy-insert.ptdp");
    let overrun = include_bytes!("../../../fuzz/corpus/update_delta/length-mismatch.ptdp");
    assert_eq!(targets::update_delta(good).unwrap(), b"Petal changed");
    assert!(targets::update_delta(overrun).is_none());
    println!("Delta corpus: applied copy and insert and rejected output past the declared size");
}
