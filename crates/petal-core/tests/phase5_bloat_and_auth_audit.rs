//! Phase 5 Section 5C and authorization acceptance checks.

use petal_core::extensions::{ExtensionLifecycle, SupportedMv3ApiRegistry};
use petal_core::{
    BloatFeature, SignedDeltaUpdater, SignedUpdateManifest, TabId, UpdateManifest, UpdaterError,
    create_delta_patch, ed25519_public_key_from_seed, ensure_feature_allowed, sha256,
};

#[test]
fn section_5c_rejects_each_feature_category() {
    use BloatFeature::{
        BackgroundProcessesOrStartupBoost, BuiltInVpnOrSocialSidebar, CloudSyncOrAccounts,
        CryptoWeb3Rewards, HeavyWebUiSettingsOrPrintPreview, LocalLlmOrAiSidebar,
        NewsFeedsOrSponsoredNtp, PrivacySandbox, SpeculativePreloading, TelemetryOrFieldTrials,
    };

    for feature in [
        LocalLlmOrAiSidebar,
        CryptoWeb3Rewards,
        CloudSyncOrAccounts,
        TelemetryOrFieldTrials,
        SpeculativePreloading,
        NewsFeedsOrSponsoredNtp,
        BuiltInVpnOrSocialSidebar,
        BackgroundProcessesOrStartupBoost,
        PrivacySandbox,
        HeavyWebUiSettingsOrPrintPreview,
    ] {
        assert_eq!(
            ensure_feature_allowed(feature)
                .unwrap_err()
                .forbidden_feature,
            feature
        );
    }
    println!("Section 5C: all 10 forbidden categories rejected");
}

#[test]
fn extension_identity_is_unavailable_and_page_grants_are_document_scoped() {
    let report = SupportedMv3ApiRegistry::phase4_target()
        .inspect(concat!(
            r#"{"manifest_version":3,"name":"Audit fixture","version":"1","#,
            r#""permissions":["activeTab","identity"],"oauth2":{"client_id":"synthetic"}}"#,
        ))
        .unwrap();
    assert_eq!(
        report
            .unsupported
            .iter()
            .map(|warning| warning.capability.as_str())
            .collect::<Vec<_>>(),
        ["identity", "oauth2"]
    );

    let mut policy = ExtensionLifecycle::default();
    let tab = TabId::new(1);
    assert!(policy.synchronize(["fixture"]));
    assert!(!policy.can_access_page("fixture", tab, 1, "https://example.invalid"));
    assert!(policy.grant_on_click("fixture", tab, 1, "https://example.invalid"));
    assert!(policy.can_access_page("fixture", tab, 1, "https://example.invalid"));
    assert!(!policy.can_access_page("fixture", tab, 1, "https://other.invalid"));
    policy.navigation_committed(tab, 2, Some("https://example.invalid"));
    assert!(policy.can_access_page("fixture", tab, 2, "https://example.invalid"));
    assert!(!policy.can_access_page("fixture", tab, 1, "https://example.invalid"));
    policy.navigation_committed(tab, 3, Some("https://other.invalid"));
    assert!(!policy.can_access_page("fixture", tab, 3, "https://other.invalid"));
    println!(
        "Extension authorization: identity and OAuth2 warned, cross-origin navigation revoked grant"
    );
}

#[test]
fn only_the_pinned_signer_can_authorize_an_intact_delta() {
    let seed = [17; 32];
    let base = b"existing build";
    let target = b"new verified build";
    let patch = create_delta_patch(base, target);
    let manifest = UpdateManifest {
        version: "0.2.0".into(),
        channel: "stable".into(),
        base_sha256: sha256(base),
        patch_sha256: sha256(&patch),
        target_sha256: sha256(target),
        target_size_bytes: u64::try_from(target.len()).unwrap(),
    };
    let updater = SignedDeltaUpdater::new(ed25519_public_key_from_seed(&seed));
    let signed = SignedUpdateManifest::sign_with_seed(manifest.clone(), &seed);
    assert_eq!(
        updater
            .verify_and_apply_in_memory(&signed, base, &patch)
            .unwrap(),
        target
    );

    let foreign = SignedUpdateManifest::sign_with_seed(manifest, &[19; 32]);
    assert_eq!(
        updater.verify_and_apply_in_memory(&foreign, base, &patch),
        Err(UpdaterError::InvalidManifestSignature)
    );
    let mut altered = signed.clone();
    altered.manifest.channel = "other".into();
    assert_eq!(
        updater.verify_manifest_signature(&altered),
        Err(UpdaterError::InvalidManifestSignature)
    );
    assert!(matches!(
        updater.verify_and_apply_in_memory(&signed, base, b"damaged patch"),
        Err(UpdaterError::PatchSha256Mismatch { .. })
    ));
    println!("Update authorization: verified pinned signer, rejected foreign signer and tampering");
}
