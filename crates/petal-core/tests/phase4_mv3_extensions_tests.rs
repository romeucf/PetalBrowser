//! Regression coverage for Phase 4 MV3 policy and package fixtures.

use petal_core::extensions::{ExtensionLifecycle, ManifestError, SupportedMv3ApiRegistry};
use petal_core::{LifecycleInstant, TabId};

const OLDER_PASSWORD_MANAGER_SCOPE: &str = include_str!("fixtures/mv3/password-manager-scope.json");
const UNSUPPORTED: &str = include_str!("fixtures/mv3/unsupported-chrome-apis.json");

#[test]
fn zero_enabled_extensions_keeps_policy_dormant() {
    let mut policy = ExtensionLifecycle::default();
    assert!(!policy.runtime_needed());
    assert!(!policy.synchronize([]));
    assert!(
        policy
            .sweep_idle(LifecycleInstant::from_secs(200))
            .is_empty()
    );
    assert!(policy.synchronize(["first"]));
    assert!(policy.runtime_needed());
    assert!(!policy.synchronize([]));
    assert!(!policy.runtime_needed());
    assert!(!policy.grant_on_click("first", TabId::new(1), 4, "https://example.com"));
}

#[test]
fn host_access_uses_clicked_profile_tab_document_and_origin() {
    let mut policy = ExtensionLifecycle::default();
    let tab = TabId::new(1);
    let sibling = TabId::new(2);
    let origin = "https://example.com";
    let other = "https://other.example";
    assert!(policy.synchronize(["one", "two"]));
    assert!(!policy.can_access_page("one", tab, 21, origin));
    assert!(!policy.grant_on_click("unknown", tab, 21, origin));
    assert!(!policy.grant_on_click("one", tab, 21, "chrome://settings"));
    assert!(policy.grant_on_click("one", tab, 21, origin));
    assert!(policy.can_access_page("one", tab, 21, origin));
    assert!(!policy.can_access_page("two", tab, 21, origin));
    assert!(!policy.can_access_page("one", sibling, 21, origin));
    assert!(!policy.can_access_page("one", tab, 21, other));
    policy.navigation_committed(tab, 22, Some(origin));
    assert!(policy.can_access_page("one", tab, 22, origin));
    assert!(!policy.can_access_page("one", tab, 21, origin));
    policy.navigation_committed(tab, 23, Some(other));
    policy.navigation_committed(tab, 24, Some(origin));
    assert!(!policy.can_access_page("one", tab, 24, origin));
    assert!(policy.grant_on_click("one", tab, 24, origin));
    policy.tab_closed(tab);
    assert!(!policy.can_access_page("one", tab, 24, origin));
}

#[test]
fn process_suspension_respects_shared_renderers_and_visible_grants() {
    let mut policy = ExtensionLifecycle::default();
    let tab = TabId::new(1);
    policy.synchronize(["one", "two"]);
    assert!(!policy.can_suspend_process(false, &["one"]));
    assert!(!policy.can_suspend_process(true, &[]));
    assert!(!policy.can_suspend_process(true, &["one", "unknown"]));
    assert!(policy.can_suspend_process(true, &["one", "two"]));
    assert!(policy.grant_on_click("two", tab, 21, "https://example.com"));
    assert!(!policy.can_suspend_process(true, &["one", "two"]));
    policy.set_target_visible(tab, false);
    assert!(policy.can_suspend_process(true, &["one", "two"]));
    policy.set_target_visible(tab, true);
    assert!(!policy.can_suspend_process(true, &["two"]));
    policy.synchronize(["one"]);
    policy.synchronize(["one", "two"]);
    assert!(policy.can_suspend_process(true, &["two"]));
}

#[test]
fn worker_stops_after_twenty_idle_seconds_and_revalidates_instance() {
    let mut policy = ExtensionLifecycle::default();
    policy.synchronize(["one"]);
    policy.worker_started("one", 10, LifecycleInstant::ZERO);
    assert!(
        policy
            .sweep_idle(LifecycleInstant::from_millis(19_999))
            .is_empty()
    );
    let stop = policy
        .sweep_idle(LifecycleInstant::from_secs(20))
        .pop()
        .unwrap();
    assert!(policy.should_stop(&stop));
    assert!(
        policy
            .sweep_idle(LifecycleInstant::from_secs(21))
            .is_empty()
    );
    policy.worker_stop_failed(&stop);
    let retry = policy
        .sweep_idle(LifecycleInstant::from_secs(21))
        .pop()
        .unwrap();
    assert_eq!(retry, stop);
    policy.worker_activity("one", 10, LifecycleInstant::from_secs(21), true);
    assert!(!policy.should_stop(&stop));
    assert!(
        policy
            .sweep_idle(LifecycleInstant::from_secs(80))
            .is_empty()
    );
    policy.worker_activity("one", 10, LifecycleInstant::from_secs(80), false);
    let stop = policy
        .sweep_idle(LifecycleInstant::from_secs(100))
        .pop()
        .unwrap();
    policy.worker_started("one", 11, LifecycleInstant::from_secs(101));
    policy.worker_stopped("one", 10);
    assert!(!policy.should_stop(&stop));
    assert_eq!(
        policy.sweep_idle(LifecycleInstant::from_secs(121))[0].instance,
        11
    );
}

#[test]
fn declared_password_manager_baseline_and_unsupported_apis_produce_clear_results() {
    let registry = SupportedMv3ApiRegistry::phase4_target();
    let supported = registry.inspect(OLDER_PASSWORD_MANAGER_SCOPE).unwrap();
    assert!(supported.unsupported.is_empty());
    assert!(supported.requests_host_access);
    assert!(supported.declares_content_scripts);
    let warnings = registry.inspect(UNSUPPORTED).unwrap();
    assert_eq!(warnings.unsupported.len(), 3);
    assert_eq!(warnings.unsupported[0].capability, "debugger");
    assert!(!warnings.unsupported[0].optional);
    assert_eq!(warnings.unsupported[1].capability, "nativeMessaging");
    assert!(warnings.unsupported[1].optional);
    assert_eq!(warnings.unsupported[2].capability, "tabGroups");
    assert!(
        warnings
            .warning_lines()
            .iter()
            .all(|line| line.contains("unavailable"))
    );
}

#[test]
fn malformed_or_ambiguous_manifests_fail_closed() {
    let registry = SupportedMv3ApiRegistry::phase4_target();
    for invalid in [
        r#"{"name":"x","version":"1","manifest_version":3,"manifest_\u0076ersion":2}"#,
        r#"{"name":"x","version":"1","manifest_version":3,"oversized_exponent":1e-}"#,
        r#"{"name":"\uDC00","version":"1","manifest_version":3}"#,
        r#"{"name":"x","version":"1","manifest_version":3,"trailing":[true,]}"#,
    ] {
        assert_eq!(registry.inspect(invalid), Err(ManifestError::InvalidJson));
    }
    assert!(
        registry
            .inspect(r#"{"name":"\ud83c\udf38","version":"1","manifest_version":3}"#)
            .is_ok()
    );
    assert_eq!(
        registry.inspect(r#"{"name":"x","version":"1","manifest_version":2}"#),
        Err(ManifestError::UnsupportedManifestVersion)
    );
    assert_eq!(
        registry.inspect(
            r#"{"name":"x","version":"1","manifest_version":3,"optional_permissions":true}"#
        ),
        Err(ManifestError::InvalidField("optional_permissions"))
    );
    assert_eq!(
        registry.inspect(&" ".repeat(1024 * 1024 + 1)),
        Err(ManifestError::TooLarge)
    );
}
