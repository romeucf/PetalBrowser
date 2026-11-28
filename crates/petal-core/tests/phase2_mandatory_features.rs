//! Cross-feature Phase 2 integration suite verifying all mandatory non-extension,
//! non-translation Section 5A browser features (`5A.1`, `5A.2`, `5A.3`, `5A.4`, `5A.7`,
//! `5A.8`, `5A.9`, `5A.10`) and Section 5C bloat-exclusion invariants.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use petal_core::features::{
    ALL_SECTION_5A_FEATURES, BookmarkManager, ClearDataRequest, ClearDataScope, DownloadManager,
    DownloadState, FeatureError, FindInPageController, HistoryManager, HostZoomController,
    INCOGNITO_RAM_CACHE_MAX_BYTES, IncognitoManager, IncognitoPolicy, MAX_RECENTLY_CLOSED_TABS,
    NavigationController, ReloadController, Section5AFeature, TabControlsController, TabGroupColor,
    TabManager, TimeRange, ZOOM_STEPS, normalize_folder_path, resolve_omnibox_input,
    sanitize_filename,
};
use petal_core::{
    BloatFeature, CreateTabRequest, DEFAULT_ZOOM_FACTOR, EngineAdapter, EngineEvent,
    MAX_ZOOM_FACTOR, MIN_ZOOM_FACTOR, MockEngine, MockEngineConfig, NavigationTarget, PolicyError,
    PrintToPdfOptions, ProfileMode, ReloadMode, TabId, ensure_feature_allowed,
};

fn assert_zoom_eq(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "expected zoom {expected}, got {actual}"
    );
}

#[test]
fn native_home_startup_spawns_zero_renderers_and_tracks_pinned_partition() {
    let mut engine = MockEngine::new();
    let mut tabs = TabManager::new();

    assert_eq!(engine.active_renderer_count(), 0);
    assert_eq!(engine.total_simulated_uss_bytes(), 0);
    assert_eq!(engine.total_simulated_pss_bytes(), 0);

    let home_id = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
        .expect("create NativeHome tab");
    tabs.open_tab(
        home_id,
        ProfileMode::Normal,
        NavigationTarget::NativeHome,
        "Petal Home",
        false,
    )
    .expect("register NativeHome tab");

    let home_snap = engine.tab_snapshot(home_id).expect("home snapshot");
    assert_eq!(engine.active_renderer_count(), 0);
    assert_eq!(home_snap.renderer_pid, None);
    assert_eq!(home_snap.simulated_uss_bytes, 0);
    assert_eq!(home_snap.simulated_pss_bytes, 0);

    let news_url = NavigationTarget::Url("https://news.example.org".to_owned());
    let unpinned_news = engine
        .create_tab(CreateTabRequest::normal(news_url.clone()))
        .expect("create unpinned tab");
    tabs.open_tab(
        unpinned_news,
        ProfileMode::Normal,
        news_url,
        "Example News",
        false,
    )
    .expect("register unpinned tab");

    let mail_url = NavigationTarget::Url("https://mail.example.org".to_owned());
    let mut pinned_req = CreateTabRequest::normal(mail_url.clone());
    pinned_req.pinned = true;
    let pinned_mail = engine.create_tab(pinned_req).expect("create pinned tab");
    tabs.open_tab(pinned_mail, ProfileMode::Normal, mail_url, "Mail", true)
        .expect("register pinned tab");

    // Pinned tab is anchored before unpinned tabs and clamped within the pinned prefix.
    let strip_ids: Vec<TabId> = tabs.tabs().iter().map(|t| t.id).collect();
    assert_eq!(strip_ids, vec![pinned_mail, home_id, unpinned_news]);
    tabs.reorder_tab(pinned_mail, 2)
        .expect("reorder pinned tab");
    assert_eq!(tabs.tabs()[0].id, pinned_mail);

    // Pinned tabs reject grouping (`InvalidState`), and pinning a grouped tab auto-ungroups it.
    let work_group = tabs.create_group("Work", TabGroupColor::Blue);
    assert!(matches!(
        tabs.assign_tab_to_group(pinned_mail, work_group),
        Err(FeatureError::InvalidState(_))
    ));
    tabs.assign_tab_to_group(unpinned_news, work_group)
        .expect("group unpinned tab");
    tabs.set_pinned(unpinned_news, true)
        .expect("pinning grouped tab auto-ungroups");
    assert_eq!(tabs.get_tab(unpinned_news).expect("tab").group_id, None);
    tabs.set_pinned(unpinned_news, false).expect("unpin tab");

    // `close_other_tabs` preserves pinned tabs and `keep_id`.
    let closed_ids = tabs
        .close_other_tabs(unpinned_news, 1_700_000_010)
        .expect("close other tabs");
    assert_eq!(closed_ids, vec![home_id]);
    for closed in closed_ids {
        engine.destroy_tab(closed).expect("destroy closed tab");
    }
    let remaining_ids: Vec<TabId> = tabs.tabs().iter().map(|t| t.id).collect();
    assert_eq!(remaining_ids, vec![pinned_mail, unpinned_news]);
}

