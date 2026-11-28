//! Cross-module Phase 2 integration suite verifying Section `5B` daily browser essentials
//! (`5B.1`–`5B.7`, `5B.10`, `5B.16`), `User-Agent` / hardware decode policies, and `< 12 KB`
//! user-triggered `Reader` mode.

#![forbid(unsafe_code)]

use petal_core::essentials::{
    ALL_PERMISSION_KINDS, ALL_SECTION_5B_ESSENTIALS, BangShortcut, BrowserAction, CertSummary,
    ClipboardDndMediator, ClipboardPayload, CookiePolicyController, DIALOG_FLOOD_THRESHOLD,
    DIALOG_FLOOD_WINDOW_MS, DesktopPlatform, DropPayload, EXTERNAL_URI_COOLDOWN_MS,
    EnqueueDialogResult, EssentialCommand, EssentialError, EssentialEvent, ExternalUriDecision,
    ExternalUriGuard, FORBIDDEN_UA_MARKERS, HttpsFirstController, HttpsUpgradeOutcome,
    InMemoryOmniboxFtsIndex, JsDialogKind, JsDialogOutcome, KeyChord, KeyCode, LazySessionRestorer,
    MAX_CLIPBOARD_TEXT_BYTES, MAX_PENDING_PROMPTS_PER_ORIGIN, Modifiers, OmniboxEngine,
    OmniboxSuggestionKind, PermissionDecision, PermissionKind, READER_MODE_MAX_BUNDLE_BYTES,
    ReaderModeExtractor, SUPPRESS_DIALOGS_OFFER_TEXT, Section5BEssential, ShortcutMapper,
    SitePermissionManager, TabScopedJsDialogQueue, TargetOs, UserAgentPolicy, ValidatedDrop,
};
use petal_core::features::{
    BookmarkManager, HistoryManager, SessionSnapshot, TabGroupColor, TabManager,
};
use petal_core::{
    CreateTabRequest, EngineAdapter, HistoryEntry, MockEngine, NavigationTarget, ProfileMode,
    SerializedHistory, TabId, TabLifecycleState,
};

fn build_30_tab_session_snapshot() -> SessionSnapshot {
    let mut source_tabs = TabManager::new();
    let group_id = source_tabs.create_group("Daily Reading", TabGroupColor::Teal);
    assert!(
        source_tabs
            .toggle_group_collapsed(group_id)
            .expect("collapse group")
    );

    for idx in 0..30_u64 {
        let id = TabId::new(idx + 1);
        let first_target = NavigationTarget::Url(format!("https://site-{idx}.example.org/start"));
        let second_target =
            NavigationTarget::Url(format!("https://site-{idx}.example.org/article"));
        let pinned = idx < 2;
        source_tabs
            .open_tab(
                id,
                ProfileMode::Normal,
                first_target.clone(),
                format!("Start {idx}"),
                pinned,
            )
            .expect("open normal tab");
        source_tabs
            .update_tab_navigation(
                id,
                second_target.clone(),
                format!("Article {idx}"),
                SerializedHistory {
                    entries: vec![
                        HistoryEntry {
                            target: first_target,
                            title: format!("Start {idx}"),
                            scroll_y_px: 0,
                        },
                        HistoryEntry {
                            target: second_target,
                            title: format!("Article {idx}"),
                            scroll_y_px: 240,
                        },
                    ],
                    current_index: 1,
                },
            )
            .expect("record two-entry history");
        if !pinned && idx < 6 {
            source_tabs
                .assign_tab_to_group(id, group_id)
                .expect("group unpinned tab");
        }
    }

    // Incognito tab is excluded by `snapshot_session`, leaving strictly 30 Normal tabs.
    source_tabs
        .open_tab(
            TabId::new(999),
            ProfileMode::Incognito,
            NavigationTarget::Url("https://ephemeral.example.org".to_owned()),
            "Ephemeral",
            false,
        )
        .expect("open incognito tab");
    source_tabs
        .activate_tab(TabId::new(13))
        .expect("activate tab 13 (index 12)");

    source_tabs.snapshot_session(1_700_010_000)
}

