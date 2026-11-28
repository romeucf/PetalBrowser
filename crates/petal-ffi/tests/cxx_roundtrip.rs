//! End-to-end local C++ <-> Rust `cxx::bridge` round-trip integration tests
//! compiled via `cxx-build` against `PetalHostBridge`.
//!
//! Verifies:
//! - Full Phase 1–4 `petal_core::EngineAdapter` contract over `cxx::UniquePtr<PetalHostBridge>`.
//! - Dual-allocator ownership isolation (Rust `String`/`Vec<u8>` vs C++ `UniquePtr`/containers).
//! - Bounded MPSC event channel re-entrancy & backpressure safety (zero deadlocks).
//! - Mid-callback tab-close `UaF` defense & per-tab generation stale-event rejection.
//! - C++ `BrowserThread::UI` enforcement + real C++ `std::thread` (`BrowserThread::IO`)
//!   marshaling and URL throttle callback evaluation.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Barrier, Mutex};

use petal_core::{
    CreateTabRequest, EngineAdapter, EngineError, EngineEvent, FilterAction, FilterEngine,
    FilterRequest, FindInPageOptions, HTTP_MEMORY_CACHE_DEFAULT_BYTES, HTTP_MEMORY_CACHE_MAX_BYTES,
    HTTP_MEMORY_CACHE_MIN_BYTES, MemoryPressureLevel, NavigationTarget, PrintToPdfOptions,
    ProfileMode, ReloadMode, TabId, TabLifecycleState,
};
use petal_ffi::{
    ContentEngineAdapter, EVENT_QUEUE_CAPACITY, FfiRuntimeConfig, FfiStatusCode,
    FfiThrottleDecision, global_adblock_panic_count, set_global_adblock_handler,
};

/// Serializes tests that mutate the process-wide global adblock handler.
static GLOBAL_ADBLOCK_TEST_LOCK: Mutex<()> = Mutex::new(());

fn default_test_config() -> FfiRuntimeConfig {
    FfiRuntimeConfig {
        http_cache_dir: "petal-test-http-cache".to_owned(),
        memory_cache_cap_bytes: HTTP_MEMORY_CACHE_DEFAULT_BYTES,
        enable_skia_graphite: true,
        v8_pointer_compression: true,
    }
}

#[test]
fn roundtrip_navigation_history_incognito_and_lifecycle_over_cxx() {
    let mut engine = ContentEngineAdapter::new(&default_test_config())
        .expect("ContentEngineAdapter must initialize C++ PetalHostBridge");
    assert!(engine.is_on_ui_thread());
    assert_eq!(
        engine.diagnostics().effective_memory_cache_cap_bytes,
        HTTP_MEMORY_CACHE_DEFAULT_BYTES
    );

    // 1. Native Home & Bookmarks surfaces MUST spawn 0 Blink renderers.
    let home_tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
        .expect("home tab created");
    let bookmarks_tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::NativeBookmarks))
        .expect("bookmarks tab created");
    assert_eq!(engine.active_renderer_count(), 0);
    assert!(engine.renderer_processes().is_empty());

    // 2. Reject invalid / forbidden //chrome URLs cleanly across FFI.
    assert!(matches!(
        engine.navigate(home_tab, NavigationTarget::Url(String::new())),
        Err(EngineError::InvalidTarget(_))
    ));
    assert!(matches!(
        engine.navigate(
            home_tab,
            NavigationTarget::Url("chrome://settings".to_owned())
        ),
        Err(EngineError::InvalidTarget(_))
    ));

    // 3. Navigate web URLs + back/forward + history serialization/restore.
    engine
        .navigate(
            home_tab,
            NavigationTarget::Url("https://petal.dev/docs".to_owned()),
        )
        .expect("navigate docs");
    engine
        .navigate(
            home_tab,
            NavigationTarget::Url("https://petal.dev/perf".to_owned()),
        )
        .expect("navigate perf");
    assert_eq!(engine.active_renderer_count(), 1);
    assert!(engine.go_back(home_tab).expect("go_back"));
    assert_eq!(
        engine.tab_snapshot(home_tab).expect("snap").target,
        NavigationTarget::Url("https://petal.dev/docs".to_owned())
    );
    assert!(engine.go_forward(home_tab).expect("go_forward"));
    assert!(!engine.go_forward(home_tab).expect("at end of history"));
    assert!(engine.go_back(home_tab).expect("back to docs"));

    let saved_history = engine
        .serialize_history(home_tab)
        .expect("serialize_history");
    assert_eq!(saved_history.entries.len(), 3);
    assert_eq!(saved_history.current_index, 1);

    engine
        .restore_history(bookmarks_tab, saved_history)
        .expect("restore_history");
    assert_eq!(
        engine.tab_snapshot(bookmarks_tab).expect("restored").target,
        NavigationTarget::Url("https://petal.dev/docs".to_owned())
    );

    // 4. Incognito tab receives an isolated renderer process.
    let incog_tab = engine
        .create_tab(CreateTabRequest::incognito(NavigationTarget::Url(
            "https://petal.dev/private".to_owned(),
        )))
        .expect("incognito tab created");
    let procs = engine.renderer_processes();
    assert!(procs.iter().any(|p| p.profile == ProfileMode::Normal));
    assert!(procs.iter().any(|p| p.profile == ProfileMode::Incognito));

    // 5. 4-state lifecycle transitions + CleanProcess reload recycles PID.
    let orig_pid = engine
        .tab_snapshot(incog_tab)
        .expect("incog snap")
        .renderer_pid
        .expect("live pid");
    engine
        .set_lifecycle_state(incog_tab, TabLifecycleState::BackgroundThrottled)
        .expect("throttled");
    engine
        .set_lifecycle_state(incog_tab, TabLifecycleState::Frozen)
        .expect("frozen");
    engine
        .set_lifecycle_state(incog_tab, TabLifecycleState::Discarded)
        .expect("discarded");
    assert_eq!(
        engine
            .tab_snapshot(incog_tab)
            .expect("discarded snap")
            .renderer_pid,
        None
    );
    engine
        .reload(incog_tab, ReloadMode::CleanProcess)
        .expect("clean process reload");
    let new_pid = engine
        .tab_snapshot(incog_tab)
        .expect("revived snap")
        .renderer_pid
        .expect("fresh pid");
    assert_ne!(orig_pid, new_pid);
    assert_eq!(engine.diagnostics().cpp_ui_thread_violations, 0);
}

