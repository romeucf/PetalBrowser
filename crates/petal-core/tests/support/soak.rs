use std::time::{Duration, Instant};

use petal_core::lifecycle::InMemoryNormalDiscardStore;
use petal_core::{
    CreateTabRequest, EngineAdapter, LifecyclePolicy, MockEngine, NavigationTarget, ProfileMode,
    ReloadMode, TabLifecycleManager, TestClock,
};

pub(super) fn run(
    mut write: impl FnMut(usize, &str),
    mut sample_storage: impl FnMut(usize),
) -> Vec<(usize, usize)> {
    let started = Instant::now();
    let clock = TestClock::new();
    let mut engine = MockEngine::new();
    let mut manager = TabLifecycleManager::new(
        clock.clone(),
        LifecyclePolicy::aggressive(),
        InMemoryNormalDiscardStore::new(),
    )
    .expect("valid lifecycle policy");
    let mut samples = Vec::new();
    for cycle in 1..=1_200 {
        let target = NavigationTarget::Url("https://fixture.invalid/start".to_owned());
        let tab = engine
            .create_tab(CreateTabRequest {
                profile: ProfileMode::Normal,
                initial_target: target.clone(),
                pinned: false,
            })
            .expect("create tab");
        manager
            .register_tab(tab, ProfileMode::Normal, target, "Start", false, false, 0)
            .expect("track background tab");
        let url = format!("https://fixture.invalid/page/{}", cycle % 8);
        engine
            .navigate(tab, NavigationTarget::Url(url.clone()))
            .expect("navigate");
        engine.reload(tab, ReloadMode::Normal).expect("reload");
        write(cycle, &url);
        clock.advance_millis(300_000);
        assert_eq!(
            manager.tick(&mut engine, None).expect("tick").discarded,
            [tab]
        );
        manager.activate_tab(&mut engine, tab).expect("restore tab");
        manager.unregister_tab(tab).expect("untrack tab");
        engine.destroy_tab(tab).expect("close tab");
        assert_eq!(manager.tab_count(), 0);
        assert_eq!(engine.active_renderer_count(), 0);
        if cycle % 240 == 0 {
            let lifecycle = manager.recorded_events();
            let engine_events = engine.recorded_events();
            println!(
                "cycle {cycle}: lifecycle={}, engine={}, inline record bytes={}",
                lifecycle.len(),
                engine_events.len(),
                std::mem::size_of_val(lifecycle) + std::mem::size_of_val(engine_events),
            );
            samples.push((lifecycle.len(), engine_events.len()));
            sample_storage(cycle);
        }
    }
    println!("1,200 cycles completed in {:?}", started.elapsed());
    assert!(started.elapsed() < Duration::from_secs(30));
    samples
}

pub(super) fn assert_bounded_events(samples: Vec<(usize, usize)>) {
    for (lifecycle, engine) in samples {
        assert!(lifecycle <= 512, "lifecycle event log grew to {lifecycle}");
        assert!(engine <= 512, "engine event log grew to {engine}");
    }
}