#[test]
fn lazy_session_restore_30_tabs_spawns_1_renderer_and_29_discarded() {
    let snapshot = build_30_tab_session_snapshot();
    assert_eq!(snapshot.tabs.len(), 30);

    let mut engine = MockEngine::new();
    let report =
        LazySessionRestorer::restore_lazy(&mut engine, &snapshot).expect("lazy 30-tab restore");
    assert_eq!(report.restored_tabs.len(), 30);
    assert_eq!(report.live_renderer_count, 1);
    assert_eq!(engine.active_renderer_count(), 1);
    assert_eq!(report.discarded_tab_count, 29);

    let active_id = report.active_tab.expect("active tab present");
    assert_eq!(active_id, report.restored_tabs[12]);
    let active_snap = engine.tab_snapshot(active_id).expect("active snapshot");
    assert_eq!(active_snap.lifecycle, TabLifecycleState::Active);
    assert!(active_snap.renderer_pid.is_some());

    for (idx, &tab_id) in report.restored_tabs.iter().enumerate() {
        if idx == 12 {
            continue;
        }
        let snap = engine.tab_snapshot(tab_id).expect("discarded snapshot");
        assert_eq!(snap.lifecycle, TabLifecycleState::Discarded);
        assert_eq!(snap.renderer_pid, None);
        assert_eq!(snap.simulated_uss_bytes, 0);
        assert!(snap.can_go_back);
        assert_eq!(
            engine
                .serialize_history(tab_id)
                .expect("history retained")
                .entries
                .len(),
            2
        );
    }

    // Activating a discarded tab spawns its renderer on demand and preserves back navigation.
    let woken_tab = report.restored_tabs[4];
    LazySessionRestorer::activate_lazy_tab(&mut engine, woken_tab).expect("wake lazy tab");
    let woken_snap = engine.tab_snapshot(woken_tab).expect("woken snapshot");
    assert_eq!(woken_snap.lifecycle, TabLifecycleState::Active);
    assert!(woken_snap.renderer_pid.is_some());
    assert_eq!(engine.active_renderer_count(), 2);
    assert!(engine.go_back(woken_tab).expect("go back on woken tab"));
}

#[test]
fn zero_network_omnibox_resolves_bangs_fts_prefix_and_native_surfaces() {
    let mut bookmarks = BookmarkManager::new();
    let book_bm = bookmarks
        .add_bookmark(
            "The Rust Programming Language",
            "https://doc.rust-lang.org/book/",
            "Languages",
            1_700_010_010,
        )
        .expect("seed bookmark");

    let mut history = HistoryManager::new();
    history
        .record_visit(
            ProfileMode::Normal,
            "https://crates.io/crates/rusqlite",
            "rusqlite - ergonomic Rust SQLite bindings",
            1_700_010_020,
        )
        .expect("seed history");

    let mut fts_index = InMemoryOmniboxFtsIndex::new();
    fts_index.add_entry("bookmark", &book_bm.url, &book_bm.title, 20.0);
    for rec in history.to_history_records() {
        fts_index.add_entry("history", rec.url, rec.title, 12.5);
    }
    assert_eq!(fts_index.len(), 2);

    let mut omnibox = OmniboxEngine::new(fts_index);
    omnibox
        .register_bang(BangShortcut {
            trigger: "!docs".to_owned(),
            name: "Docs.rs".to_owned(),
            url_template: "https://docs.rs/releases/search?query={query}".to_owned(),
        })
        .expect("register custom bang");

    let wiki = omnibox.query("!w rust", 5).expect("resolve !w rust");
    assert_eq!(wiki.network_requests_made, 0);
    assert_eq!(omnibox.total_network_requests(), 0);
    assert_eq!(
        wiki.primary_target,
        NavigationTarget::Url(
            "https://en.wikipedia.org/wiki/Special:Search?search=rust".to_owned()
        )
    );
    assert_eq!(
        wiki.suggestions[0].kind,
        OmniboxSuggestionKind::BangSearch {
            trigger: "!w".to_owned(),
            name: "Wikipedia".to_owned(),
        }
    );
    // Local FTS5 bookmark and history matches follow the bang suggestion in score order.
    assert_eq!(wiki.suggestions.len(), 3);
    assert_eq!(
        wiki.suggestions[1].kind,
        OmniboxSuggestionKind::LocalBookmark
    );
    assert_eq!(
        wiki.suggestions[1].target_url,
        "https://doc.rust-lang.org/book/"
    );
    assert_eq!(
        wiki.suggestions[2].kind,
        OmniboxSuggestionKind::LocalHistory
    );

    let fts_query = omnibox
        .query("rust sql", 5)
        .expect("multi-token prefix FTS");
    assert_eq!(fts_query.network_requests_made, 0);
    assert_eq!(
        fts_query.suggestions[0].kind,
        OmniboxSuggestionKind::DefaultSearch
    );
    assert_eq!(
        fts_query.suggestions[1].target_url,
        "https://crates.io/crates/rusqlite"
    );

    assert_eq!(
        omnibox
            .query("petal://home", 3)
            .expect("native home")
            .primary_target,
        NavigationTarget::NativeHome
    );
    assert_eq!(
        omnibox
            .query("petal.dev/spec", 3)
            .expect("bare domain")
            .primary_target,
        NavigationTarget::Url("https://petal.dev/spec".to_owned())
    );
    assert!(matches!(
        omnibox.query("chrome://settings", 3),
        Err(EssentialError::BlockedByPolicy(_))
    ));
    assert_eq!(omnibox.total_network_requests(), 0);
}