#[test]
fn roundtrip_zoom_audio_find_devtools_and_pdf_over_cxx() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    let tab_a = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/docs".to_owned(),
        )))
        .expect("tab_a");
    let tab_b = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/api".to_owned(),
        )))
        .expect("tab_b");

    // HostZoomMap propagation + invalid zoom rejection.
    assert!(matches!(
        engine.set_zoom_level(tab_a, 0.1),
        Err(EngineError::InvalidArgument(_))
    ));
    assert!(matches!(
        engine.set_zoom_level(tab_a, f64::NAN),
        Err(EngineError::InvalidArgument(_))
    ));
    engine.set_zoom_level(tab_a, 1.5).expect("valid zoom level");
    assert!((engine.zoom_level(tab_a).expect("zoom") - 1.5).abs() < f64::EPSILON);
    assert!((engine.zoom_level(tab_b).expect("shared host zoom") - 1.5).abs() < f64::EPSILON);

    // Audio mute toggle.
    assert!(!engine.is_audio_muted(tab_a).expect("default unmuted"));
    engine.set_audio_muted(tab_a, true).expect("mute");
    assert!(engine.is_audio_muted(tab_a).expect("muted"));

    // Find-in-page across C++ document buffer.
    engine
        .set_document_text_for_test(tab_a, "Petal Browser zero bloat petal engine")
        .expect("set doc");
    let first = engine
        .find_in_page(tab_a, "petal", FindInPageOptions::default())
        .expect("find 1");
    assert_eq!(first.total_matches, 2);
    assert_eq!(first.active_match_ordinal, 1);

    let next = engine
        .find_in_page(
            tab_a,
            "petal",
            FindInPageOptions {
                match_case: false,
                forward: true,
                find_next: true,
            },
        )
        .expect("find next");
    assert_eq!(next.active_match_ordinal, 2);
    engine.stop_find_in_page(tab_a).expect("stop find");

    // DevTools toggle + headless Print-to-PDF (zero WebUI Print Preview).
    assert!(engine.toggle_devtools(tab_a).expect("open devtools"));
    assert!(!engine.toggle_devtools(tab_a).expect("close devtools"));

    assert!(matches!(
        engine.print_to_pdf(
            tab_a,
            PrintToPdfOptions {
                scale: 9.0,
                ..PrintToPdfOptions::default()
            }
        ),
        Err(EngineError::InvalidArgument(_))
    ));
    let pdf = engine
        .print_to_pdf(tab_a, PrintToPdfOptions::default())
        .expect("pdf export");
    assert!(pdf.starts_with(b"%PDF-1.4"));
    assert!(pdf.ends_with(b"%%EOF\n"));
}

