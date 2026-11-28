//! Phase 3 integration suite verifying Petal's 4-state tab lifecycle machine, injectable
//! deterministic [`TestClock`] thresholds (`15–30 s`, `60 s`, `2–3 min`, `5–10 min`),
//! 5-tier discard priority ordering, pure precondition & rollback guarantees against Rust/C++
//! state divergence, and `Incognito` zero-disk / zero-form-data discard isolation.

#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use petal_core::lifecycle::{
    Clock, DiscardTier, InMemoryNormalDiscardStore, LifecycleError, LifecycleInstant,
    LifecyclePolicy, MonotonicClock, NormalDiscardStore, TabActivitySignals, TabLifecycleManager,
    TestClock, TransitionPreconditionInput, TransitionReason, TransitionRejection,
    classify_discard_tier, validate_transition_preconditions,
};
use petal_core::{
    CreateTabRequest, EngineAdapter, EngineError, EngineEventCallback, FindInPageOptions,
    FindInPageResult, HistoryEntry, MemoryPressureLevel, MemoryPurgeReport, MockEngine,
    MockEngineConfig, NavigationTarget, PSS_TARGETS, PrintToPdfOptions, ProfileMode, ReloadMode,
    RendererProcessInfo, SerializedHistory, TabId, TabLifecycleState, TabSnapshot,
};

/// Fault-injecting wrapper around [`MockEngine`] to prove zero Rust/C++ state divergence
/// even when `EngineAdapter` calls fail mid-transition.
struct FaultInjectingEngine {
    inner: MockEngine,
    set_lifecycle_calls: usize,
    fail_next_set_lifecycle: Option<EngineError>,
    fail_next_serialize_history: Option<EngineError>,
    fail_next_restore_history: Option<EngineError>,
}

impl FaultInjectingEngine {
    fn new() -> Self {
        Self {
            inner: MockEngine::with_config(MockEngineConfig {
                max_renderer_pool_slots: 64,
                initial_pid: 20_000,
            }),
            set_lifecycle_calls: 0,
            fail_next_set_lifecycle: None,
            fail_next_serialize_history: None,
            fail_next_restore_history: None,
        }
    }
}

impl EngineAdapter for FaultInjectingEngine {
    fn create_tab(&mut self, request: CreateTabRequest) -> Result<TabId, EngineError> {
        self.inner.create_tab(request)
    }

    fn destroy_tab(&mut self, tab: TabId) -> Result<(), EngineError> {
        self.inner.destroy_tab(tab)
    }

    fn navigate(&mut self, tab: TabId, target: NavigationTarget) -> Result<(), EngineError> {
        self.inner.navigate(tab, target)
    }

    fn go_back(&mut self, tab: TabId) -> Result<bool, EngineError> {
        self.inner.go_back(tab)
    }

    fn go_forward(&mut self, tab: TabId) -> Result<bool, EngineError> {
        self.inner.go_forward(tab)
    }

    fn serialize_history(&self, tab: TabId) -> Result<SerializedHistory, EngineError> {
        if let Some(err) = &self.fail_next_serialize_history {
            return Err(err.clone());
        }
        self.inner.serialize_history(tab)
    }

    fn restore_history(
        &mut self,
        tab: TabId,
        history: SerializedHistory,
    ) -> Result<(), EngineError> {
        if let Some(err) = self.fail_next_restore_history.take() {
            return Err(err);
        }
        self.inner.restore_history(tab, history)
    }

    fn set_lifecycle_state(
        &mut self,
        tab: TabId,
        state: TabLifecycleState,
    ) -> Result<(), EngineError> {
        self.set_lifecycle_calls += 1;
        if let Some(err) = self.fail_next_set_lifecycle.take() {
            return Err(err);
        }
        self.inner.set_lifecycle_state(tab, state)
    }

    fn reload(&mut self, tab: TabId, mode: ReloadMode) -> Result<(), EngineError> {
        self.inner.reload(tab, mode)
    }

    fn set_audio_muted(&mut self, tab: TabId, muted: bool) -> Result<(), EngineError> {
        self.inner.set_audio_muted(tab, muted)
    }

    fn is_audio_muted(&self, tab: TabId) -> Result<bool, EngineError> {
        self.inner.is_audio_muted(tab)
    }

    fn set_zoom_level(&mut self, tab: TabId, zoom_factor: f64) -> Result<(), EngineError> {
        self.inner.set_zoom_level(tab, zoom_factor)
    }

    fn zoom_level(&self, tab: TabId) -> Result<f64, EngineError> {
        self.inner.zoom_level(tab)
    }