#[test]
fn per_tab_js_dialog_flood_offers_suppression_without_blocking_chrome_or_tab2() {
    let mut engine = MockEngine::new();
    let tab1 = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://flood.example/trap".to_owned(),
        )))
        .expect("create tab1");
    let tab2 = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://clean.example/work".to_owned(),
        )))
        .expect("create tab2");

    let mut dialogs = TabScopedJsDialogQueue::new();
    let first = match dialogs.enqueue(
        tab1,
        "https://flood.example",
        JsDialogKind::Alert,
        "while(true) 1",
        1_000,
    ) {
        EnqueueDialogResult::Queued(req) => req,
        EnqueueDialogResult::AutoSuppressed => panic!("first dialog must queue"),
    };
    assert!(!first.offer_suppress_origin);

    let second_ts = 1_000 + (DIALOG_FLOOD_WINDOW_MS / 2);
    let second = match dialogs.enqueue(
        tab1,
        "https://flood.example",
        JsDialogKind::Alert,
        "while(true) 2",
        second_ts,
    ) {
        EnqueueDialogResult::Queued(req) => req,
        EnqueueDialogResult::AutoSuppressed => panic!("second dialog must queue"),
    };
    assert_eq!(dialogs.pending_count(tab1), DIALOG_FLOOD_THRESHOLD);
    assert!(second.offer_suppress_origin);
    assert!(!SUPPRESS_DIALOGS_OFFER_TEXT.is_empty());

    // Browser chrome and `tab2` remain completely unblocked while `tab1` has queued dialogs.
    assert!(!dialogs.is_chrome_blocked());
    assert!(dialogs.is_tab_blocked(tab1));
    assert!(!dialogs.is_tab_blocked(tab2));
    engine
        .navigate(
            tab2,
            NavigationTarget::Url("https://clean.example/next".to_owned()),
        )
        .expect("tab2 navigates freely during tab1 dialog flood");

    // Suppressing the flooding origin purges queued dialogs on `tab1` and auto-drops future ones.
    let event = dialogs.suppress_origin(tab1, "https://flood.example");
    assert_eq!(
        event,
        EssentialEvent::DialogSuppressed {
            tab_id: tab1,
            origin: "https://flood.example".to_owned(),
        }
    );
    assert!(!dialogs.is_tab_blocked(tab1));
    assert!(!dialogs.is_chrome_blocked());
    assert!(!dialogs.is_tab_blocked(tab2));
    assert_eq!(
        dialogs.enqueue(
            tab1,
            "https://flood.example",
            JsDialogKind::Alert,
            "while(true) 3",
            second_ts + 100,
        ),
        EnqueueDialogResult::AutoSuppressed
    );

    // `tab2` can still enqueue and resolve its own prompt independently.
    let _ = dialogs.enqueue(
        tab2,
        "https://clean.example",
        JsDialogKind::Prompt {
            default_text: "petal".to_owned(),
        },
        "Project name?",
        3_000,
    );
    let resolved = dialogs
        .resolve_front(tab2, JsDialogOutcome::Accepted(Some("Petal".to_owned())))
        .expect("resolve tab2 prompt");
    assert_eq!(resolved.tab_id, tab2);
    assert!(!dialogs.is_tab_blocked(tab2));
}