#[test]
fn roundtrip_memory_purge_workers_and_shutdown_over_cxx() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    let events: Rc<RefCell<Vec<EngineEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let events_sink = Rc::clone(&events);
    engine.set_event_callback(Some(Box::new(move |ev| {
        events_sink.borrow_mut().push(ev);
    })));

    let bg_tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/background".to_owned(),
        )))
        .expect("bg tab");
    let pinned_tab = engine
        .create_tab(CreateTabRequest {
            profile: ProfileMode::Normal,
            initial_target: NavigationTarget::Url("https://petal.dev/pinned".to_owned()),
            pinned: true,
        })
        .expect("pinned tab");

    engine
        .set_lifecycle_state(bg_tab, TabLifecycleState::BackgroundThrottled)
        .expect("bg throttled");
    engine
        .set_lifecycle_state(pinned_tab, TabLifecycleState::BackgroundThrottled)
        .expect("pinned throttled");

    engine
        .register_extension_worker_for_test("ext-worker-a")
        .expect("register worker a");
    engine
        .register_extension_worker_for_test("ext-worker-b")
        .expect("register worker b");
    assert!(
        engine
            .terminate_extension_service_worker("ext-worker-a")
            .expect("terminate a")
    );
    assert!(
        !engine
            .terminate_extension_service_worker("ext-missing")
            .expect("missing worker")
    );

    let mod_report = engine
        .purge_memory(MemoryPressureLevel::Moderate)
        .expect("moderate purge");
    assert!(mod_report.reclaimed_bytes > 0);
    assert_eq!(mod_report.discarded_tabs, 0);

    let crit_report = engine
        .purge_memory(MemoryPressureLevel::Critical)
        .expect("critical purge");
    assert_eq!(crit_report.discarded_tabs, 1);
    assert_eq!(crit_report.terminated_workers, 1);
    // Pinned tab survives Critical discard.
    assert_eq!(
        engine.tab_snapshot(pinned_tab).expect("pinned").lifecycle,
        TabLifecycleState::Frozen
    );

    // Unknown tab returns TabNotFound cleanly.
    assert!(matches!(
        engine.destroy_tab(TabId::new(999_999)),
        Err(EngineError::TabNotFound(_))
    ));

    // Clean shutdown: 0 live renderers and subsequent operations fail with EngineShutDown.
    engine.shutdown().expect("shutdown");
    assert!(engine.is_shut_down());
    assert_eq!(engine.active_renderer_count(), 0);
    assert!(matches!(
        engine.create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome)),
        Err(EngineError::EngineShutDown)
    ));

    let captured = events.borrow();
    assert!(
        captured
            .iter()
            .any(|e| matches!(e, EngineEvent::TabCreated { .. }))
    );
    assert!(
        captured
            .iter()
            .any(|e| matches!(e, EngineEvent::EngineShutdown))
    );
}

#[test]
fn reentrancy_and_mid_callback_tab_close_without_deadlock_or_uaf() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    let observed: Rc<RefCell<Vec<EngineEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let observed_clone = Rc::clone(&observed);

    engine.set_event_callback(Some(Box::new(move |ev| {
        observed_clone.borrow_mut().push(ev);
    })));

    let tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/reentrant".to_owned(),
        )))
        .expect("tab created");
    assert_eq!(engine.active_renderer_count(), 1);

    // C++ fires a synchronous LoadingStateChanged callback AND closes `tab` in the same frame.
    engine
        .simulate_mid_callback_tab_close_for_test(tab)
        .expect("mid-callback close must succeed without UaF or deadlock");

    assert!(engine.tab_snapshot(tab).is_none());
    assert_eq!(engine.active_renderer_count(), 0);

    let events = observed.borrow();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::TabDestroyed { tab: id } if *id == tab)),
        "TabDestroyed must be delivered cleanly after C++ frame unwinds"
    );
    assert!(
        engine.diagnostics().auxiliary_events_observed >= 1,
        "LoadingStateChanged emitted prior to close must be observed"
    );
}

#[test]
fn stale_post_close_tab_event_is_rejected_by_generation_guard() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    let observed: Rc<RefCell<Vec<EngineEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let observed_clone = Rc::clone(&observed);
    engine.set_event_callback(Some(Box::new(move |ev| {
        observed_clone.borrow_mut().push(ev);
    })));

    let tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/closing".to_owned(),
        )))
        .expect("tab created");
    engine.destroy_tab(tab).expect("tab destroyed");
    observed.borrow_mut().clear();

    // Simulate a late/stale C++ callback arriving for the already-destroyed tab.
    engine
        .simulate_stale_event_for_test(tab, 1, "https://petal.dev/ghost")
        .expect("stale emission succeeds at transport level");

    assert!(
        observed.borrow().is_empty(),
        "stale post-close NavigationCommitted MUST NOT reach user callback"
    );
    assert_eq!(engine.diagnostics().stale_tab_events_rejected, 1);
}