    fn find_in_page(
        &mut self,
        tab: TabId,
        query: &str,
        options: FindInPageOptions,
    ) -> Result<FindInPageResult, EngineError> {
        self.inner.find_in_page(tab, query, options)
    }

    fn stop_find_in_page(&mut self, tab: TabId) -> Result<(), EngineError> {
        self.inner.stop_find_in_page(tab)
    }

    fn toggle_devtools(&mut self, tab: TabId) -> Result<bool, EngineError> {
        self.inner.toggle_devtools(tab)
    }

    fn print_to_pdf(
        &mut self,
        tab: TabId,
        options: PrintToPdfOptions,
    ) -> Result<Vec<u8>, EngineError> {
        self.inner.print_to_pdf(tab, options)
    }

    fn purge_memory(
        &mut self,
        level: MemoryPressureLevel,
    ) -> Result<MemoryPurgeReport, EngineError> {
        self.inner.purge_memory(level)
    }

    fn active_renderer_count(&self) -> u32 {
        self.inner.active_renderer_count()
    }

    fn renderer_processes(&self) -> Vec<RendererProcessInfo> {
        self.inner.renderer_processes()
    }

    fn tab_snapshot(&self, tab: TabId) -> Option<TabSnapshot> {
        self.inner.tab_snapshot(tab)
    }

    fn terminate_extension_service_worker(
        &mut self,
        extension_id: &str,
    ) -> Result<bool, EngineError> {
        self.inner.terminate_extension_service_worker(extension_id)
    }

    fn set_event_callback(&mut self, callback: Option<EngineEventCallback>) {
        self.inner.set_event_callback(callback);
    }

    fn shutdown(&mut self) -> Result<(), EngineError> {
        self.inner.shutdown()
    }
}

fn spawn_web_tab<E: EngineAdapter, C: Clock, S: NormalDiscardStore>(
    engine: &mut E,
    manager: &mut TabLifecycleManager<C, S>,
    profile: ProfileMode,
    url: &str,
    title: &str,
    pinned: bool,
    make_active: bool,
) -> TabId {
    let target = NavigationTarget::Url(url.to_owned());
    let tab_id = engine
        .create_tab(CreateTabRequest {
            profile,
            initial_target: target.clone(),
            pinned,
        })
        .expect("create web tab");
    let snap = engine.tab_snapshot(tab_id).expect("snapshot");
    manager
        .register_tab(
            tab_id,
            profile,
            target,
            title,
            pinned,
            make_active,
            snap.simulated_pss_bytes,
        )
        .expect("register web tab");
    tab_id
}

fn seed_two_entry_history<E: EngineAdapter>(
    engine: &mut E,
    tab_id: TabId,
    first_url: &str,
    first_title: &str,
    second_url: &str,
    second_title: &str,
    scroll_y_px: u32,
) {
    engine
        .restore_history(
            tab_id,
            SerializedHistory {
                entries: vec![
                    HistoryEntry {
                        target: NavigationTarget::Url(first_url.to_owned()),
                        title: first_title.to_owned(),
                        scroll_y_px: 50,
                    },
                    HistoryEntry {
                        target: NavigationTarget::Url(second_url.to_owned()),
                        title: second_title.to_owned(),
                        scroll_y_px,
                    },
                ],
                current_index: 1,
            },
        )
        .expect("seed two-entry history");
}

fn spawn_three_normal_tabs(
    engine: &mut MockEngine,
    manager: &mut TabLifecycleManager<TestClock, InMemoryNormalDiscardStore>,
    prefix: &str,
) -> (TabId, TabId, TabId) {
    let a = spawn_web_tab(
        engine,
        manager,
        ProfileMode::Normal,
        &format!("https://{prefix}-a.example.org"),
        "Tab A",
        false,
        true,
    );
    let b = spawn_web_tab(
        engine,
        manager,
        ProfileMode::Normal,
        &format!("https://{prefix}-b.example.org"),
        "Tab B",
        false,
        true,
    );
    let fg = spawn_web_tab(
        engine,
        manager,
        ProfileMode::Normal,
        &format!("https://{prefix}-fg.example.org"),
        "Foreground",
        false,
        true,
    );
    (a, b, fg)
}

