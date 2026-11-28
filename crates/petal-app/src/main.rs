//! Petal Browser binary composition root.
//!
//! Launches a zero-renderer, zero-network-request idle startup session with a native CPU-rendered
//! Home surface, unified `SQLite` WAL storage contract, and `adblock-rust` filter stub.

mod allocator;

use petal_adblock::StubFilterEngine;
use petal_chrome::HeadlessChromeView;
use petal_core::{
    ChromeSurface, ChromeView, CreateTabRequest, EngineAdapter, FilterEngine, NavigationTarget,
    PSS_TARGETS, StorageBackend,
};
use petal_engine::ContentEngineAdapter;
use petal_storage::StubStorageBackend;

use crate::allocator::{AllocatorKind, JEMALLOC_LINUX_CONF};

fn run_bootstrap_session() -> Result<(), Box<dyn std::error::Error>> {
    let mut engine = ContentEngineAdapter::new_bootstrap("petal-http-cache")?;
    let mut storage = StubStorageBackend::new();
    let filter = StubFilterEngine::new_empty();
    let mut chrome = HeadlessChromeView::default();

    let home_tab = engine.create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))?;
    let bookmarks = storage.list_bookmarks()?;
    chrome.set_bookmarks(bookmarks);
    chrome.invalidate_surface(ChromeSurface::TopStrip);
    let _flushed = storage.flush_pending()?;

    debug_assert_eq!(engine.active_renderer_count(), 0);
    debug_assert!(chrome.uses_cpu_rendering_only());

    let idle_budget = PSS_TARGETS[0];
    println!(
        "Petal bootstrap ready | tab={} | renderers={} | chrome={} ({} KiB strip) | filter_mmap={} B | allocator={:?} (linux_jemalloc={}) | idle_pss_target={:.1} MB",
        home_tab.get(),
        engine.active_renderer_count(),
        chrome.backend_name(),
        chrome.strip_framebuffer_bytes() / 1024,
        filter.mapped_bytes(),
        AllocatorKind::active(),
        JEMALLOC_LINUX_CONF,
        idle_budget.target_pss_mb,
    );

    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_bootstrap_session()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_session_runs_with_zero_renderers() {
        run_bootstrap_session().expect("idle bootstrap session must succeed");
    }
}