#[test]
fn tab_groups_and_session_snapshot_exclude_incognito_and_restore_cleanly() {
    let mut engine = MockEngine::with_config(MockEngineConfig {
        max_renderer_pool_slots: 2,
        initial_pid: 30_000,
    });
    let mut tabs = TabManager::new();
    let mut incognito = IncognitoManager::default();
    let incog_session = incognito.open_session();

    let palette = [
        TabGroupColor::Blue,
        TabGroupColor::Teal,
        TabGroupColor::Green,
        TabGroupColor::Amber,
        TabGroupColor::Red,
        TabGroupColor::Purple,
        TabGroupColor::Pink,
        TabGroupColor::Slate,
    ];
    let unique_rgb: BTreeSet<u32> = palette.into_iter().map(TabGroupColor::rgb).collect();
    assert_eq!(unique_rgb.len(), palette.len());

    let research_group = tabs.create_group("Research", TabGroupColor::Teal);
    tabs.rename_group(research_group, "Rust Specs")
        .expect("rename group");
    tabs.recolor_group(research_group, TabGroupColor::Purple)
        .expect("recolor group");
    assert!(
        tabs.toggle_group_collapsed(research_group)
            .expect("collapse")
    );
    tabs.set_group_collapsed(research_group, true)
        .expect("keep collapsed");
    let incog_only_group = tabs.create_group("Ephemeral Group", TabGroupColor::Amber);

    let spec_url = NavigationTarget::Url("https://doc.rust-lang.org/std/".to_owned());
    let spec_tab = engine
        .create_tab(CreateTabRequest::normal(spec_url.clone()))
        .expect("create spec tab");
    let cargo_url = NavigationTarget::Url("https://doc.rust-lang.org/cargo/".to_owned());
    engine
        .navigate(spec_tab, cargo_url.clone())
        .expect("navigate spec tab");
    let spec_history = engine.serialize_history(spec_tab).expect("spec history");

    tabs.open_tab(spec_tab, ProfileMode::Normal, spec_url, "Rust Std", false)
        .expect("open spec tab");
    tabs.update_tab_navigation(spec_tab, cargo_url, "Cargo Book", spec_history)
        .expect("sync spec navigation");
    tabs.assign_tab_to_group(spec_tab, research_group)
        .expect("assign spec tab to group");

    let incog_url = NavigationTarget::Url("https://private.example.com/vault".to_owned());
    let incog_tab = engine
        .create_tab(CreateTabRequest::incognito(incog_url.clone()))
        .expect("create incognito tab");
    incognito
        .attach_tab(incog_session, incog_tab)
        .expect("attach incognito tab");
    tabs.open_tab(
        incog_tab,
        ProfileMode::Incognito,
        incog_url,
        "Private Vault",
        false,
    )
    .expect("open incognito tab");
    tabs.assign_tab_to_group(incog_tab, incog_only_group)
        .expect("assign incognito tab to group");

    // Normal and Incognito renderers remain strictly isolated even at pool capacity.
    let processes = engine.renderer_processes();
    assert_eq!(processes.len(), 2);
    assert!(processes.iter().any(|p| p.profile == ProfileMode::Normal));
    assert!(
        processes
            .iter()
            .any(|p| p.profile == ProfileMode::Incognito)
    );

    // Session snapshot excludes Incognito tabs and Incognito-only groups.
    let snapshot = tabs.snapshot_session(1_700_000_100);
    assert_eq!(snapshot.tabs.len(), 1);
    assert_eq!(snapshot.tabs[0].title, "Cargo Book");
    assert_eq!(snapshot.groups.len(), 1);
    assert_eq!(snapshot.groups[0].title, "Rust Specs");
    assert!(snapshot.groups[0].collapsed);

    let mut restored_engine = MockEngine::new();
    let mut restored_tabs = TabManager::new();
    let restored_ids = restored_tabs
        .restore_session(&snapshot, || {
            restored_engine
                .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
                .expect("allocate restored tab")
        })
        .expect("restore session");
    let restored_tab = restored_tabs
        .get_tab(restored_ids[0])
        .expect("restored tab");
    restored_engine
        .restore_history(restored_ids[0], restored_tab.history.clone())
        .expect("restore engine history");
    assert_eq!(restored_tabs.groups()[0].title, "Rust Specs");
    assert!(
        restored_engine
            .tab_snapshot(restored_ids[0])
            .expect("snap")
            .can_go_back
    );
}