#[test]
fn deterministic_aggressive_timer_thresholds_15s_60s_2m_5m_zero_sleep() {
    let wall_start = Instant::now();
    let clock = TestClock::new();
    let mut engine = MockEngine::new();
    let mut manager = TabLifecycleManager::new(
        clock.clone(),
        LifecyclePolicy::aggressive(), // 15 s / 60 s / 2 min (120 s) / 5 min (300 s)
        InMemoryNormalDiscardStore::new(),
    )
    .expect("aggressive policy valid");
    let (bg_calm, bg_pressure, fg_tab) =
        spawn_three_normal_tabs(&mut engine, &mut manager, "aggressive");

    // 14.999 s -> Active; 15.000 s -> BackgroundThrottled.
    clock.advance_millis(14_999);
    assert!(
        manager
            .tick(&mut engine, None)
            .expect("t")
            .throttled
            .is_empty()
    );
    clock.advance_millis(1);
    assert_eq!(
        manager.tick(&mut engine, None).expect("t").throttled,
        vec![bg_calm, bg_pressure]
    );
    assert_eq!(
        manager.get_tab(fg_tab).expect("fg").state,
        TabLifecycleState::Active
    );

    // 59.999 s -> BackgroundThrottled; 60.000 s -> Frozen.
    clock.advance_millis(44_999);
    assert!(
        manager
            .tick(&mut engine, None)
            .expect("t")
            .frozen
            .is_empty()
    );
    clock.advance_millis(1);
    assert_eq!(
        manager.tick(&mut engine, None).expect("t").frozen,
        vec![bg_calm, bg_pressure]
    );

    // 119.999 s -> Frozen; 120.000 s (2 min) -> Discarded under Moderate (not calm).
    let moderate = Some(MemoryPressureLevel::Moderate);
    clock.advance_millis(59_999);
    assert!(
        manager
            .tick(&mut engine, moderate)
            .expect("t")
            .discarded
            .is_empty()
    );
    clock.advance_millis(1);
    assert!(
        manager
            .tick(&mut engine, None)
            .expect("calm")
            .discarded
            .is_empty()
    );
    assert_eq!(
        manager.tick(&mut engine, moderate).expect("p").discarded,
        vec![bg_calm, bg_pressure]
    );
    assert_eq!(engine.active_renderer_count(), 1);

    // Reactivate bg_calm and refocus fg_tab to prove calm 5 min (300 s) idle discard.
    manager.activate_tab(&mut engine, bg_calm).expect("wake");
    manager.activate_tab(&mut engine, fg_tab).expect("refocus");
    clock.advance_millis(299_999);
    assert!(
        manager
            .tick(&mut engine, None)
            .expect("t")
            .discarded
            .is_empty()
    );
    assert_eq!(
        manager.get_tab(bg_calm).expect("calm").state,
        TabLifecycleState::Frozen
    );
    clock.advance_millis(1);
    assert_eq!(
        manager.tick(&mut engine, None).expect("300s").discarded,
        vec![bg_calm]
    );
    manager.verify_all_invariants(&engine).expect("invariants");
    assert!(wall_start.elapsed() < Duration::from_secs(1));
}

#[test]
fn deterministic_relaxed_timer_thresholds_30s_60s_3m_10m_zero_sleep() {
    let wall_start = Instant::now();
    let clock = TestClock::new();
    let mut engine = MockEngine::new();
    let mut manager = TabLifecycleManager::new(
        clock.clone(),
        LifecyclePolicy::relaxed(), // 30 s / 60 s / 3 min (180 s) / 10 min (600 s)
        InMemoryNormalDiscardStore::new(),
    )
    .expect("relaxed policy valid");

    let t_relaxed = spawn_web_tab(
        &mut engine,
        &mut manager,
        ProfileMode::Normal,
        "https://relaxed.example.org",
        "Relaxed Tab",
        false,
        true,
    );
    let t_pressure_3m = spawn_web_tab(
        &mut engine,
        &mut manager,
        ProfileMode::Normal,
        "https://pressure3m.example.org",
        "Pressure 3m Tab",
        false,
        true,
    );
    let _fg = spawn_web_tab(
        &mut engine,
        &mut manager,
        ProfileMode::Normal,
        "https://fg.example.org",
        "FG",
        false,
        true,
    );

    // 29.999 s -> Active; 30.000 s -> BackgroundThrottled.
    clock.advance_millis(29_999);
    assert!(
        manager
            .tick(&mut engine, None)
            .expect("t")
            .throttled
            .is_empty()
    );
    clock.advance_millis(1);
    assert_eq!(
        manager.tick(&mut engine, None).expect("t").throttled,
        vec![t_relaxed, t_pressure_3m]
    );

    // 60.000 s -> Frozen.
    clock.advance_secs(30);
    assert_eq!(
        manager.tick(&mut engine, None).expect("t").frozen,
        vec![t_relaxed, t_pressure_3m]
    );

    // Pin t_relaxed temporarily so only t_pressure_3m discards at 3 min (180 s) Moderate pressure.
    manager
        .update_signals(t_relaxed, |s| s.pinned = true)
        .expect("pin");
    clock.advance_millis(119_999);
    assert!(
        manager
            .tick(&mut engine, Some(MemoryPressureLevel::Moderate))
            .expect("t")
            .discarded
            .is_empty()
    );
    clock.advance_millis(1);
    assert_eq!(
        manager
            .tick(&mut engine, Some(MemoryPressureLevel::Moderate))
            .expect("t")
            .discarded,
        vec![t_pressure_3m]
    );

    // Unpin t_relaxed: still Frozen at 599.999 s calm, Discarded at exactly 600.000 s (10 min).
    manager
        .update_signals(t_relaxed, |s| s.pinned = false)
        .expect("unpin");
    clock.advance_millis(419_999);
    assert!(
        manager
            .tick(&mut engine, None)
            .expect("t")
            .discarded
            .is_empty()
    );
    clock.advance_millis(1);
    assert_eq!(
        manager.tick(&mut engine, None).expect("t").discarded,
        vec![t_relaxed]
    );
    manager.verify_all_invariants(&engine).expect("invariants");
    assert!(wall_start.elapsed() < Duration::from_secs(1));
}