#[test]
fn clipboard_dnd_validates_zero_cache_payloads_and_blocks_unsafe_drops() {
    let mediator = ClipboardDndMediator::new();
    assert_eq!(mediator.cached_image_count(), 0);

    let copied_text = mediator
        .prepare_copy(ClipboardPayload::PlainText("Petal zero-bloat".to_owned()))
        .expect("valid text copy");
    assert_eq!(
        mediator.validate_paste(copied_text).expect("valid paste"),
        ClipboardPayload::PlainText("Petal zero-bloat".to_owned())
    );

    let mut valid_png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    valid_png.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R']);
    assert!(
        mediator
            .validate_paste(ClipboardPayload::PngBytes(valid_png))
            .is_ok()
    );
    assert_eq!(mediator.cached_image_count(), 0);

    assert!(
        mediator
            .prepare_copy(ClipboardPayload::PlainText(
                "x".repeat(MAX_CLIPBOARD_TEXT_BYTES + 1)
            ))
            .is_err()
    );
    assert!(
        mediator
            .validate_paste(ClipboardPayload::PngBytes(vec![0xFF, 0xD8, 0xFF]))
            .is_err()
    );

    // Unsafe cross-origin drops (`<script>`, inline handlers, `javascript:`, traversal) are blocked.
    for unsafe_drop in [
        DropPayload::TextSnippet("<script>fetch('https://evil.test')</script>".to_owned()),
        DropPayload::TextSnippet("<img src=x onerror=alert(1)>".to_owned()),
        DropPayload::Url("javascript:alert(document.cookie)".to_owned()),
        DropPayload::Url("file:///C:/Windows/System32/drivers/etc/hosts".to_owned()),
        DropPayload::LocalFilePath("..\\..\\secrets\\id_ed25519".to_owned()),
    ] {
        let res = mediator.validate_drop(
            Some("https://untrusted.example"),
            "https://notes.petal.dev",
            unsafe_drop,
        );
        assert!(matches!(res, Err(EssentialError::BlockedByPolicy(_))));
    }

    assert_eq!(
        mediator
            .validate_drop(
                Some("https://docs.petal.dev"),
                "https://notes.petal.dev",
                DropPayload::Url("https://petal.dev/release".to_owned()),
            )
            .expect("safe https drop"),
        ValidatedDrop::SafeUrl("https://petal.dev/release".to_owned())
    );
    assert_eq!(mediator.cached_image_count(), 0);
}