#[test]
fn ctrl_shift_t_skips_incognito_and_bounds_recently_closed_stack() {
    let mut engine = MockEngine::new();
    let mut tabs = TabManager::new();

    let group_id = tabs.create_group("Docs", TabGroupColor::Green);
    let normal_url = NavigationTarget::Url("https://petal.dev/guide".to_owned());
    let normal_tab = engine
        .create_tab(CreateTabRequest::normal(normal_url.clone()))
        .expect("create normal tab");
    tabs.open_tab(normal_tab, ProfileMode::Normal, normal_url, "Guide", false)
        .expect("open normal tab");
    tabs.assign_tab_to_group(normal_tab, group_id)
        .expect("group normal tab");

    let secret_url = NavigationTarget::Url("https://secret.example.org".to_owned());
    let incog_tab = engine
        .create_tab(CreateTabRequest::incognito(secret_url.clone()))
        .expect("create incognito tab");
    tabs.open_tab(
        incog_tab,
        ProfileMode::Incognito,
        secret_url,
        "Secret",
        false,
    )
    .expect("open incognito tab");

    tabs.close_tab(normal_tab, 1_700_000_110)
        .expect("close normal tab");
    tabs.close_tab(incog_tab, 1_700_000_120)
        .expect("close incognito tab");
    assert_eq!(tabs.recently_closed().len(), 1);

    let reopened_id = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
        .expect("allocate reopen tab");
    let (reopened, closed_record) = tabs
        .reopen_last_closed_tab(reopened_id)
        .expect("reopen succeeds")
        .expect("normal tab reopened");
    assert_eq!(reopened.profile, ProfileMode::Normal);
    assert_eq!(reopened.title, "Guide");
    assert_eq!(reopened.group_id, Some(group_id));
    assert_eq!(closed_record.closed_at_secs, 1_700_000_110);

    // Overflowing `MAX_RECENTLY_CLOSED_TABS` evicts the oldest closed Normal entries cleanly.
    let overflow_total = MAX_RECENTLY_CLOSED_TABS + 3;
    for idx in 0..overflow_total {
        let id = TabId::new(5_000 + u64::try_from(idx).expect("index fits u64"));
        tabs.open_tab(
            id,
            ProfileMode::Normal,
            NavigationTarget::NativeHome,
            format!("Closed {idx}"),
            false,
        )
        .expect("open temp tab");
        tabs.close_tab(id, 1_700_000_200).expect("close temp tab");
    }
    assert_eq!(tabs.recently_closed().len(), MAX_RECENTLY_CLOSED_TABS);
}

#[test]
fn incognito_policy_enforces_16_mib_cap_and_blocks_disk_writes() {
    let over_cap = IncognitoPolicy::new(INCOGNITO_RAM_CACHE_MAX_BYTES + 1)
        .expect_err("policy above 16 MiB must fail");
    assert_eq!(
        over_cap,
        FeatureError::MemoryBudgetExceeded {
            requested_bytes: INCOGNITO_RAM_CACHE_MAX_BYTES + 1,
            limit_bytes: INCOGNITO_RAM_CACHE_MAX_BYTES,
        }
    );

    let mut incognito = IncognitoManager::default();
    assert_eq!(incognito.policy().ram_cache_cap_bytes, 16 * 1024 * 1024);
    assert_eq!(
        incognito.policy().ram_cache_cap_bytes,
        INCOGNITO_RAM_CACHE_MAX_BYTES
    );

    IncognitoManager::assert_disk_write_blocked(ProfileMode::Normal)
        .expect("Normal profile allows SQLite WAL writes");
    let disk_err = IncognitoManager::assert_disk_write_blocked(ProfileMode::Incognito)
        .expect_err("Incognito must block disk writes");
    assert!(matches!(
        disk_err,
        FeatureError::IncognitoIsolationViolation(_)
    ));

    let session_id = incognito.open_session();
    let half_cap = INCOGNITO_RAM_CACHE_MAX_BYTES / 2;
    assert_eq!(
        incognito
            .allocate_ram_cache_bytes(session_id, half_cap)
            .expect("first 8 MiB"),
        half_cap
    );
    assert_eq!(
        incognito
            .allocate_ram_cache_bytes(session_id, half_cap)
            .expect("second 8 MiB"),
        INCOGNITO_RAM_CACHE_MAX_BYTES
    );
    let cap_err = incognito
        .allocate_ram_cache_bytes(session_id, 1)
        .expect_err("exceeding 16 MiB must fail");
    assert_eq!(
        cap_err,
        FeatureError::MemoryBudgetExceeded {
            requested_bytes: INCOGNITO_RAM_CACHE_MAX_BYTES + 1,
            limit_bytes: INCOGNITO_RAM_CACHE_MAX_BYTES,
        }
    );
}

