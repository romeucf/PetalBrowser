//! Petal Browser control-plane runtime composition library.
//!
//! Coordinates [`EngineAdapter`], [`StorageBackend`], [`FilterEngine`], [`ChromeView`], and
//! [`ThreadAffinityGuard`] on a single control-plane thread to guarantee same-thread
//! allocation/deallocation discipline and zero-renderer idle startup.

pub mod allocator;
pub mod cli;

use petal_adblock::StubFilterEngine;
use petal_chrome::HeadlessChromeView;
use petal_core::{
    ChromeSurface, ChromeView, CreateTabRequest, EngineAdapter, EngineError, FilterEngine,
    MockEngine, NavigationTarget, PSS_TARGETS, StorageBackend, TabId, ThreadAffineArena,
    ThreadAffinityGuard,
};
#[cfg(feature = "content-engine")]
use petal_engine::ContentEngineAdapter;
use petal_storage::StubStorageBackend;

/// Single-threaded browser runtime composing engine, storage, filtering, and CPU chrome.
pub struct BrowserRuntime<E: EngineAdapter> {
    affinity: ThreadAffinityGuard,
    engine: E,
    storage: StubStorageBackend,
    filter: StubFilterEngine,
    chrome: HeadlessChromeView,
    tab_arena: ThreadAffineArena<TabId>,
}

impl<E: EngineAdapter> BrowserRuntime<E> {
    /// Constructs a new [`BrowserRuntime`] bound to the calling thread.
    pub fn new(engine: E) -> Self {
        Self {
            affinity: ThreadAffinityGuard::current(),
            engine,
            storage: StubStorageBackend::new(),
            filter: StubFilterEngine::new_empty(),
            chrome: HeadlessChromeView::default(),
            tab_arena: ThreadAffineArena::with_capacity(32),
        }
    }

    /// Initializes the idle startup Home surface with 0 Blink renderers and 0 network requests.
    pub fn start_idle_session(&mut self) -> Result<TabId, Box<dyn std::error::Error>> {
        self.affinity.assert_same_thread();
        let home_tab = self
            .engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))?;
        self.tab_arena.push(home_tab);

        let bookmarks = self.storage.list_bookmarks()?;
        self.chrome.set_bookmarks(bookmarks);
        self.chrome.invalidate_surface(ChromeSurface::TopStrip);
        let _flushed = self.storage.flush_pending()?;
        Ok(home_tab)
    }

    /// Borrows the underlying [`EngineAdapter`] on the owning control-plane thread.
    pub fn engine(&self) -> &E {
        self.affinity.assert_same_thread();
        &self.engine
    }

    /// Mutably borrows the underlying [`EngineAdapter`] on the owning control-plane thread.
    pub fn engine_mut(&mut self) -> &mut E {
        self.affinity.assert_same_thread();
        &mut self.engine
    }

    /// Borrows the native CPU-rendered [`ChromeView`].
    pub fn chrome(&self) -> &HeadlessChromeView {
        self.affinity.assert_same_thread();
        &self.chrome
    }

    /// Borrows the offline [`FilterEngine`].
    pub fn filter(&self) -> &StubFilterEngine {
        self.affinity.assert_same_thread();
        &self.filter
    }

    /// Returns the number of tabs tracked in the thread-affine control-plane arena.
    pub fn tracked_tab_count(&self) -> usize {
        self.affinity.assert_same_thread();
        self.tab_arena.len()
    }

    /// Shuts down the engine cleanly, ensuring zero lingering renderer or background processes.
    pub fn shutdown(&mut self) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        self.tab_arena.clear();
        self.engine.shutdown()
    }
}

/// Runs the default zero-renderer bootstrap session for headless verification.
pub fn run_default_bootstrap() -> Result<String, Box<dyn std::error::Error>> {
    #[cfg(not(feature = "content-engine"))]
    let engine = MockEngine::new();
    #[cfg(feature = "content-engine")]
    let engine = ContentEngineAdapter::new_bootstrap("petal-http-cache")?;
    let mut runtime = BrowserRuntime::new(engine);
    let home_tab = runtime.start_idle_session()?;

    debug_assert_eq!(runtime.engine().active_renderer_count(), 0);
    debug_assert!(runtime.chrome().uses_cpu_rendering_only());

    let idle_budget = PSS_TARGETS[0];
    let summary = format!(
        "petal-browser ready | tab={} | renderers={} | chrome={} ({} KiB strip) | filter_mmap={} B | idle_pss_target={:.1} MB",
        home_tab.get(),
        runtime.engine().active_renderer_count(),
        runtime.chrome().backend_name(),
        runtime.chrome().strip_framebuffer_bytes() / 1024,
        runtime.filter().mapped_bytes(),
        idle_budget.target_pss_mb,
    );
    runtime.shutdown()?;
    Ok(summary)
}