#[test]
fn external_uri_guard_blocks_dangerous_schemes_and_throttles_recursive_launches() {
    let mut guard = ExternalUriGuard::new();
    let origin = "https://workspace.example.org";

    for forbidden in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "ms-msdt:/id PCWDiagnostic",
        "powershell:-NoProfile",
        "chrome://settings",
    ] {
        let decision = guard
            .request_launch(origin, forbidden, 1_000)
            .expect("dangerous scheme evaluated");
        assert!(matches!(
            decision,
            ExternalUriDecision::BlockedDangerousScheme(_)
        ));
    }

    let first_prompt = match guard
        .request_launch(origin, "mailto:team@petal.dev", 10_000)
        .expect("safe mailto scheme")
    {
        ExternalUriDecision::PromptUser(prompt) => prompt,
        other => panic!("expected PromptUser, got {other:?}"),
    };
    assert_eq!(first_prompt.scheme, "mailto");
    assert_eq!(
        guard.pending_prompt_count(origin),
        MAX_PENDING_PROMPTS_PER_ORIGIN
    );

    // Concurrent recursive launch while a prompt is already pending is throttled.
    let while_pending = guard
        .request_launch(origin, "vscode://file/workspace", 10_200)
        .expect("throttled while pending");
    assert!(matches!(
        while_pending,
        ExternalUriDecision::ThrottledRecursiveLaunch { .. }
    ));

    assert!(
        guard
            .resolve_prompt(first_prompt.prompt_id, true, 11_000)
            .expect("resolve prompt")
    );
    assert_eq!(guard.pending_prompt_count(origin), 0);

    // Launch inside `EXTERNAL_URI_COOLDOWN_MS` (`5_000 ms`) is throttled; after cooldown it prompts.
    let during_cooldown = guard
        .request_launch(origin, "vscode://file/workspace", 13_000)
        .expect("cooldown check");
    assert_eq!(
        during_cooldown,
        ExternalUriDecision::ThrottledRecursiveLaunch {
            origin: origin.to_owned(),
            retry_after_ms: EXTERNAL_URI_COOLDOWN_MS - 2_000,
        }
    );

    let after_cooldown = guard
        .request_launch(
            origin,
            "vscode://file/workspace",
            11_000 + EXTERNAL_URI_COOLDOWN_MS,
        )
        .expect("post-cooldown request");
    assert!(matches!(after_cooldown, ExternalUriDecision::PromptUser(_)));
}

#[test]
fn site_permissions_silent_deny_https_first_hsts_and_cert_inspection() {
    let mut permissions = SitePermissionManager::default();
    assert_eq!(ALL_PERMISSION_KINDS.len(), 6);

    for kind in ALL_PERMISSION_KINDS {
        match kind {
            PermissionKind::Camera
            | PermissionKind::Microphone
            | PermissionKind::Geolocation
            | PermissionKind::Notifications
            | PermissionKind::ClipboardWrite
            | PermissionKind::Autoplay => {}
        }
        assert_eq!(
            permissions
                .check_permission("https://unseen.example.org/room", kind)
                .expect("default permission check"),
            PermissionDecision::SilentDeny
        );
    }

    permissions
        .set_permission(
            "https://call.example.org/session",
            PermissionKind::Microphone,
            PermissionDecision::Allow,
            1_700_020_000,
        )
        .expect("grant microphone");
    assert_eq!(
        permissions
            .check_permission("HTTPS://CALL.EXAMPLE.ORG", PermissionKind::Microphone)
            .expect("normalized check"),
        PermissionDecision::Allow
    );
    assert_eq!(
        permissions
            .reset_origin("https://call.example.org")
            .expect("reset origin"),
        1
    );

    let mut https = HttpsFirstController::new();
    let (upgraded, upgrade_ev) = https.upgrade_url_with_event("http://docs.petal.dev/guide", 500);
    assert_eq!(
        upgraded,
        HttpsUpgradeOutcome::Upgraded("https://docs.petal.dev/guide".to_owned())
    );
    assert_eq!(
        upgrade_ev,
        Some(EssentialEvent::HttpsUpgraded {
            from: "http://docs.petal.dev/guide".to_owned(),
            to: "https://docs.petal.dev/guide".to_owned(),
        })
    );
    assert_eq!(
        https.upgrade_url("http://localhost:8080/health", 500),
        HttpsUpgradeOutcome::ExemptLocalhost("http://localhost:8080/health".to_owned())
    );
    assert_eq!(
        https.upgrade_url("http://127.0.0.1:5173/", 500),
        HttpsUpgradeOutcome::ExemptLocalhost("http://127.0.0.1:5173/".to_owned())
    );

    assert!(https.exempt_host("legacy.internal"));
    assert_eq!(
        https.upgrade_url("http://legacy.internal/status", 500),
        HttpsUpgradeOutcome::ExemptUserHost("http://legacy.internal/status".to_owned())
    );
    https
        .record_hsts("legacy.internal", 3_600, true, 500)
        .expect("record HSTS");
    assert_eq!(
        https.upgrade_url("http://api.legacy.internal/status", 600),
        HttpsUpgradeOutcome::Upgraded("https://api.legacy.internal/status".to_owned())
    );

    https.record_cert_summary(CertSummary {
        host: "docs.petal.dev".to_owned(),
        subject_cn: "docs.petal.dev".to_owned(),
        issuer_cn: "ISRG Root X1".to_owned(),
        valid_from_secs: 1_700_000_000,
        valid_until_secs: 1_705_000_000,
        sha256_fingerprint_hex: "ab12cd34".to_owned(),
        tls_version: "TLSv1.3".to_owned(),
        is_valid: true,
    });
    let cert = https.inspect_cert("DOCS.PETAL.DEV").expect("cert stored");
    assert!(cert.is_valid && !cert.is_expired_at(1_700_500_000));
}