#[test]
fn incognito_session_wipes_ephemeral_cookies_storage_and_ram_on_close() {
    let mut engine = MockEngine::new();
    let mut tabs = TabManager::new();
    let mut incognito = IncognitoManager::default();
    let session_id = incognito.open_session();

    let first_incog = engine
        .create_tab(CreateTabRequest::incognito(NavigationTarget::Url(
            "https://stealth.example.org".to_owned(),
        )))
        .expect("create first incognito tab");
    let second_incog = engine
        .create_tab(CreateTabRequest::incognito(NavigationTarget::NativeHome))
        .expect("create second incognito tab");

    for id in [first_incog, second_incog] {
        incognito.attach_tab(session_id, id).expect("attach tab");
        tabs.open_tab(
            id,
            ProfileMode::Incognito,
            engine.tab_snapshot(id).expect("snap").target,
            "Incognito Surface",
            false,
        )
        .expect("open in tab manager");
    }

    incognito
        .set_ephemeral_cookie(session_id, "Stealth.Example.org", "sid", "ephemeral-token")
        .expect("set cookie");
    incognito
        .set_ephemeral_storage(session_id, "https://stealth.example.org", "draft", "ram")
        .expect("set storage");
    incognito
        .allocate_ram_cache_bytes(session_id, 4 * 1024 * 1024)
        .expect("allocate 4 MiB cache");

    assert_eq!(
        incognito
            .get_ephemeral_cookie(session_id, "stealth.example.org", "sid")
            .expect("cookie lookup"),
        Some("ephemeral-token")
    );
    assert_eq!(
        incognito
            .get_ephemeral_storage(session_id, "https://stealth.example.org", "draft")
            .expect("storage lookup"),
        Some("ram")
    );

    let wipe_report = incognito
        .close_session(session_id)
        .expect("close incognito session");
    for tab_id in &wipe_report.closed_tabs {
        tabs.close_tab(*tab_id, 1_700_000_200)
            .expect("close managed incognito tab");
        engine
            .destroy_tab(*tab_id)
            .expect("destroy engine incognito tab");
    }

    assert_eq!(wipe_report.closed_tabs, vec![first_incog, second_incog]);
    assert_eq!(wipe_report.cleared_cookie_entries, 1);
    assert_eq!(wipe_report.cleared_storage_entries, 1);
    assert_eq!(wipe_report.reclaimed_ram_cache_bytes, 4 * 1024 * 1024);
    assert_eq!(incognito.active_session_count(), 0);
    assert_eq!(engine.active_renderer_count(), 0);
    assert!(tabs.recently_closed().is_empty());
    assert!(matches!(
        incognito.get_ephemeral_cookie(session_id, "stealth.example.org", "sid"),
        Err(FeatureError::NotFound(_))
    ));
}

#[test]
fn bookmarks_crud_folder_tree_and_search_work_end_to_end() {
    assert_eq!(
        normalize_folder_path("  \\Engineering//Browser/Rust/  "),
        "Engineering/Browser/Rust"
    );

    let mut bookmarks = BookmarkManager::new();
    let root_bm = bookmarks
        .add_bookmark("Petal Home", "petal://home", "", 1_700_000_001)
        .expect("add root bookmark");
    bookmarks
        .add_bookmark(
            "Rust Guide",
            "https://www.rust-lang.org/learn",
            " \\Engineering//Rust/ ",
            1_700_000_002,
        )
        .expect("add rust bookmark");
    let spec_bm = bookmarks
        .add_bookmark(
            "WHATWG HTML",
            "https://html.spec.whatwg.org/",
            "Standards/Web",
            1_700_000_003,
        )
        .expect("add spec bookmark");

    assert!(bookmarks.is_bookmarked("https://html.spec.whatwg.org/"));
    assert!(
        bookmarks
            .add_bookmark("Forbidden", "chrome://bookmarks", "", 1)
            .is_err()
    );

    // Upserting an existing URL preserves its ID and updates metadata.
    let upserted = bookmarks
        .add_bookmark("Petal Start", "petal://home", "Quick Links", 1_700_000_004)
        .expect("upsert existing bookmark URL");
    assert_eq!(upserted.id, root_bm.id);
    assert_eq!(bookmarks.list_all().len(), 3);

    bookmarks
        .update_bookmark(
            spec_bm.id,
            "WHATWG DOM & HTML",
            "https://dom.spec.whatwg.org/",
            "Engineering/Standards",
        )
        .expect("update bookmark");
    bookmarks
        .move_to_folder(root_bm.id, "")
        .expect("move bookmark back to root");

    assert_eq!(
        bookmarks.list_folders(),
        vec![
            "Engineering/Rust".to_owned(),
            "Engineering/Standards".to_owned()
        ]
    );
    assert_eq!(
        bookmarks
            .bookmarks_in_folder(" \\Engineering//Rust/ ")
            .len(),
        1
    );
    assert_eq!(bookmarks.folder_tree().len(), 3);
    assert_eq!(bookmarks.search("whatwg").len(), 1);
    assert_eq!(bookmarks.search("engineering").len(), 2);

    let removed = bookmarks
        .remove_bookmark(spec_bm.id)
        .expect("remove bookmark");
    assert_eq!(removed.url, "https://dom.spec.whatwg.org/");
    assert_eq!(bookmarks.list_all().len(), 2);
}