#[test]
fn io_thread_url_throttle_and_ui_thread_marshaling_roundtrip() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    let tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/news".to_owned(),
        )))
        .expect("tab created");

    // Install thread-safe adblock throttle hook invoked from C++ BrowserThread::IO.
    engine.set_url_throttle_handler(Some(Arc::new(|url, _source, _res_type| {
        if url.contains("ads.tracker.invalid") {
            FfiThrottleDecision::Cancel
        } else {
            FfiThrottleDecision::Proceed
        }
    })));

    let blocked = engine.simulate_io_thread_marshal_and_throttle_for_test(
        tab,
        "https://ads.tracker.invalid/pixel.js",
        "https://petal.dev/news",
        "script",
    );
    assert_eq!(blocked, FfiThrottleDecision::Cancel);

    let allowed = engine.simulate_io_thread_marshal_and_throttle_for_test(
        tab,
        "https://petal.dev/app.js",
        "https://petal.dev/news",
        "script",
    );
    assert_eq!(allowed, FfiThrottleDecision::Proceed);

    let diag = engine.diagnostics();
    assert_eq!(diag.cpp_ui_thread_violations, 0);
    assert!(
        diag.auxiliary_events_observed >= 2,
        "UI tasks marshaled from C++ IO thread must execute on BrowserThread::UI"
    );
}

#[test]
fn off_ui_thread_cpp_access_is_rejected_with_wrong_thread() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    let tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
        .expect("tab created");

    let status = engine.simulate_wrong_thread_call_for_test(tab);
    assert_eq!(status, FfiStatusCode::WrongThread);
    assert_eq!(engine.diagnostics().cpp_ui_thread_violations, 1);
    // Original tab state must remain completely untouched.
    assert_eq!(
        engine.tab_snapshot(tab).expect("tab intact").target,
        NavigationTarget::NativeHome
    );
}

#[test]
fn bounded_mpsc_backpressure_never_deadlocks_cpp_on_event_burst() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    let tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
        .expect("tab created");

    let extra = 256u32;
    let total = u32::try_from(EVENT_QUEUE_CAPACITY).expect("capacity fits u32") + extra;
    let emitted = engine.simulate_event_burst_without_drain_for_test(tab, total);
    assert_eq!(emitted, total);

    let diag_before_drain = engine.diagnostics();
    assert_eq!(diag_before_drain.queue_overflow_drops, u64::from(extra));

    let drained = engine.drain_events();
    assert_eq!(drained, EVENT_QUEUE_CAPACITY);
}

#[test]
fn dual_allocator_stress_and_memory_cache_bounds_validation() {
    // Reject out-of-range MemoryCache caps before touching C++.
    let too_small = FfiRuntimeConfig {
        memory_cache_cap_bytes: HTTP_MEMORY_CACHE_MIN_BYTES - 1,
        ..default_test_config()
    };
    assert!(matches!(
        ContentEngineAdapter::new(&too_small),
        Err(EngineError::InvalidArgument(_))
    ));

    let too_large = FfiRuntimeConfig {
        memory_cache_cap_bytes: HTTP_MEMORY_CACHE_MAX_BYTES + 1,
        ..default_test_config()
    };
    assert!(matches!(
        ContentEngineAdapter::new(&too_large),
        Err(EngineError::InvalidArgument(_))
    ));

    // Repeated creation, Rust<->C++ String/Vec exchange, and same-thread Drop cycles.
    for round in 0..8u32 {
        let mut cfg = default_test_config();
        cfg.memory_cache_cap_bytes = HTTP_MEMORY_CACHE_MAX_BYTES;
        let mut engine = ContentEngineAdapter::new(&cfg).expect("bridge created");
        assert_eq!(
            engine.diagnostics().effective_memory_cache_cap_bytes,
            HTTP_MEMORY_CACHE_MAX_BYTES
        );
        let tab = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::Url(format!(
                "https://petal.dev/stress/{round}/{}",
                "a".repeat(256)
            ))))
            .expect("tab created");
        let pdf = engine
            .print_to_pdf(tab, PrintToPdfOptions::default())
            .expect("pdf bytes from C++ into Rust Vec");
        assert!(pdf.starts_with(b"%PDF-1.4"));
        let hist = engine.serialize_history(tab).expect("history round-trip");
        assert_eq!(hist.entries.len(), 1);
        // Implicit Drop exercises token unregister + C++ shutdown + same-thread teardown.
    }
}

#[test]
fn panicking_event_callback_does_not_wedge_drain_guard_or_corrupt_state() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    let observed: Rc<RefCell<Vec<EngineEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let observed_clone = Rc::clone(&observed);
    let should_panic = Rc::new(RefCell::new(true));
    let panic_flag = Rc::clone(&should_panic);

    engine.set_event_callback(Some(Box::new(move |ev| {
        assert!(
            !*panic_flag.borrow(),
            "simulated user callback panic inside drain_events"
        );
        observed_clone.borrow_mut().push(ev);
    })));

    // Triggering create_tab drains events and panics inside the user callback;
    // `DrainCallbackGuard` MUST restore `draining = false` and `event_callback` on unwind.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = engine.create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/panic-test".to_owned(),
        )));
    }));
    assert!(
        result.is_err(),
        "user callback panic must propagate cleanly"
    );

    // Disable panic flag and verify subsequent operations STILL drain events normally!
    *should_panic.borrow_mut() = false;
    let tab2 = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/recovered".to_owned(),
        )))
        .expect("tab2 created after caught callback panic");
    engine
        .set_audio_muted(tab2, true)
        .expect("audio mute after recovery");

    let events = observed.borrow();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::TabCreated { tab, .. } if *tab == tab2)),
        "drain_events must NOT remain wedged after a user callback panic"
    );
    assert!(
        events.iter().any(
            |e| matches!(e, EngineEvent::AudioMuteChanged { tab, muted: true } if *tab == tab2)
        )
    );
}