#[test]
fn cookie_policy_enables_3p_blocking_partitioning_versioning_and_domain_wipe() {
    let mut cookies = CookiePolicyController::default();
    let mut permissions = SitePermissionManager::default();

    assert!(cookies.config().block_third_party_cookies);
    assert!(cookies.is_shared_memory_cookie_versioning_enabled());
    assert_eq!(
        cookies.chromium_feature_flags(),
        vec![
            "ThirdPartyStoragePartitioning".to_owned(),
            "SharedMemoryDocumentCookieVersioning".to_owned(),
        ]
    );
    assert!(cookies.is_third_party_cookie_allowed("cdn.petal.dev", "docs.petal.dev"));
    assert!(!cookies.is_third_party_cookie_allowed("pixel.adtech.example", "docs.petal.dev"));

    permissions
        .set_permission(
            "https://shop.example.com",
            PermissionKind::Notifications,
            PermissionDecision::Deny,
            1_700_020_100,
        )
        .expect("store site permission");

    let wipe_cmd = cookies
        .build_site_data_wipe_command("https://Shop.Example.com:443/cart")
        .expect("build wipe command");
    assert_eq!(
        wipe_cmd,
        EssentialCommand::WipeSiteData {
            domain: "shop.example.com".to_owned(),
        }
    );

    let wipe_ev = cookies
        .dispatch_site_data_wipe("https://shop.example.com/cart")
        .expect("dispatch wipe event");
    assert_eq!(
        wipe_ev,
        EssentialEvent::SiteDataWiped {
            domain: "shop.example.com".to_owned(),
        }
    );
    assert_eq!(cookies.wiped_domains(), &["shop.example.com".to_owned()]);
    assert_eq!(
        permissions
            .reset_origin("https://shop.example.com")
            .expect("wipe origin permissions"),
        1
    );
}

#[test]
fn user_agent_hw_decode_and_reader_mode_enforce_zero_bloat_budgets() {
    for platform in [
        DesktopPlatform::Windows,
        DesktopPlatform::MacOs,
        DesktopPlatform::Linux,
    ] {
        let meta = UserAgentPolicy::standard_desktop_metadata(platform);
        assert!(!meta.mobile && !meta.wow64);
        assert!(!UserAgentPolicy::contains_forbidden_markers(&meta));
    }
    for marker in FORBIDDEN_UA_MARKERS {
        let mut tainted = UserAgentPolicy::standard_desktop_metadata(DesktopPlatform::Windows);
        tainted.user_agent.push(' ');
        tainted.user_agent.push_str(marker);
        assert!(UserAgentPolicy::contains_forbidden_markers(&tainted));
    }

    assert!(
        UserAgentPolicy::hw_video_decode_flags(DesktopPlatform::MacOs)
            .iter()
            .any(|flag| flag.contains("VideoToolboxAv1Decoding"))
    );
    assert!(
        UserAgentPolicy::hw_video_decode_flags(DesktopPlatform::Windows)
            .iter()
            .any(|flag| flag.contains("MediaFoundationD3D11VideoCapture"))
    );
    assert!(
        UserAgentPolicy::hw_video_decode_flags(DesktopPlatform::Linux)
            .iter()
            .any(|flag| flag.contains("VaapiVideoDecoder"))
    );

    let bundle = ReaderModeExtractor::bundle();
    assert!(bundle.total_bytes > 0);
    assert!(bundle.total_bytes < READER_MODE_MAX_BUNDLE_BYTES);

    let mut reader = ReaderModeExtractor::new();
    let article_tab = TabId::new(77);
    assert!(matches!(
        reader.request_toggle(article_tab, false),
        Err(EssentialError::BlockedByPolicy(_))
    ));
    assert!(
        reader
            .request_toggle(article_tab, true)
            .expect("user toggle on")
            .is_some()
    );
    assert!(reader.is_active(article_tab));
    assert_eq!(
        ReaderModeExtractor::build_inject_command(article_tab),
        EssentialCommand::InjectReaderMode {
            tab_id: article_tab
        }
    );
    assert!(
        reader
            .request_toggle(article_tab, true)
            .expect("user toggle off")
            .is_none()
    );
}