#[test]
fn bookmarks_netscape_html_json_roundtrip_and_cloud_sync_ban() {
    let mut bookmarks = BookmarkManager::new();
    bookmarks
        .add_bookmark("Petal Home", "petal://home", "", 1_700_000_001)
        .expect("add root bookmark");
    let escaped_bm = bookmarks
        .add_bookmark(
            "Rust & <Friends> \"Guide\"",
            "https://www.rust-lang.org/learn?topic=ownership&ed=2024",
            "Engineering/Rust",
            1_700_000_002,
        )
        .expect("add escaped bookmark");

    // Netscape HTML export -> fresh `BookmarkManager` import round-trip.
    let html_payload = bookmarks.export_netscape_html();
    assert!(html_payload.starts_with("<!DOCTYPE NETSCAPE-Bookmark-file-1>"));
    let mut html_restored = BookmarkManager::new();
    let html_count = html_restored
        .import_netscape_html(&html_payload)
        .expect("import Netscape HTML");
    assert_eq!(html_count, 2);
    let imported_html = html_restored
        .find_by_url(&escaped_bm.url)
        .expect("escaped URL survived HTML round-trip");
    assert_eq!(imported_html.title, "Rust & <Friends> \"Guide\"");
    assert_eq!(imported_html.folder, "Engineering/Rust");
    assert_eq!(imported_html.created_at_secs, 1_700_000_002);

    // JSON export -> fresh `BookmarkManager` import round-trip.
    let json_payload = bookmarks.export_json();
    let mut json_restored = BookmarkManager::new();
    let json_count = json_restored
        .import_json(&json_payload)
        .expect("import JSON");
    assert_eq!(json_count, 2);
    let imported_json = json_restored
        .find_by_url(&escaped_bm.url)
        .expect("bookmark survived JSON round-trip");
    assert_eq!(imported_json.title, "Rust & <Friends> \"Guide\"");
    assert_eq!(imported_json.folder, "Engineering/Rust");

    // Section 5C cloud sync rejection (`BloatFeature::CloudSyncOrAccounts`).
    let sync_err = bookmarks
        .request_cloud_sync()
        .expect_err("cloud sync must be permanently rejected");
    assert_eq!(
        sync_err,
        FeatureError::Policy(PolicyError {
            forbidden_feature: BloatFeature::CloudSyncOrAccounts,
        })
    );
}

#[test]
fn downloads_sanitize_traversal_and_complete_pause_resume_retry_lifecycle() {
    assert_eq!(sanitize_filename("../../etc/shadow"), "shadow");
    assert_eq!(
        sanitize_filename("..\\..\\C:\\evil<payload>:1?.tar.gz.. "),
        "evilpayload1.tar.gz"
    );
    assert_eq!(sanitize_filename(".."), "download");

    let mut downloads = DownloadManager::new();
    assert!(
        downloads
            .start_download(
                ProfileMode::Normal,
                "chrome://downloads",
                "bad.bin",
                "/tmp",
                "application/octet-stream",
                None,
                1,
            )
            .is_err()
    );

    let archive_dl = downloads
        .start_download(
            ProfileMode::Normal,
            "https://releases.example.org/petal-win64.zip",
            "../../petal-win64.zip",
            "C:/Users/alice/Downloads/",
            "application/zip",
            Some(2_000),
            1_700_001_000,
        )
        .expect("start archive download");
    let initial = downloads.get(archive_dl).expect("archive item");
    assert_eq!(initial.filename, "petal-win64.zip");
    assert_eq!(
        initial.target_path,
        "C:/Users/alice/Downloads/petal-win64.zip"
    );
    assert_eq!(initial.state, DownloadState::Queued);

    downloads
        .update_progress(archive_dl, 500, None, 1_700_001_005)
        .expect("25% progress");
    assert_eq!(
        downloads.get(archive_dl).expect("item").progress_percent(),
        Some(25)
    );
    downloads.pause(archive_dl).expect("pause");
    assert_eq!(
        downloads.get(archive_dl).expect("item").state,
        DownloadState::Paused
    );
    downloads.resume(archive_dl).expect("resume");
    downloads
        .fail(archive_dl, "connection reset")
        .expect("fail");
    downloads
        .retry(archive_dl, 1_700_001_020)
        .expect("retry failed");
    assert_eq!(downloads.get(archive_dl).expect("item").bytes_received, 0);
    downloads
        .update_progress(archive_dl, 2_000, None, 1_700_001_030)
        .expect("auto-complete");
    assert_eq!(
        downloads.get(archive_dl).expect("item").state,
        DownloadState::Completed
    );

    let stream_dl = downloads
        .start_download(
            ProfileMode::Normal,
            "https://releases.example.org/notes.txt",
            "notes.txt",
            "/tmp/dl",
            "text/plain",
            None,
            1_700_001_040,
        )
        .expect("start stream download");
    downloads.cancel(stream_dl).expect("cancel");
    downloads
        .retry(stream_dl, 1_700_001_045)
        .expect("retry cancelled");
    downloads
        .complete(stream_dl, 1_700_001_050)
        .expect("explicit complete");
    assert_eq!(downloads.clear_completed(), 2);
    assert!(downloads.list_all().is_empty());
}

#[test]
fn history_ignores_incognito_and_deduplicates_searchable_normal_visits() {
    let mut history = HistoryManager::new();

    assert!(
        !history
            .record_visit(
                ProfileMode::Incognito,
                "https://private.example.org/secret",
                "Secret",
                1_700_001_050,
            )
            .expect("incognito visit ignored")
    );
    assert!(history.is_empty());

    history
        .record_visit(
            ProfileMode::Normal,
            "https://old.example.org/",
            "Old Archive",
            1_699_900_000,
        )
        .expect("older visit");
    history
        .record_visit(
            ProfileMode::Normal,
            "https://petal.dev/docs",
            "Petal Docs Draft",
            1_700_001_010,
        )
        .expect("first docs visit");
    history
        .record_visit(
            ProfileMode::Normal,
            "https://petal.dev/docs",
            "Petal Architecture Docs",
            1_700_001_060,
        )
        .expect("deduplicated docs visit");

    assert_eq!(history.len(), 2);
    let hits = history.search("architecture", 10);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].visit_count, 2);
    assert_eq!(history.to_history_records().len(), 2);
}