struct FiveTierTabs {
    t1_active: TabId,
    t1_audible: TabId,
    t1_capture: TabId,
    t1_devtools: TabId,
    t2_pinned: TabId,
    t2_form_dirty: TabId,
    t3_socket: TabId,
    t4_older: TabId,
    t4_newer: TabId,
    t5_collapsed: TabId,
    t5_never_activated: TabId,
}

fn setup_five_tier_tabs(
    clock: &TestClock,
    engine: &mut MockEngine,
    manager: &mut TabLifecycleManager<TestClock, InMemoryNormalDiscardStore>,
) -> FiveTierTabs {
    let mut next_tab = |url: &str, title: &str, pinned: bool, active: bool| {
        clock.advance_secs(1);
        spawn_web_tab(
            engine,
            manager,
            ProfileMode::Normal,
            url,
            title,
            pinned,
            active,
        )
    };

    let t1_audible = next_tab("https://music.example.org", "Audible Music", false, true);
    let t1_capture = next_tab("https://meet.example.org", "WebRTC Call", false, true);
    let t1_devtools = next_tab("https://debug.example.org", "DevTools App", false, true);
    let t2_pinned = next_tab("https://mail.example.org", "Pinned Mail", true, true);
    let t2_form_dirty = next_tab("https://taxform.example.org", "Unsaved Form", false, true);
    let t3_socket = next_tab("https://chat.example.org", "Live Chat", false, true);
    let t4_older = next_tab("https://article-old.example.org", "Older", false, true);
    let t4_newer = next_tab("https://article-new.example.org", "Newer", false, true);
    let t5_collapsed = next_tab("https://group.example.org", "Collapsed", false, true);
    let t1_active = next_tab("https://foreground.example.org", "Active", false, true);
    let t5_never_activated = next_tab("https://bg.example.org", "Never Active", false, false);

    manager
        .update_signals(t1_audible, |s| s.is_audible = true)
        .expect("audible");
    manager
        .update_signals(t1_capture, |s| s.has_media_capture = true)
        .expect("capture");
    engine.toggle_devtools(t1_devtools).expect("open devtools");
    manager
        .update_signals(t1_devtools, |s| s.devtools_open = true)
        .expect("devtools");
    manager
        .set_form_data(t2_form_dirty, vec![("k".to_owned(), "v".to_owned())])
        .expect("form");
    manager
        .update_signals(t3_socket, |s| s.has_live_connection = true)
        .expect("ws");
    manager
        .update_signals(t5_collapsed, |s| s.in_collapsed_group = true)
        .expect("collapsed");

    FiveTierTabs {
        t1_active,
        t1_audible,
        t1_capture,
        t1_devtools,
        t2_pinned,
        t2_form_dirty,
        t3_socket,
        t4_older,
        t4_newer,
        t5_collapsed,
        t5_never_activated,
    }
}