#[test]
fn panicking_and_post_shutdown_io_throttle_fail_closed_without_abort() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    let tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/throttle-panic".to_owned(),
        )))
        .expect("tab created");

    // 1. A panicking URL throttle callback on C++ BrowserThread::IO MUST be caught
    //    and fail closed (`Cancel`) rather than aborting across the cxx boundary.
    engine.set_url_throttle_handler(Some(Arc::new(|_url, _src, _res| {
        panic!("simulated filter rule panic on BrowserThread::IO");
    })));

    let decision = engine.simulate_io_thread_marshal_and_throttle_for_test(
        tab,
        "https://petal.dev/script.js",
        "https://petal.dev/throttle-panic",
        "script",
    );
    assert_eq!(decision, FfiThrottleDecision::Cancel);
    assert_eq!(engine.diagnostics().throttle_panics, 1);

    // 2. After shutdown(), bridge_token is unregistered and UiTaskChannel is closed:
    //    any late IO-thread throttle check MUST fail closed (`Cancel`) and any
    //    marshaled UI task MUST drop safely without mutating shut-down state.
    engine.set_url_throttle_handler(Some(Arc::new(|_url, _src, _res| {
        FfiThrottleDecision::Proceed
    })));
    engine.shutdown().expect("clean shutdown");

    let post_shutdown_decision = engine.simulate_io_thread_marshal_and_throttle_for_test(
        tab,
        "https://petal.dev/after-shutdown.js",
        "https://petal.dev/throttle-panic",
        "script",
    );
    assert_eq!(post_shutdown_decision, FfiThrottleDecision::Cancel);
    assert_eq!(engine.diagnostics().cpp_ui_thread_violations, 0);
}

#[test]
fn overflow_dropped_tab_close_is_reconciled_and_blocks_stale_events() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    let observed: Rc<RefCell<Vec<EngineEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let observed_clone = Rc::clone(&observed);
    engine.set_event_callback(Some(Box::new(move |ev| {
        observed_clone.borrow_mut().push(ev);
    })));

    let tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/overflow-close".to_owned(),
        )))
        .expect("tab created");
    observed.borrow_mut().clear();

    // Fill the bounded MPSC queue to capacity (1024) + overflow, then trigger a
    // C++-initiated tab close while the queue is completely full so `TabDestroyed`
    // is dropped at the MPSC transport layer.
    let burst = u32::try_from(EVENT_QUEUE_CAPACITY).expect("capacity fits u32") + 16;
    assert_eq!(
        engine.simulate_event_burst_without_drain_for_test(tab, burst),
        burst
    );
    engine
        .simulate_close_tab_without_drain_for_test(tab)
        .expect("C++ tab close succeeds even when MPSC queue is full");

    // Draining MUST detect the overflow delta, reconcile `live_tabs` against C++,
    // synthesize `TabDestroyed`, and remove `tab` from `live_tabs`.
    let drained = engine.drain_events();
    assert_eq!(drained, EVENT_QUEUE_CAPACITY);
    assert!(
        observed
            .borrow()
            .iter()
            .any(|e| matches!(e, EngineEvent::TabDestroyed { tab: id } if *id == tab)),
        "overflow reconciliation must synthesize TabDestroyed for C++-closed tab"
    );
    observed.borrow_mut().clear();

    // Any subsequent stale event with the closed tab's generation MUST be rejected!
    engine
        .simulate_stale_event_for_test(tab, 1, "https://petal.dev/stale-after-overflow")
        .expect("stale event transport ok");
    assert!(
        observed.borrow().is_empty(),
        "stale post-overflow event MUST NOT pass generation guard"
    );
    assert!(engine.diagnostics().stale_tab_events_rejected >= 1);
}