#[test]
fn clear_browsing_data_and_purge_incognito_downloads_coordinate_cleanly() {
    let mut downloads = DownloadManager::new();
    let mut history = HistoryManager::new();

    let recent_dl = downloads
        .start_download(
            ProfileMode::Normal,
            "https://releases.example.org/recent.zip",
            "recent.zip",
            "/tmp/dl",
            "application/zip",
            Some(100),
            1_700_001_000,
        )
        .expect("recent download");
    downloads
        .complete(recent_dl, 1_700_001_020)
        .expect("complete recent");

    let old_dl = downloads
        .start_download(
            ProfileMode::Normal,
            "https://releases.example.org/old.zip",
            "old.zip",
            "/tmp/dl",
            "application/zip",
            Some(100),
            1_699_900_000,
        )
        .expect("old download");
    downloads
        .complete(old_dl, 1_699_900_010)
        .expect("complete old");

    let active_dl = downloads
        .start_download(
            ProfileMode::Normal,
            "https://releases.example.org/live.iso",
            "live.iso",
            "/tmp/dl",
            "application/octet-stream",
            Some(10_000),
            1_700_001_040,
        )
        .expect("active download");
    downloads
        .update_progress(active_dl, 1_000, None, 1_700_001_045)
        .expect("keep in progress");

    let incog_dl = downloads
        .start_download(
            ProfileMode::Incognito,
            "https://private.example.org/secret.pdf",
            "secret.pdf",
            "/tmp/dl",
            "application/pdf",
            Some(512),
            1_700_001_050,
        )
        .expect("incognito download");
    assert_eq!(downloads.purge_incognito_downloads(), 1);
    assert!(downloads.get(incog_dl).is_none());

    history
        .record_visit(
            ProfileMode::Normal,
            "https://old.example.org/",
            "Old Archive",
            1_699_900_000,
        )
        .expect("older visit");
    history
        .record_visit(
            ProfileMode::Normal,
            "https://petal.dev/docs",
            "Petal Architecture Docs",
            1_700_001_060,
        )
        .expect("recent visit");

    let report = history.clear_browsing_data(
        ClearDataRequest {
            range: TimeRange::LastHour,
            scope: ClearDataScope::all(),
        },
        1_700_001_100,
        Some(&mut downloads),
    );
    assert_eq!(report.removed_history_entries, 1);
    assert_eq!(report.removed_downloads, 1);
    assert!(report.cleared_cache && report.cleared_cookies);
    assert_eq!(history.recent(5)[0].url, "https://old.example.org/");
    assert!(downloads.get(recent_dl).is_none());
    assert!(downloads.get(old_dl).is_some());
    assert!(downloads.get(active_dl).is_some());
}

#[test]
fn host_zoom_steps_persist_across_same_host_tabs_and_reset_cleanly() {
    assert!(!ZOOM_STEPS.is_empty());
    assert_zoom_eq(ZOOM_STEPS[0], MIN_ZOOM_FACTOR);
    assert_zoom_eq(*ZOOM_STEPS.last().expect("non-empty"), MAX_ZOOM_FACTOR);
    assert!(ZOOM_STEPS.windows(2).all(|pair| pair[0] < pair[1]));

    let mut engine = MockEngine::new();
    let mut zoom = HostZoomController::new();

    let docs_tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://Docs.Petal.dev/intro".to_owned(),
        )))
        .expect("create docs tab");
    let forum_tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://forum.example.org/".to_owned(),
        )))
        .expect("create forum tab");

    assert_zoom_eq(zoom.zoom_in(&mut engine, docs_tab).expect("zoom 1"), 1.10);
    assert_zoom_eq(zoom.zoom_in(&mut engine, docs_tab).expect("zoom 2"), 1.25);
    assert_zoom_eq(
        zoom.zoom_out(&mut engine, docs_tab).expect("zoom out"),
        1.10,
    );
    assert_zoom_eq(
        zoom.set_zoom(&mut engine, docs_tab, 1.50)
            .expect("set 1.50"),
        1.50,
    );

    let second_docs_tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://docs.petal.dev/memory-budget".to_owned(),
        )))
        .expect("create second tab on same host");
    assert_zoom_eq(
        engine
            .zoom_level(second_docs_tab)
            .expect("inherited host zoom"),
        1.50,
    );
    assert_zoom_eq(zoom.zoom_for_host("https://docs.petal.dev/other"), 1.50);
    assert_zoom_eq(
        engine.zoom_level(forum_tab).expect("unrelated host zoom"),
        DEFAULT_ZOOM_FACTOR,
    );

    assert_zoom_eq(
        zoom.reset_zoom(&mut engine, docs_tab).expect("reset zoom"),
        DEFAULT_ZOOM_FACTOR,
    );
    assert_zoom_eq(
        engine
            .zoom_level(second_docs_tab)
            .expect("same-host tab updated on reset"),
        DEFAULT_ZOOM_FACTOR,
    );
    assert!(zoom.clear_host_zoom("docs.petal.dev"));
}