#[test]
fn five_tier_discard_priority_strict_order_and_tier1_immunity() {
    let clock = TestClock::new();
    let mut engine = MockEngine::with_config(MockEngineConfig {
        max_renderer_pool_slots: 32,
        initial_pid: 12_000,
    });
    let mut manager = TabLifecycleManager::new(
        clock.clone(),
        LifecyclePolicy::default(),
        InMemoryNormalDiscardStore::new(),
    )
    .expect("default policy");
    let tabs = setup_five_tier_tabs(&clock, &mut engine, &mut manager);

    // Confirm pure 5-tier classification across every tier.
    for (id, expected) in [
        (tabs.t1_active, DiscardTier::Tier1Protected),
        (tabs.t1_audible, DiscardTier::Tier1Protected),
        (tabs.t1_capture, DiscardTier::Tier1Protected),
        (tabs.t1_devtools, DiscardTier::Tier1Protected),
        (tabs.t2_pinned, DiscardTier::Tier2PinnedOrFormDirty),
        (tabs.t2_form_dirty, DiscardTier::Tier2PinnedOrFormDirty),
        (tabs.t3_socket, DiscardTier::Tier3InteractiveBackground),
        (tabs.t4_older, DiscardTier::Tier4StandardBackground),
        (tabs.t5_collapsed, DiscardTier::Tier5Disposable),
        (tabs.t5_never_activated, DiscardTier::Tier5Disposable),
    ] {
        assert_eq!(manager.get_tab(id).expect("tab").discard_tier(), expected);
    }

    // Moderate pressure discards strictly Tier 5 -> Tier 4 -> Tier 3; Tier 2 freezes; Tier 1 stays Active.
    let moderate_report = manager
        .handle_memory_pressure(&mut engine, MemoryPressureLevel::Moderate, None)
        .expect("moderate pressure");
    assert_eq!(
        moderate_report.discarded,
        vec![
            tabs.t5_collapsed,
            tabs.t5_never_activated,
            tabs.t4_older,
            tabs.t4_newer,
            tabs.t3_socket,
        ]
    );
    assert_eq!(
        manager.get_tab(tabs.t2_pinned).expect("t2p").state,
        TabLifecycleState::Frozen
    );
    assert_eq!(
        manager.get_tab(tabs.t2_form_dirty).expect("t2f").state,
        TabLifecycleState::Frozen
    );
    manager.verify_all_invariants(&engine).expect("invariants");

    // Critical pressure reclaims Tier 2 (pinned -> form-dirty by LRU), while ALL Tier 1 tabs survive!
    let critical_report = manager
        .handle_memory_pressure(&mut engine, MemoryPressureLevel::Critical, None)
        .expect("critical pressure");
    assert_eq!(
        critical_report.discarded,
        vec![tabs.t2_pinned, tabs.t2_form_dirty]
    );

    for protected in [
        tabs.t1_active,
        tabs.t1_audible,
        tabs.t1_capture,
        tabs.t1_devtools,
    ] {
        assert_eq!(
            manager.get_tab(protected).expect("t1").state,
            TabLifecycleState::Active
        );
        assert!(
            engine
                .tab_snapshot(protected)
                .expect("snap")
                .renderer_pid
                .is_some()
        );
    }
    assert_eq!(engine.active_renderer_count(), 4);
    manager.verify_all_invariants(&engine).expect("invariants");
}

#[test]
fn pure_preconditions_reject_invalid_transitions_before_engine_calls() {
    let clock = TestClock::new();
    let mut engine = FaultInjectingEngine::new();
    let mut manager = TabLifecycleManager::new(
        clock,
        LifecyclePolicy::aggressive(),
        InMemoryNormalDiscardStore::new(),
    )
    .expect("policy");

    let home_id = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
        .expect("home");
    manager
        .register_tab(
            home_id,
            ProfileMode::Normal,
            NavigationTarget::NativeHome,
            "Petal Home",
            false,
            false,
            0,
        )
        .expect("reg home");

    let bg_tab = spawn_web_tab(
        &mut engine,
        &mut manager,
        ProfileMode::Normal,
        "https://docs.example.org/page1",
        "Page 1",
        false,
        true,
    );
    manager
        .set_form_data(bg_tab, vec![("note".to_owned(), "keep me".to_owned())])
        .expect("set form");

    let fg_tab = spawn_web_tab(
        &mut engine,
        &mut manager,
        ProfileMode::Normal,
        "https://active.example.org",
        "Active",
        false,
        true,
    );

    let calls_before = engine.set_lifecycle_calls;
    assert_eq!(
        manager.discard_tab(&mut engine, home_id, TransitionReason::ManualDiscard),
        Err(LifecycleError::Rejected(
            TransitionRejection::NativeSurfaceHasNoRenderer
        ))
    );
    assert_eq!(
        manager.discard_tab(&mut engine, fg_tab, TransitionReason::ManualDiscard),
        Err(LifecycleError::Rejected(
            TransitionRejection::ActiveForegroundTabProtected
        ))
    );
    assert_eq!(
        manager.discard_tab(&mut engine, bg_tab, TransitionReason::IdleDiscardElapsed),
        Err(LifecycleError::Rejected(
            TransitionRejection::ProtectedByTier2 {
                tier: DiscardTier::Tier2PinnedOrFormDirty
            }
        ))
    );
    assert_eq!(
        engine.set_lifecycle_calls, calls_before,
        "pure rejections must occur before calling EngineAdapter"
    );

    let pure_rej = validate_transition_preconditions(
        &TransitionPreconditionInput {
            tab_id: bg_tab,
            profile: ProfileMode::Normal,
            current_state: TabLifecycleState::Discarded,
            signals: TabActivitySignals::default(),
            engine_snapshot: None,
        },
        TabLifecycleState::Frozen,
        TransitionReason::FreezeElapsed,
    );
    assert_eq!(
        pure_rej,
        Err(TransitionRejection::InvalidStateEdge {
            from: TabLifecycleState::Discarded,
            to: TabLifecycleState::Frozen
        })
    );
}