/// Convenience factory for a deterministic [`BrowserRuntime<MockEngine>`] used in tests.
pub fn new_mock_runtime() -> BrowserRuntime<MockEngine> {
    BrowserRuntime::new(MockEngine::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::allocator::{AllocatorKind, JEMALLOC_LINUX_CONF};
    use crate::cli::{CliAction, format_version_banner, parse_args};
    use petal_core::{
        FindInPageOptions, MemoryPressureLevel, PrintToPdfOptions, ProfileMode, ReloadMode,
        TabLifecycleState,
    };

    #[test]
    fn cli_version_flag_formats_expected_banner() {
        assert_eq!(parse_args(["--version"]), Ok(CliAction::PrintVersion));
        assert_eq!(parse_args(["-V"]), Ok(CliAction::PrintVersion));
        let banner = format_version_banner();
        assert!(banner.starts_with("petal-browser "));
        assert!(banner.contains(if cfg!(windows) {
            "engine=webview2"
        } else {
            "engine=headless"
        }));
        for flag in ["--mock", "--headless", "--bootstrap"] {
            assert_eq!(parse_args([flag]), Ok(CliAction::RunBootstrap));
        }
        assert!(banner.contains(JEMALLOC_LINUX_CONF));
    }

    #[test]
    fn allocator_configuration_matches_constitution() {
        assert_eq!(
            JEMALLOC_LINUX_CONF,
            "dirty_decay_ms:1000,muzzy_decay_ms:1000,narenas:2"
        );
        #[cfg(not(any(feature = "alloc-jemalloc", feature = "alloc-mimalloc")))]
        assert_eq!(AllocatorKind::active(), AllocatorKind::BootstrapSystem);
        #[cfg(all(feature = "alloc-mimalloc", not(feature = "alloc-jemalloc")))]
        assert_eq!(AllocatorKind::active(), AllocatorKind::Mimalloc);
    }

    #[test]
    fn default_bootstrap_session_has_zero_renderers_and_cpu_chrome() {
        let output = run_default_bootstrap().expect("bootstrap session must pass");
        assert!(output.contains("renderers=0"));
        assert!(output.contains("540 KiB strip"));
        assert!(output.contains("116.0 MB"));
    }

    #[test]
    fn mock_runtime_exercises_full_phase_1_to_4_engine_contract() {
        let mut rt = new_mock_runtime();
        let home = rt.start_idle_session().expect("idle session");
        assert_eq!(rt.engine().active_renderer_count(), 0);
        assert_eq!(rt.tracked_tab_count(), 1);

        // Normal web navigation & back/forward history serialization.
        rt.engine_mut()
            .navigate(
                home,
                NavigationTarget::Url("https://petal.dev/docs".to_owned()),
            )
            .expect("navigate docs");
        rt.engine_mut()
            .navigate(
                home,
                NavigationTarget::Url("https://petal.dev/perf".to_owned()),
            )
            .expect("navigate perf");
        assert_eq!(rt.engine().active_renderer_count(), 1);
        assert!(rt.engine_mut().go_back(home).expect("back"));
        let saved = rt.engine().serialize_history(home).expect("serialize");

        // Off-the-record Incognito tab gets an isolated renderer process.
        let incog = rt
            .engine_mut()
            .create_tab(CreateTabRequest::incognito(NavigationTarget::Url(
                "https://petal.dev/private".to_owned(),
            )))
            .expect("incognito tab");
        let procs = rt.engine().renderer_processes();
        assert_eq!(procs.len(), 2);
        assert!(procs.iter().any(|p| p.profile == ProfileMode::Normal));
        assert!(procs.iter().any(|p| p.profile == ProfileMode::Incognito));

        // 4-state lifecycle transitions + CleanProcess reload.
        let orig_pid = rt.engine().tab_snapshot(incog).expect("snap").renderer_pid;
        rt.engine_mut()
            .set_lifecycle_state(incog, TabLifecycleState::BackgroundThrottled)
            .expect("throttled");
        rt.engine_mut()
            .set_lifecycle_state(incog, TabLifecycleState::Frozen)
            .expect("frozen");
        rt.engine_mut()
            .set_lifecycle_state(incog, TabLifecycleState::Discarded)
            .expect("discarded");
        rt.engine_mut()
            .reload(incog, ReloadMode::CleanProcess)
            .expect("clean reload");
        let new_pid = rt.engine().tab_snapshot(incog).expect("snap").renderer_pid;
        assert_ne!(orig_pid, new_pid);

        // Restore history onto a new tab, zoom, mute, find-in-page, DevTools, PDF export.
        let tab3 = rt
            .engine_mut()
            .create_tab(CreateTabRequest::normal(NavigationTarget::NativeBookmarks))
            .expect("bookmarks tab");
        rt.engine_mut()
            .restore_history(tab3, saved)
            .expect("restore");
        rt.engine_mut().set_zoom_level(home, 1.5).expect("zoom");
        assert!(
            (rt.engine().zoom_level(tab3).expect("host zoom shared") - 1.5).abs() < f64::EPSILON
        );

        rt.engine_mut().set_audio_muted(home, true).expect("mute");
        assert!(rt.engine().is_audio_muted(home).expect("muted"));

        rt.engine_mut()
            .set_mock_document_text(home, "zero bloat browser")
            .expect("doc");
        let found = rt
            .engine_mut()
            .find_in_page(home, "bloat", FindInPageOptions::default())
            .expect("find");
        assert_eq!(found.total_matches, 1);
        rt.engine_mut().stop_find_in_page(home).expect("stop find");

        assert!(
            rt.engine_mut()
                .toggle_devtools(home)
                .expect("devtools open")
        );
        let pdf = rt
            .engine_mut()
            .print_to_pdf(home, PrintToPdfOptions::default())
            .expect("pdf");
        assert!(pdf.starts_with(b"%PDF-1.4"));

        // Memory pressure purge + extension worker termination + clean shutdown.
        rt.engine_mut()
            .set_lifecycle_state(tab3, TabLifecycleState::BackgroundThrottled)
            .expect("bg");
        rt.engine_mut()
            .register_mock_extension_worker("ext-1")
            .expect("worker");
        let purge = rt
            .engine_mut()
            .purge_memory(MemoryPressureLevel::Critical)
            .expect("purge");
        assert_eq!(purge.discarded_tabs, 1);
        assert_eq!(purge.terminated_workers, 1);

        rt.shutdown().expect("shutdown");
        assert_eq!(rt.engine().active_renderer_count(), 0);
        assert!(rt.engine().is_shut_down());
    }
}