#[test]
fn tab_controls_mute_find_in_page_devtools_and_headless_pdf_guard() {
    let mut engine = MockEngine::new();
    let mut finder = FindInPageController::new();

    let docs_tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://docs.petal.dev/controls".to_owned(),
        )))
        .expect("create docs tab");
    let media_tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://media.example.org/".to_owned(),
        )))
        .expect("create media tab");

    assert!(TabControlsController::toggle_audio_mute(&mut engine, docs_tab).expect("mute"));
    assert!(!TabControlsController::toggle_audio_mute(&mut engine, docs_tab).expect("unmute"));
    TabControlsController::mute_tabs(&mut engine, &[docs_tab, media_tab], true).expect("bulk mute");
    assert!(engine.is_audio_muted(docs_tab).expect("docs muted"));
    assert!(engine.is_audio_muted(media_tab).expect("media muted"));

    engine
        .set_mock_document_text(
            docs_tab,
            "SQLite WAL cap, SQLite page cache, sqlite zero mmap",
        )
        .expect("set document text");
    let first_hit = finder
        .start_search(&mut engine, docs_tab, "sqlite", false)
        .expect("start search");
    assert_eq!(first_hit.total_matches, 3);
    assert_eq!(first_hit.active_match_ordinal, 1);
    assert_eq!(
        finder
            .find_next(&mut engine, docs_tab)
            .expect("find next")
            .active_match_ordinal,
        2
    );
    assert_eq!(
        finder
            .find_previous(&mut engine, docs_tab)
            .expect("find previous")
            .active_match_ordinal,
        1
    );
    finder
        .stop_search(&mut engine, docs_tab)
        .expect("stop search");
    assert!(finder.active_state(docs_tab).is_none());

    let base_uss = engine
        .tab_snapshot(docs_tab)
        .expect("base snap")
        .simulated_uss_bytes;
    assert!(TabControlsController::toggle_devtools(&mut engine, docs_tab).expect("open DevTools"));
    assert!(
        engine
            .tab_snapshot(docs_tab)
            .expect("open snap")
            .simulated_uss_bytes
            > base_uss
    );
    assert!(
        !TabControlsController::toggle_devtools(&mut engine, docs_tab).expect("close DevTools")
    );

    let pdf_bytes = TabControlsController::print_to_pdf_headless(
        &mut engine,
        docs_tab,
        PrintToPdfOptions::default(),
    )
    .expect("headless PDF");
    assert!(pdf_bytes.starts_with(b"%PDF-1.4"));
    assert!(pdf_bytes.ends_with(b"%%EOF\n"));

    let preview_err = TabControlsController::request_webui_print_preview()
        .expect_err("heavy WebUI Print Preview must be banned");
    assert_eq!(
        preview_err,
        FeatureError::Policy(PolicyError {
            forbidden_feature: BloatFeature::HeavyWebUiSettingsOrPrintPreview,
        })
    );
}

#[test]
fn reload_modes_rotate_clean_process_pid_and_omnibox_resolves_targets() {
    assert_eq!(
        resolve_omnibox_input(" petal://home ").expect("home surface"),
        NavigationTarget::NativeHome
    );
    assert_eq!(
        resolve_omnibox_input("PETAL://BOOKMARKS").expect("bookmarks surface"),
        NavigationTarget::NativeBookmarks
    );
    assert_eq!(
        resolve_omnibox_input("petal.dev/architecture").expect("bare domain"),
        NavigationTarget::Url("https://petal.dev/architecture".to_owned())
    );
    assert!(resolve_omnibox_input("chrome://version").is_err());
    assert!(resolve_omnibox_input("chrome-extension://abcdef/popup.html").is_err());

    let mut engine = MockEngine::new();
    let nav_tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
        .expect("create NativeHome tab");
    assert_eq!(engine.active_renderer_count(), 0);

    NavigationController::navigate_omnibox(&mut engine, nav_tab, "petal.dev/phase1")
        .expect("omnibox bare domain");
    let initial_pid = engine
        .tab_snapshot(nav_tab)
        .expect("snap")
        .renderer_pid
        .expect("renderer allocated");

    engine.clear_recorded_events();
    ReloadController::reload_normal(&mut engine, nav_tab).expect("normal reload");
    ReloadController::reload_bypassing_cache(&mut engine, nav_tab).expect("bypass cache reload");
    ReloadController::reload_clean_process(&mut engine, nav_tab).expect("clean process reload");

    let rotated_pid = engine
        .tab_snapshot(nav_tab)
        .expect("snap after clean reload")
        .renderer_pid
        .expect("fresh renderer PID");
    assert_ne!(initial_pid, rotated_pid);
    assert_eq!(
        engine.recorded_events(),
        &[
            EngineEvent::TabReloaded {
                tab: nav_tab,
                mode: ReloadMode::Normal,
                renderer_pid: Some(initial_pid),
            },
            EngineEvent::TabReloaded {
                tab: nav_tab,
                mode: ReloadMode::BypassingCache,
                renderer_pid: Some(initial_pid),
            },
            EngineEvent::TabReloaded {
                tab: nav_tab,
                mode: ReloadMode::CleanProcess,
                renderer_pid: Some(rotated_pid),
            },
        ]
    );
}