fn setup_frozen_tab_with_fault_engine() -> (
    FaultInjectingEngine,
    TabLifecycleManager<TestClock, InMemoryNormalDiscardStore>,
    TabId,
    TabId,
) {
    let clock = TestClock::new();
    let mut engine = FaultInjectingEngine::new();
    let mut manager = TabLifecycleManager::new(
        clock.clone(),
        LifecyclePolicy::aggressive(),
        InMemoryNormalDiscardStore::new(),
    )
    .expect("policy");

    let bg_tab = spawn_web_tab(
        &mut engine,
        &mut manager,
        ProfileMode::Normal,
        "https://docs.example.org/page1",
        "Page 1",
        false,
        true,
    );
    engine
        .navigate(
            bg_tab,
            NavigationTarget::Url("https://docs.example.org/page2".to_owned()),
        )
        .expect("nav page2");
    manager
        .set_form_data(bg_tab, vec![("note".to_owned(), "keep me".to_owned())])
        .expect("set form");
    let fg_tab = spawn_web_tab(
        &mut engine,
        &mut manager,
        ProfileMode::Normal,
        "https://active.example.org",
        "Active",
        false,
        true,
    );

    clock.advance_secs(60);
    manager.tick(&mut engine, None).expect("freeze at 60s");
    (engine, manager, bg_tab, fg_tab)
}

#[test]
fn fault_injecting_engine_and_storage_prevent_rust_cpp_divergence() {
    let (mut engine, mut manager, bg_tab, fg_tab) = setup_frozen_tab_with_fault_engine();
    let crit = TransitionReason::MemoryPressureCritical;

    // 1. Failing serialize_history keeps Rust & Engine Frozen with 0 SQLite writes.
    engine.fail_next_serialize_history = Some(EngineError::BackendUnavailable("IPC".to_owned()));
    assert!(matches!(
        manager.discard_tab(&mut engine, bg_tab, crit),
        Err(LifecycleError::Engine(_))
    ));
    engine.fail_next_serialize_history = None;
    assert_eq!(manager.persistence().normal_store().disk_write_count(), 0);
    manager.verify_all_invariants(&engine).expect("zero drift");

    // 2. Failing set_lifecycle_state(Discarded) keeps Rust & Engine Frozen with 0 SQLite writes.
    engine.fail_next_set_lifecycle = Some(EngineError::BackendUnavailable("busy".to_owned()));
    assert!(matches!(
        manager.discard_tab(&mut engine, bg_tab, crit),
        Err(LifecycleError::Engine(_))
    ));
    assert_eq!(manager.persistence().normal_store().disk_write_count(), 0);
    manager.verify_all_invariants(&engine).expect("zero drift");

    // 3. Failing SQLite save triggers transactional rollback back to Frozen with live renderer.
    manager
        .persistence_mut()
        .normal_store_mut()
        .inject_save_failure();
    assert!(matches!(
        manager.discard_tab(&mut engine, bg_tab, crit),
        Err(LifecycleError::Storage(_))
    ));
    assert_eq!(
        manager.get_tab(bg_tab).expect("bg").state,
        TabLifecycleState::Frozen
    );
    assert!(
        engine
            .tab_snapshot(bg_tab)
            .expect("snap")
            .renderer_pid
            .is_some()
    );
    manager.verify_all_invariants(&engine).expect("zero drift");

    // 4. Clean retry discards and persists to SQLite.
    manager
        .discard_tab(&mut engine, bg_tab, crit)
        .expect("discard succeeds");
    assert_eq!(manager.persistence().normal_store().disk_write_count(), 1);

    // 5. Failing restore_history rolls back to Discarded, keeps fg_tab active, preserves SQLite row.
    engine.fail_next_restore_history = Some(EngineError::BackendUnavailable("IPC".to_owned()));
    assert!(matches!(
        manager.activate_tab(&mut engine, bg_tab),
        Err(LifecycleError::Engine(_))
    ));
    assert_eq!(manager.active_tab_id(), Some(fg_tab));
    assert_eq!(
        manager
            .persistence()
            .normal_store()
            .discarded_count()
            .expect("c"),
        1
    );
    manager.verify_all_invariants(&engine).expect("zero drift");

    // 6. Clean retry activates tab and restores history + form data.
    assert_eq!(
        manager.activate_tab(&mut engine, bg_tab).expect("wake"),
        TabLifecycleState::Discarded
    );
    assert!(engine.tab_snapshot(bg_tab).expect("snap").can_go_back);
    assert_eq!(
        manager.get_tab(bg_tab).expect("bg").form_data_draft,
        vec![("note".to_owned(), "keep me".to_owned())]
    );
    manager.verify_all_invariants(&engine).expect("synced");
}