#[test]
fn discarded_tab_rejects_devtools_and_pdf_and_runtime_info_roundtrips() {
    let mut cfg = default_test_config();
    cfg.http_cache_dir = "petal-custom-cache-dir".to_owned();
    let mut engine = ContentEngineAdapter::new(&cfg).expect("bridge init");

    let info = engine.host_runtime_info().expect("runtime info roundtrip");
    assert_eq!(info.http_cache_dir, "petal-custom-cache-dir");
    assert_eq!(info.memory_cache_cap_bytes, HTTP_MEMORY_CACHE_DEFAULT_BYTES);
    assert_eq!(info.incognito_ram_cache_cap_bytes, 16 * 1024 * 1024);
    assert_eq!(info.max_renderer_pool_slots, 16);
    assert!(info.enable_skia_graphite);
    assert!(info.v8_pointer_compression);

    let tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/discard-check".to_owned(),
        )))
        .expect("tab created");
    assert!(engine.toggle_devtools(tab).expect("open devtools"));
    assert!(engine.tab_snapshot(tab).expect("snap").devtools_open);

    engine
        .set_lifecycle_state(tab, TabLifecycleState::Discarded)
        .expect("discard tab");
    let snap = engine.tab_snapshot(tab).expect("discarded snap");
    assert!(!snap.devtools_open, "discarding a tab must close DevTools");
    assert_eq!(snap.renderer_pid, None);

    assert!(matches!(
        engine.toggle_devtools(tab),
        Err(EngineError::InvalidArgument(_))
    ));
    assert!(matches!(
        engine.print_to_pdf(tab, PrintToPdfOptions::default()),
        Err(EngineError::InvalidArgument(_))
    ));
}

struct MockTestFilterEngine;

impl FilterEngine for MockTestFilterEngine {
    fn evaluate(&self, request: &FilterRequest<'_>) -> FilterAction {
        if request.url.contains("tracker.invalid") {
            FilterAction::Block
        } else {
            FilterAction::Allow
        }
    }

    fn mapped_bytes(&self) -> usize {
        1024
    }
}

#[test]
fn ffi_on_adblock_check_request_per_bridge_and_fail_closed_on_io_thread() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    let tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/article".to_owned(),
        )))
        .expect("tab created");

    engine.set_filter_engine(Some(Arc::new(MockTestFilterEngine)));

    let blocked = engine.simulate_adblock_check_request_for_test(
        tab,
        "https://cdn.tracker.invalid/pixel.js",
        "https://petal.dev/article",
        "script",
    );
    assert_eq!(blocked, FfiThrottleDecision::Cancel);

    let allowed = engine.simulate_adblock_check_request_for_test(
        tab,
        "https://petal.dev/app.js",
        "https://petal.dev/article",
        "script",
    );
    assert_eq!(allowed, FfiThrottleDecision::Proceed);

    // After shutdown(), bridge_token is unregistered so late IO checks fail closed (`Cancel`).
    engine.shutdown().expect("shutdown");
    let post_shutdown = engine.simulate_adblock_check_request_for_test(
        tab,
        "https://petal.dev/app.js",
        "https://petal.dev/article",
        "script",
    );
    assert_eq!(post_shutdown, FfiThrottleDecision::Cancel);
}

#[test]
fn ffi_on_adblock_check_request_global_handler_on_io_thread() {
    struct GlobalHandlerResetGuard;
    impl Drop for GlobalHandlerResetGuard {
        fn drop(&mut self) {
            set_global_adblock_handler(None);
        }
    }
    let _serial = GLOBAL_ADBLOCK_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _reset = GlobalHandlerResetGuard;

    set_global_adblock_handler(Some(Arc::new(|url, _src, res_type| {
        if url.contains("ads.global.invalid") && res_type == "script" {
            FfiThrottleDecision::Cancel
        } else {
            FfiThrottleDecision::Proceed
        }
    })));

    let blocked = ContentEngineAdapter::simulate_global_adblock_check_for_test(
        "https://ads.global.invalid/banner.js",
        "https://news.example.org/",
        "script",
    );
    assert_eq!(blocked, FfiThrottleDecision::Cancel);

    let allowed = ContentEngineAdapter::simulate_global_adblock_check_for_test(
        "https://news.example.org/app.js",
        "https://news.example.org/",
        "script",
    );
    assert_eq!(allowed, FfiThrottleDecision::Proceed);
}

#[test]
fn panicking_drop_of_io_throttle_handler_never_unwinds_across_ffi() {
    struct GlobalHandlerResetGuard;
    impl Drop for GlobalHandlerResetGuard {
        fn drop(&mut self) {
            set_global_adblock_handler(None);
        }
    }
    struct PanicOnDrop;
    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            panic!("simulated panicking Drop of UrlThrottleCallback on BrowserThread::IO");
        }
    }
    let _serial = GLOBAL_ADBLOCK_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _reset = GlobalHandlerResetGuard;

    let enter_barrier = Arc::new(Barrier::new(2));
    let release_barrier = Arc::new(Barrier::new(2));
    let enter_io = Arc::clone(&enter_barrier);
    let release_io = Arc::clone(&release_barrier);
    let panics_before = global_adblock_panic_count();

    let drop_bomb = PanicOnDrop;
    set_global_adblock_handler(Some(Arc::new(move |_url, _src, _res| {
        let _captured = &drop_bomb;
        enter_io.wait();
        release_io.wait();
        FfiThrottleDecision::Proceed
    })));

    let io_caller = std::thread::spawn(|| {
        ContentEngineAdapter::simulate_global_adblock_check_for_test(
            "https://petal.dev/drop-bomb.js",
            "https://petal.dev/",
            "script",
        )
    });

    // Wait until the C++ BrowserThread::IO thread is inside `invoke_handler` holding an Arc clone.
    enter_barrier.wait();
    // Clear the global slot so the C++ IO thread owns the LAST Arc reference!
    set_global_adblock_handler(None);
    // Let the IO thread finish the closure and drop `PanicOnDrop` inside `invoke_handler`.
    release_barrier.wait();

    let decision = io_caller
        .join()
        .expect("IO thread must not abort when handler Drop panics");
    assert_eq!(
        decision,
        FfiThrottleDecision::Cancel,
        "panicking Drop of UrlThrottleCallback must fail closed as Cancel"
    );
    assert!(
        global_adblock_panic_count() > panics_before,
        "global adblock panic counter must record Drop panic"
    );
}