#[test]
fn shortcut_mapper_maps_ctrl_on_windows_linux_and_cmd_on_macos() {
    let win = ShortcutMapper::for_os(TargetOs::Windows);
    let linux = ShortcutMapper::for_os(TargetOs::Linux);
    let mac = ShortcutMapper::for_os(TargetOs::MacOs);

    assert_eq!(
        win.resolve(KeyChord::new(Modifiers::ctrl(), KeyCode::T)),
        Some(BrowserAction::NewTab)
    );
    assert_eq!(
        linux.resolve(KeyChord::new(Modifiers::ctrl_shift(), KeyCode::T)),
        Some(BrowserAction::ReopenClosedTab)
    );
    assert_eq!(
        mac.resolve(KeyChord::new(Modifiers::meta(), KeyCode::T)),
        Some(BrowserAction::NewTab)
    );
    assert_eq!(
        mac.resolve(KeyChord::new(Modifiers::ctrl(), KeyCode::T)),
        None
    );

    assert_eq!(
        win.resolve(KeyChord::new(Modifiers::alt(), KeyCode::Left)),
        Some(BrowserAction::NavigateBack)
    );
    assert_eq!(
        mac.resolve(KeyChord::new(Modifiers::meta(), KeyCode::LeftBracket)),
        Some(BrowserAction::NavigateBack)
    );
    assert_eq!(
        win.chord_for(BrowserAction::SwitchToTab(1)),
        Some(KeyChord::new(Modifiers::ctrl(), KeyCode::Digit1))
    );
    assert_eq!(
        mac.chord_for(BrowserAction::SwitchToTab(9)),
        Some(KeyChord::new(Modifiers::meta(), KeyCode::Digit9))
    );
}

#[test]
fn section_5b_essentials_catalog_covers_all_nine_specification_codes() {
    let codes: Vec<&'static str> = ALL_SECTION_5B_ESSENTIALS
        .iter()
        .copied()
        .map(Section5BEssential::code)
        .collect();
    assert_eq!(
        codes,
        vec![
            "5B.1", "5B.2", "5B.3", "5B.4", "5B.5", "5B.6", "5B.7", "5B.10", "5B.16",
        ]
    );

    for item in ALL_SECTION_5B_ESSENTIALS {
        let expected = match item {
            Section5BEssential::OmniboxZeroNetwork => "5B.1",
            Section5BEssential::LazySessionRestore => "5B.2",
            Section5BEssential::HttpsFirstAndCerts => "5B.3",
            Section5BEssential::SitePermissionsSilentDeny => "5B.4",
            Section5BEssential::CookiePolicyAndPartitioning => "5B.5",
            Section5BEssential::CrossOsShortcuts => "5B.6",
            Section5BEssential::TabScopedJsDialogs => "5B.7",
            Section5BEssential::ClipboardAndDragDrop => "5B.10",
            Section5BEssential::ExternalUriGuard => "5B.16",
        };
        assert_eq!(item.code(), expected);
    }
}