#[test]
fn navigation_back_forward_and_duplicate_tab_with_history_preserve_stacks() {
    let mut engine = MockEngine::new();
    let mut tabs = TabManager::new();

    let nav_tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
        .expect("create NativeHome tab");
    tabs.open_tab(
        nav_tab,
        ProfileMode::Normal,
        NavigationTarget::NativeHome,
        "Petal Home",
        false,
    )
    .expect("register nav tab");

    NavigationController::navigate_omnibox(&mut engine, nav_tab, "petal.dev/phase1")
        .expect("navigate phase1");
    NavigationController::navigate_omnibox(&mut engine, nav_tab, "https://petal.dev/phase2")
        .expect("navigate phase2");
    NavigationController::navigate_omnibox(&mut engine, nav_tab, "petal://bookmarks")
        .expect("navigate native bookmarks");
    assert_eq!(engine.active_renderer_count(), 0);

    assert!(NavigationController::go_back(&mut engine, nav_tab).expect("go back"));
    assert_eq!(
        engine.tab_snapshot(nav_tab).expect("back snap").target,
        NavigationTarget::Url("https://petal.dev/phase2".to_owned())
    );
    assert_eq!(engine.active_renderer_count(), 1);

    let synced_history = engine.serialize_history(nav_tab).expect("serialize");
    tabs.update_tab_navigation(
        nav_tab,
        NavigationTarget::Url("https://petal.dev/phase2".to_owned()),
        "Phase 2",
        synced_history,
    )
    .expect("sync tab manager");

    let cloned_tab = NavigationController::duplicate_tab_with_history(&mut engine, nav_tab)
        .expect("duplicate tab with history");
    tabs.duplicate_tab(nav_tab, cloned_tab)
        .expect("duplicate in TabManager");

    assert!(NavigationController::go_back(&mut engine, cloned_tab).expect("clone go back"));
    assert_eq!(
        engine
            .tab_snapshot(cloned_tab)
            .expect("clone back snap")
            .target,
        NavigationTarget::Url("https://petal.dev/phase1".to_owned())
    );
    assert!(NavigationController::go_forward(&mut engine, cloned_tab).expect("clone go forward"));
    assert!(
        NavigationController::go_forward(&mut engine, cloned_tab).expect("clone forward to native")
    );
    assert_eq!(
        engine
            .tab_snapshot(cloned_tab)
            .expect("clone forward snap")
            .target,
        NavigationTarget::NativeBookmarks
    );
    assert_eq!(
        engine
            .tab_snapshot(nav_tab)
            .expect("source unchanged")
            .target,
        NavigationTarget::Url("https://petal.dev/phase2".to_owned())
    );
}

#[test]
fn section_5a_feature_coverage_and_section_5c_bloat_matrix_complete() {
    let codes: Vec<&'static str> = ALL_SECTION_5A_FEATURES
        .iter()
        .copied()
        .map(Section5AFeature::code)
        .collect();
    assert_eq!(
        codes,
        vec![
            "5A.1", "5A.2", "5A.3", "5A.4", "5A.7", "5A.8", "5A.9", "5A.10"
        ]
    );

    for feature in ALL_SECTION_5A_FEATURES {
        let code = match feature {
            Section5AFeature::TabsAndSessionRestore => "5A.1",
            Section5AFeature::TabGroups => "5A.2",
            Section5AFeature::IncognitoMode => "5A.3",
            Section5AFeature::LocalBookmarks => "5A.4",
            Section5AFeature::DownloadManager => "5A.7",
            Section5AFeature::BrowsingHistory => "5A.8",
            Section5AFeature::TabControlsAndZoom => "5A.9",
            Section5AFeature::ReloadAndNavigation => "5A.10",
        };
        assert_eq!(feature.code(), code);
    }

    let all_bloat_features = [
        BloatFeature::LocalLlmOrAiSidebar,
        BloatFeature::CryptoWeb3Rewards,
        BloatFeature::CloudSyncOrAccounts,
        BloatFeature::TelemetryOrFieldTrials,
        BloatFeature::SpeculativePreloading,
        BloatFeature::NewsFeedsOrSponsoredNtp,
        BloatFeature::BuiltInVpnOrSocialSidebar,
        BloatFeature::BackgroundProcessesOrStartupBoost,
        BloatFeature::PrivacySandbox,
        BloatFeature::HeavyWebUiSettingsOrPrintPreview,
    ];

    for bloat in all_bloat_features {
        match bloat {
            BloatFeature::LocalLlmOrAiSidebar
            | BloatFeature::CryptoWeb3Rewards
            | BloatFeature::CloudSyncOrAccounts
            | BloatFeature::TelemetryOrFieldTrials
            | BloatFeature::SpeculativePreloading
            | BloatFeature::NewsFeedsOrSponsoredNtp
            | BloatFeature::BuiltInVpnOrSocialSidebar
            | BloatFeature::BackgroundProcessesOrStartupBoost
            | BloatFeature::PrivacySandbox
            | BloatFeature::HeavyWebUiSettingsOrPrintPreview => {}
        }

        let err = ensure_feature_allowed(bloat).expect_err("Section 5C bloat must be rejected");
        assert_eq!(err.forbidden_feature, bloat);
        let feature_err = FeatureError::from(err);
        assert!(matches!(feature_err, FeatureError::Policy(_)));
        assert!(!feature_err.to_string().is_empty());
    }
}