fn setup_incognito_and_normal_tabs() -> (
    MockEngine,
    TabLifecycleManager<TestClock, InMemoryNormalDiscardStore>,
    TabId,
    TabId,
) {
    let clock = TestClock::new();
    let mut engine = MockEngine::new();
    let mut manager = TabLifecycleManager::new(
        clock,
        LifecyclePolicy::aggressive(),
        InMemoryNormalDiscardStore::new(),
    )
    .expect("policy");

    let incog_tab = spawn_web_tab(
        &mut engine,
        &mut manager,
        ProfileMode::Incognito,
        "https://bank.example.org/login",
        "Private Bank",
        false,
        true,
    );
    seed_two_entry_history(
        &mut engine,
        incog_tab,
        "https://bank.example.org/home",
        "Bank Home",
        "https://bank.example.org/login",
        "Private Bank",
        450,
    );
    manager
        .set_form_data(
            incog_tab,
            vec![("password".to_owned(), "super-secret-value".to_owned())],
        )
        .expect("set incognito form");

    let normal_tab = spawn_web_tab(
        &mut engine,
        &mut manager,
        ProfileMode::Normal,
        "https://wiki.example.org/rust",
        "Rust Wiki",
        false,
        true,
    );
    seed_two_entry_history(
        &mut engine,
        normal_tab,
        "https://wiki.example.org/index",
        "Wiki Index",
        "https://wiki.example.org/rust",
        "Rust Wiki",
        320,
    );
    manager
        .set_form_data(
            normal_tab,
            vec![("comment".to_owned(), "normal draft".to_owned())],
        )
        .expect("set normal form");

    let _fg = spawn_web_tab(
        &mut engine,
        &mut manager,
        ProfileMode::Normal,
        "https://foreground.example.org",
        "Foreground",
        false,
        true,
    );
    (engine, manager, incog_tab, normal_tab)
}

#[test]
fn incognito_discard_skips_sqlite_disk_and_retains_only_lightweight_url_title_zero_form_data() {
    let (mut engine, mut manager, incog_tab, normal_tab) = setup_incognito_and_normal_tabs();
    let crit = TransitionReason::MemoryPressureCritical;

    // Discard Incognito tab -> ZERO SQLite disk writes, ONLY lightweight URL/title in :memory:, ZERO form data.
    manager
        .discard_tab(&mut engine, incog_tab, crit)
        .expect("discard incognito");
    assert_eq!(manager.persistence().normal_store().disk_write_count(), 0);
    assert!(
        manager
            .persistence()
            .normal_store()
            .raw_json(incog_tab)
            .is_none()
    );
    let stub = manager
        .persistence()
        .incognito_store()
        .get(incog_tab)
        .expect("stub");
    assert_eq!(stub.url, "https://bank.example.org/login");
    assert_eq!(stub.title, "Private Bank");
    assert!(
        manager
            .get_tab(incog_tab)
            .expect("t")
            .form_data_draft
            .is_empty()
    );
    assert!(
        !manager
            .get_tab(incog_tab)
            .expect("t")
            .signals
            .has_unsaved_form_data
    );

    // Wake Incognito tab -> lightweight URL/title only, 0 form data, 0 history trail, 0 SQLite reads.
    manager
        .activate_tab(&mut engine, incog_tab)
        .expect("wake incog");
    assert_eq!(manager.persistence().normal_store().disk_read_count(), 0);
    let woken = engine.tab_snapshot(incog_tab).expect("woken");
    assert!(!woken.can_go_back);
    assert_eq!(
        woken.target,
        NavigationTarget::Url("https://bank.example.org/login".to_owned())
    );
    assert!(
        manager
            .get_tab(incog_tab)
            .expect("t")
            .form_data_draft
            .is_empty()
    );

    // Contrast Normal tab -> SQLite JSON persists full history + form data without leaking Incognito.
    manager
        .discard_tab(&mut engine, normal_tab, crit)
        .expect("discard normal");
    assert_eq!(manager.persistence().normal_store().disk_write_count(), 1);
    let json = manager
        .persistence()
        .normal_store()
        .raw_json(normal_tab)
        .expect("json");
    assert!(json.contains("normal draft"));
    assert!(!json.contains("super-secret-value"));

    manager
        .activate_tab(&mut engine, normal_tab)
        .expect("wake normal");
    assert!(engine.tab_snapshot(normal_tab).expect("snap").can_go_back);
    assert_eq!(
        manager.get_tab(normal_tab).expect("n").form_data_draft,
        vec![("comment".to_owned(), "normal draft".to_owned())]
    );

    // Incognito session close wipes :memory: discard store immediately.
    manager
        .discard_tab(&mut engine, incog_tab, TransitionReason::ManualDiscard)
        .expect("re-discard");
    assert_eq!(manager.wipe_incognito_discard_store(), 1);
    assert!(manager.persistence().incognito_store().is_empty());
    manager.verify_all_invariants(&engine).expect("invariants");
}