#[test]
fn panicking_callback_during_shutdown_still_unregisters_token_and_fails_closed() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    let tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/shutdown-panic".to_owned(),
        )))
        .expect("tab created");

    engine.set_url_throttle_handler(Some(Arc::new(|_url, _src, _res| {
        FfiThrottleDecision::Proceed
    })));
    assert_eq!(
        engine.simulate_adblock_check_request_for_test(
            tab,
            "https://petal.dev/before-shutdown.js",
            "https://petal.dev/shutdown-panic",
            "script",
        ),
        FfiThrottleDecision::Proceed
    );

    engine.set_event_callback(Some(Box::new(|ev| {
        assert!(
            !matches!(ev, EngineEvent::TabDestroyed { .. }),
            "simulated user callback panic during shutdown()"
        );
    })));

    let shutdown_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = engine.shutdown();
    }));
    assert!(shutdown_res.is_err(), "user callback panic must propagate");

    // Bridge MUST be marked shut down AND unregistered so concurrent/late IO requests fail closed.
    assert!(engine.is_shut_down());
    assert_eq!(
        engine.simulate_adblock_check_request_for_test(
            tab,
            "https://petal.dev/after-panicking-shutdown.js",
            "https://petal.dev/shutdown-panic",
            "script",
        ),
        FfiThrottleDecision::Cancel,
        "bridge token must be unregistered even if shutdown() user callback panics"
    );
}

#[test]
fn overflow_during_shutdown_synthesizes_tab_destroyed_and_engine_shutdown() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    let observed: Rc<RefCell<Vec<EngineEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let observed_clone = Rc::clone(&observed);
    engine.set_event_callback(Some(Box::new(move |ev| {
        observed_clone.borrow_mut().push(ev);
    })));

    let tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/overflow-shutdown".to_owned(),
        )))
        .expect("tab created");
    observed.borrow_mut().clear();

    // Completely saturate the bounded MPSC queue before shutdown() so C++'s
    // `TabDestroyed` and `EngineShutdown` events are dropped at `try_send`.
    let burst = u32::try_from(EVENT_QUEUE_CAPACITY).expect("capacity fits u32") + 32;
    assert_eq!(
        engine.simulate_event_burst_without_drain_for_test(tab, burst),
        burst
    );

    engine
        .shutdown()
        .expect("shutdown succeeds despite full MPSC queue");

    let events = observed.borrow();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::TabDestroyed { tab: id } if *id == tab)),
        "TabDestroyed must be synthesized on shutdown overflow"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, EngineEvent::EngineShutdown))
            .count(),
        1,
        "EngineShutdown must be synthesized exactly once on shutdown overflow"
    );
    drop(events);

    // Second shutdown / drain must remain idempotent with zero duplicate EngineShutdown.
    observed.borrow_mut().clear();
    engine.shutdown().expect("idempotent second shutdown");
    assert!(observed.borrow().is_empty());
}

#[test]
fn cpp_ui_channel_reentrant_destructor_on_shutdown_does_not_deadlock() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    assert!(
        engine.simulate_ui_channel_reentrant_destructor_on_shutdown_for_test(),
        "UiTaskChannel destructor re-entrancy during shutdown must complete without mutex deadlock"
    );
    assert!(engine.is_shut_down());
}

#[test]
fn concurrent_io_threads_racing_tab_close_and_shutdown_zero_uaf_or_deadlock() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    engine.set_filter_engine(Some(Arc::new(MockTestFilterEngine)));

    let tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/concurrent-race".to_owned(),
        )))
        .expect("tab created");

    let per_worker_iters = 700u32;
    let completed = engine
        .simulate_concurrent_io_race_with_tab_close_and_shutdown_for_test(tab, per_worker_iters);
    assert_eq!(completed, per_worker_iters * 2);
    assert!(engine.is_shut_down());
    assert_eq!(engine.active_renderer_count(), 0);
    assert_eq!(engine.diagnostics().cpp_ui_thread_violations, 0);
    assert_eq!(
        engine.simulate_adblock_check_request_for_test(
            tab,
            "https://petal.dev/post-race.js",
            "https://petal.dev/concurrent-race",
            "script",
        ),
        FfiThrottleDecision::Cancel
    );
}