#[test]
fn thirty_mixed_tabs_scaling_enforces_flat_memory_and_zero_renderer_native_home() {
    let clock = TestClock::new();
    let mut engine = MockEngine::with_config(MockEngineConfig {
        max_renderer_pool_slots: 32,
        initial_pid: 40_000,
    });
    let mut manager = TabLifecycleManager::new(
        clock.clone(),
        LifecyclePolicy::default(), // 20 s / 60 s / 150 s / 300 s, soft cap 6
        InMemoryNormalDiscardStore::new(),
    )
    .expect("default policy");

    let home_id = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
        .expect("native home");
    manager
        .register_tab(
            home_id,
            ProfileMode::Normal,
            NavigationTarget::NativeHome,
            "Petal Home",
            false,
            false,
            0,
        )
        .expect("register home");
    assert_eq!(engine.active_renderer_count(), 0);

    for idx in 0..30_u32 {
        clock.advance_millis(100);
        let tab_id = spawn_web_tab(
            &mut engine,
            &mut manager,
            ProfileMode::Normal,
            &format!("https://site{idx}.example.org/page"),
            &format!("Site {idx}"),
            idx < 2,
            idx < 20 || idx == 29,
        );
        if idx == 5 {
            manager
                .update_signals(tab_id, |s| s.has_live_connection = true)
                .expect("tier 3");
        }
    }
    assert_eq!(engine.active_renderer_count(), 30);

    clock.advance_secs(20);
    assert_eq!(
        manager.tick(&mut engine, None).expect("t").throttled.len(),
        29
    );

    clock.advance_secs(40);
    assert_eq!(manager.tick(&mut engine, None).expect("t").frozen.len(), 29);

    // At 150 s: live_renderers (30) > max_live_renderers_soft (6) -> discards all 27 Tiers 3-5 tabs.
    clock.advance_secs(90);
    let r_discard = manager.tick(&mut engine, None).expect("discard tick");
    assert_eq!(r_discard.discarded.len(), 27);
    assert_eq!(r_discard.skipped_protected.len(), 2);
    assert_eq!(engine.active_renderer_count(), 3);

    let thirty_tab_budget = PSS_TARGETS[3];
    let total_pss_mb =
        f64::from(u32::try_from(engine.total_simulated_pss_bytes() / (1024 * 1024)).expect("mb"));
    let estimated_browser_pss_mb = 116.0 + total_pss_mb;
    assert!(
        thirty_tab_budget.passes_ci_pss(estimated_browser_pss_mb),
        "30-tab PSS ({estimated_browser_pss_mb:.2} MB) exceeded CI gate ({:.2} MB)",
        thirty_tab_budget.ci_max_pss_mb()
    );
    assert_eq!(
        classify_discard_tier(&manager.get_tab(home_id).expect("home").signals),
        DiscardTier::Tier1Protected
    );
    assert_eq!(
        engine.tab_snapshot(home_id).expect("home").renderer_pid,
        None
    );
    manager.verify_all_invariants(&engine).expect("all synced");
}

#[test]
fn monotonic_clock_integrates_cleanly_for_production_wiring() {
    let clock = MonotonicClock::new();
    assert!(clock.now() >= LifecycleInstant::ZERO);

    let mut engine = MockEngine::new();
    let mut manager = TabLifecycleManager::new(
        clock,
        LifecyclePolicy::default(),
        InMemoryNormalDiscardStore::new(),
    )
    .expect("valid default policy");
    let tab = spawn_web_tab(
        &mut engine,
        &mut manager,
        ProfileMode::Normal,
        "https://petal.dev",
        "Petal",
        false,
        true,
    );
    assert!(
        manager
            .tick(&mut engine, None)
            .expect("tick")
            .throttled
            .is_empty()
    );
    assert_eq!(manager.active_tab_id(), Some(tab));
    manager.verify_all_invariants(&engine).expect("synced");
}