#[test]
fn stale_marshaled_io_task_dropped_by_cpp_after_tab_close() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    let tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/stale-marshal".to_owned(),
        )))
        .expect("tab created");

    let aux_before = engine.diagnostics().auxiliary_events_observed;
    let pumped = engine.simulate_stale_io_marshal_after_tab_close_for_test(tab);
    assert_eq!(pumped, 1, "marshaled task should execute on UI pump");
    assert!(engine.tab_snapshot(tab).is_none());
    assert_eq!(
        engine.diagnostics().auxiliary_events_observed,
        aux_before,
        "C++ must drop stale marshaled LoadingStateChanged for already-destroyed tab"
    );
    assert_eq!(engine.diagnostics().stale_tab_events_rejected, 0);
}

#[test]
fn off_ui_thread_runtime_info_and_adblock_hook_rejected_and_pdf_overflow_guarded() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    let tab = engine
        .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
            "https://petal.dev/ubsan-pdf".to_owned(),
        )))
        .expect("tab created");

    assert!(
        engine.simulate_wrong_thread_runtime_info_for_test(),
        "off-UI-thread runtime_info() and adblock test hook must fail closed and record violations"
    );
    assert!(engine.diagnostics().cpp_ui_thread_violations >= 2);

    // Guard against C++ UBSan `float-cast-overflow` when computing MediaBox points.
    assert!(matches!(
        engine.print_to_pdf(
            tab,
            PrintToPdfOptions {
                page_width_inches: 1e20,
                ..PrintToPdfOptions::default()
            }
        ),
        Err(EngineError::InvalidArgument(_))
    ));
    assert!(matches!(
        engine.print_to_pdf(
            tab,
            PrintToPdfOptions {
                page_height_inches: 1e20,
                ..PrintToPdfOptions::default()
            }
        ),
        Err(EngineError::InvalidArgument(_))
    ));
}

#[test]
fn double_panic_in_io_throttle_callback_and_drop_never_aborts_across_ffi() {
    struct GlobalHandlerResetGuard;
    impl Drop for GlobalHandlerResetGuard {
        fn drop(&mut self) {
            set_global_adblock_handler(None);
        }
    }
    struct PanicOnDrop;
    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            panic!("simulated secondary panic inside Drop across BrowserThread::IO");
        }
    }

    let _serial = GLOBAL_ADBLOCK_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _reset = GlobalHandlerResetGuard;

    let enter_barrier = Arc::new(Barrier::new(2));
    let release_barrier = Arc::new(Barrier::new(2));
    let enter_io = Arc::clone(&enter_barrier);
    let release_io = Arc::clone(&release_barrier);
    let panics_before = global_adblock_panic_count();

    let bomb = PanicOnDrop;
    set_global_adblock_handler(Some(Arc::new(move |_url, _src, _res| {
        let _captured = &bomb;
        enter_io.wait();
        release_io.wait();
        panic!("simulated primary panic inside throttle closure across BrowserThread::IO");
    })));

    let io_caller = std::thread::spawn(|| {
        ContentEngineAdapter::simulate_global_adblock_check_for_test(
            "https://petal.dev/double-panic-ffi.js",
            "https://petal.dev/",
            "script",
        )
    });

    enter_barrier.wait();
    // Clear global handler so the C++ IO thread owns the last Arc reference when the
    // closure panics AND subsequently drops `PanicOnDrop`.
    set_global_adblock_handler(None);
    release_barrier.wait();

    let decision = io_caller
        .join()
        .expect("double panic across cxx extern Rust boundary must NEVER abort process");
    assert_eq!(decision, FfiThrottleDecision::Cancel);
    assert!(global_adblock_panic_count() > panics_before);
}

#[test]
fn mid_pump_shutdown_cancels_remaining_ui_tasks_without_miscounting() {
    let mut engine = ContentEngineAdapter::new(&default_test_config()).expect("bridge init");
    let executed = engine.simulate_mid_pump_shutdown_cancels_remaining_tasks_for_test();
    assert_eq!(
        executed, 1,
        "pump_ui_tasks must stop immediately once a task calls shutdown() without running or counting later tasks"
    );
    assert!(engine.is_shut_down());
}

#[test]
fn concurrent_io_threads_racing_actual_cpp_bridge_destruction_zero_uaf() {
    let per_worker_iters = 700u32;
    let completed = ContentEngineAdapter::simulate_io_race_across_bridge_destruction_for_test(
        &default_test_config(),
        per_worker_iters,
    );
    assert_eq!(completed, per_worker_iters * 2);
}
