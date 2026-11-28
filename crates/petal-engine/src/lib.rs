//! Stripped Chromium `//content` integration layer for Petal Browser.
//!
//! Patch discipline: >95% of Chromium integration lives in public `ContentBrowserClient` /
//! `WebContentsDelegate` subclasses, explicit startup flags, and isolated GN build files.
//! Blink and V8 internals are never forked.

#![forbid(unsafe_code)]

use petal_core::chromium_flags::{ChromiumFlagConfig, FlagAuditError, build_chromium_flags};
use petal_core::{
    CreateTabRequest, EngineAdapter, EngineBackendKind, EngineError, EngineEventCallback,
    FindInPageOptions, FindInPageResult, HTTP_MEMORY_CACHE_DEFAULT_BYTES,
    HTTP_MEMORY_CACHE_MAX_BYTES, HTTP_MEMORY_CACHE_MIN_BYTES, MemoryPressureLevel,
    MemoryPurgeReport, MockEngine, NavigationTarget, PrintToPdfOptions, ReloadMode,
    RendererProcessInfo, SerializedHistory, TabId, TabLifecycleState, TabSnapshot,
};
use petal_ffi::{
    ContentEngineAdapter as FfiContentEngineAdapter, FfiContentBridge, FfiRuntimeConfig,
};

/// Minimum fraction of Chromium integration that must stay outside core patches (>95%).
pub const PUBLIC_SURFACE_INTEGRATION_MIN_RATIO: f64 = 0.95;

/// Canonical Chromium 134 `//content`-active base startup flags enforcing Skia Graphite,
/// `SpareRendererForSitePerProcess` disablement (eliminating 30–50 MB idle spare renderer PSS),
/// and Section 5C `//content` feature exclusions.
///
/// Mirrors `petal_core::chromium_flags::PERMANENTLY_DISABLED_FEATURES` and
/// `chromium/src/petal_content_browser_client.cc::kPermanentlyDisabledFeatures` with zero
/// `//chrome`-only silently-ignored switches.
pub const REQUIRED_CONTENT_FLAGS: &[&str] = &[
    "--enable-skia-graphite",
    "--disable-features=SpareRendererForSitePerProcess,Prerender2,PrivacySandboxAdsAPIsOverride,BrowsingTopics,InterestGroupStorage,Fledge,ConversionMeasurement,AttributionReporting",
];

/// Synthesizes and self-audits the full Chromium 134 `//content` startup flag vector
/// (including `--renderer-process-limit`, `--js-flags`, `BackForwardCache`, UMA zero-copy,
/// Skia Graphite, and `SpareRendererForSitePerProcess` disablement) for `config`.
pub fn build_audited_content_flags(
    config: &ChromiumFlagConfig,
) -> Result<Vec<String>, FlagAuditError> {
    build_chromium_flags(config)
}

/// Validates and constructs an [`FfiRuntimeConfig`] honoring the 8–16 MiB `MemoryCache` cap.
pub fn build_runtime_config(
    http_cache_dir: impl Into<String>,
    memory_cache_cap_bytes: usize,
) -> Result<FfiRuntimeConfig, EngineError> {
    if !(HTTP_MEMORY_CACHE_MIN_BYTES..=HTTP_MEMORY_CACHE_MAX_BYTES)
        .contains(&memory_cache_cap_bytes)
    {
        return Err(EngineError::InvalidTarget(format!(
            "MemoryCache cap {memory_cache_cap_bytes} outside allowed 8–16 MiB range"
        )));
    }
    Ok(FfiRuntimeConfig {
        http_cache_dir: http_cache_dir.into(),
        memory_cache_cap_bytes,
        enable_skia_graphite: true,
        v8_pointer_compression: true,
    })
}

#[derive(Debug)]
enum EngineBackend {
    Bootstrap(MockEngine),
    CxxHost(FfiContentEngineAdapter),
}

/// Top-level `EngineAdapter` implementation coordinating `petal-ffi` (`PetalHostBridge`)
/// and deterministic [`MockEngine`] bootstrap execution.
#[derive(Debug)]
pub struct ContentEngineAdapter {
    backend_kind: EngineBackendKind,
    bridge: FfiContentBridge,
    backend: EngineBackend,
}

impl ContentEngineAdapter {
    /// Creates a zero-renderer bootstrap engine adapter with default 8 MiB `MemoryCache`.
    pub fn new_bootstrap(http_cache_dir: impl Into<String>) -> Result<Self, EngineError> {
        let config = build_runtime_config(http_cache_dir, HTTP_MEMORY_CACHE_DEFAULT_BYTES)?;
        petal_ffi::install_native_memory_backend();
        Ok(Self {
            backend_kind: EngineBackendKind::BootstrapStub,
            bridge: FfiContentBridge::new_bootstrap(config),
            backend: EngineBackend::Bootstrap(MockEngine::new()),
        })
    }

    /// Creates a live `cxx`-backed engine adapter attached to C++ `PetalHostBridge`.
    pub fn new_content_host(
        http_cache_dir: impl Into<String>,
        memory_cache_cap_bytes: usize,
    ) -> Result<Self, EngineError> {
        let config = build_runtime_config(http_cache_dir, memory_cache_cap_bytes)?;
        let ffi_adapter = FfiContentEngineAdapter::new(&config)?;
        petal_ffi::install_native_memory_backend();
        Ok(Self {
            backend_kind: EngineBackendKind::StrippedChromiumContent,
            bridge: FfiContentBridge::new_attached(config),
            backend: EngineBackend::CxxHost(ffi_adapter),
        })
    }

    /// Returns the active engine backend classification.
    pub const fn backend_kind(&self) -> EngineBackendKind {
        self.backend_kind
    }

    /// Returns a reference to the underlying `petal::ffi` bridge handle.
    pub const fn ffi_bridge(&self) -> &FfiContentBridge {
        &self.bridge
    }
}

impl EngineAdapter for ContentEngineAdapter {
    fn set_web_accessibility(&mut self, tab: TabId, enabled: bool) -> Result<(), EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.set_web_accessibility(tab, enabled),
            EngineBackend::CxxHost(host) => host.set_web_accessibility(tab, enabled),
        }
    }

    fn focus_web_content(&mut self, tab: TabId, reverse: Option<bool>) -> Result<(), EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.focus_web_content(tab, reverse),
            EngineBackend::CxxHost(host) => host.focus_web_content(tab, reverse),
        }
    }

    fn create_tab(&mut self, request: CreateTabRequest) -> Result<TabId, EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.create_tab(request),
            EngineBackend::CxxHost(host) => host.create_tab(request),
        }
    }

    fn destroy_tab(&mut self, tab: TabId) -> Result<(), EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.destroy_tab(tab),
            EngineBackend::CxxHost(host) => host.destroy_tab(tab),
        }
    }

    fn navigate(&mut self, tab: TabId, target: NavigationTarget) -> Result<(), EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.navigate(tab, target),
            EngineBackend::CxxHost(host) => host.navigate(tab, target),
        }
    }

    fn go_back(&mut self, tab: TabId) -> Result<bool, EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.go_back(tab),
            EngineBackend::CxxHost(host) => host.go_back(tab),
        }
    }

    fn go_forward(&mut self, tab: TabId) -> Result<bool, EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.go_forward(tab),
            EngineBackend::CxxHost(host) => host.go_forward(tab),
        }
    }

    fn serialize_history(&self, tab: TabId) -> Result<SerializedHistory, EngineError> {
        match &self.backend {
            EngineBackend::Bootstrap(mock) => mock.serialize_history(tab),
            EngineBackend::CxxHost(host) => host.serialize_history(tab),
        }
    }

    fn restore_history(
        &mut self,
        tab: TabId,
        history: SerializedHistory,
    ) -> Result<(), EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.restore_history(tab, history),
            EngineBackend::CxxHost(host) => host.restore_history(tab, history),
        }
    }

    fn set_lifecycle_state(
        &mut self,
        tab: TabId,
        state: TabLifecycleState,
    ) -> Result<(), EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.set_lifecycle_state(tab, state),
            EngineBackend::CxxHost(host) => host.set_lifecycle_state(tab, state),
        }
    }

    fn reload(&mut self, tab: TabId, mode: ReloadMode) -> Result<(), EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.reload(tab, mode),
            EngineBackend::CxxHost(host) => host.reload(tab, mode),
        }
    }

    fn set_audio_muted(&mut self, tab: TabId, muted: bool) -> Result<(), EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.set_audio_muted(tab, muted),
            EngineBackend::CxxHost(host) => host.set_audio_muted(tab, muted),
        }
    }

    fn is_audio_muted(&self, tab: TabId) -> Result<bool, EngineError> {
        match &self.backend {
            EngineBackend::Bootstrap(mock) => mock.is_audio_muted(tab),
            EngineBackend::CxxHost(host) => host.is_audio_muted(tab),
        }
    }

    fn set_zoom_level(&mut self, tab: TabId, zoom_factor: f64) -> Result<(), EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.set_zoom_level(tab, zoom_factor),
            EngineBackend::CxxHost(host) => host.set_zoom_level(tab, zoom_factor),
        }
    }

    fn zoom_level(&self, tab: TabId) -> Result<f64, EngineError> {
        match &self.backend {
            EngineBackend::Bootstrap(mock) => mock.zoom_level(tab),
            EngineBackend::CxxHost(host) => host.zoom_level(tab),
        }
    }

    fn find_in_page(
        &mut self,
        tab: TabId,
        query: &str,
        options: FindInPageOptions,
    ) -> Result<FindInPageResult, EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.find_in_page(tab, query, options),
            EngineBackend::CxxHost(host) => host.find_in_page(tab, query, options),
        }
    }

    fn stop_find_in_page(&mut self, tab: TabId) -> Result<(), EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.stop_find_in_page(tab),
            EngineBackend::CxxHost(host) => host.stop_find_in_page(tab),
        }
    }

    fn toggle_devtools(&mut self, tab: TabId) -> Result<bool, EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.toggle_devtools(tab),
            EngineBackend::CxxHost(host) => host.toggle_devtools(tab),
        }
    }

    fn print_to_pdf(
        &mut self,
        tab: TabId,
        options: PrintToPdfOptions,
    ) -> Result<Vec<u8>, EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.print_to_pdf(tab, options),
            EngineBackend::CxxHost(host) => host.print_to_pdf(tab, options),
        }
    }

    fn purge_memory(
        &mut self,
        level: MemoryPressureLevel,
    ) -> Result<MemoryPurgeReport, EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.purge_memory(level),
            EngineBackend::CxxHost(host) => host.purge_memory(level),
        }
    }

    fn active_renderer_count(&self) -> u32 {
        match &self.backend {
            EngineBackend::Bootstrap(mock) => mock.active_renderer_count(),
            EngineBackend::CxxHost(host) => host.active_renderer_count(),
        }
    }

    fn renderer_processes(&self) -> Vec<RendererProcessInfo> {
        match &self.backend {
            EngineBackend::Bootstrap(mock) => mock.renderer_processes(),
            EngineBackend::CxxHost(host) => host.renderer_processes(),
        }
    }

    fn tab_snapshot(&self, tab: TabId) -> Option<TabSnapshot> {
        match &self.backend {
            EngineBackend::Bootstrap(mock) => mock.tab_snapshot(tab),
            EngineBackend::CxxHost(host) => host.tab_snapshot(tab),
        }
    }

    fn terminate_extension_service_worker(
        &mut self,
        extension_id: &str,
    ) -> Result<bool, EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.terminate_extension_service_worker(extension_id),
            EngineBackend::CxxHost(host) => host.terminate_extension_service_worker(extension_id),
        }
    }

    fn set_event_callback(&mut self, callback: Option<EngineEventCallback>) {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.set_event_callback(callback),
            EngineBackend::CxxHost(host) => host.set_event_callback(callback),
        }
    }

    fn shutdown(&mut self) -> Result<(), EngineError> {
        match &mut self.backend {
            EngineBackend::Bootstrap(mock) => mock.shutdown(),
            EngineBackend::CxxHost(host) => host.shutdown(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_cache_bounds_are_enforced() {
        assert!(build_runtime_config("cache", 4 * 1024 * 1024).is_err());
        assert!(build_runtime_config("cache", 32 * 1024 * 1024).is_err());
        let cfg = build_runtime_config("cache", 12 * 1024 * 1024).expect("12 MiB is valid");
        assert!(cfg.enable_skia_graphite);
        assert!(cfg.v8_pointer_compression);
    }

    #[test]
    fn bootstrap_adapter_starts_with_zero_renderers() {
        let mut engine =
            ContentEngineAdapter::new_bootstrap("cache").expect("valid default config");
        assert_eq!(engine.backend_kind(), EngineBackendKind::BootstrapStub);
        let tab = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
            .expect("home tab created");
        assert_eq!(engine.active_renderer_count(), 0);
        assert!(engine.tab_snapshot(tab).is_some());
    }

    #[test]
    fn content_host_adapter_executes_over_cxx_bridge() {
        let mut engine =
            ContentEngineAdapter::new_content_host("cache", HTTP_MEMORY_CACHE_DEFAULT_BYTES)
                .expect("cxx host initialized");
        assert_eq!(
            engine.backend_kind(),
            EngineBackendKind::StrippedChromiumContent
        );
        assert!(engine.ffi_bridge().is_attached());
        let tab = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
            .expect("native home tab");
        assert_eq!(engine.active_renderer_count(), 0);
        engine
            .navigate(tab, NavigationTarget::Url("https://petal.dev".to_owned()))
            .expect("web navigation");
        assert_eq!(engine.active_renderer_count(), 1);
        engine.shutdown().expect("clean shutdown");
        assert_eq!(engine.active_renderer_count(), 0);
    }

    #[test]
    fn required_content_flags_disable_spare_renderer_and_use_verified_content_switches_only() {
        use petal_core::chromium_flags::{
            PERMANENTLY_DISABLED_FEATURES, TargetOs, VERIFIED_CHROMIUM_134_SWITCHES,
            VERIFIED_DISABLED_FEATURES, audit_chromium_flags,
        };

        let mut found_disable_features = false;
        for flag in REQUIRED_CONTENT_FLAGS {
            let stripped = flag
                .strip_prefix("--")
                .expect("every flag must start with --");
            let (switch_name, value) = match stripped.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (stripped, None),
            };
            assert!(
                VERIFIED_CHROMIUM_134_SWITCHES.contains(&switch_name),
                "REQUIRED_CONTENT_FLAGS contains unverified or //chrome-only switch `{flag}`"
            );
            if switch_name == "disable-features" {
                found_disable_features = true;
                let disabled: Vec<&str> = value
                    .expect("--disable-features must carry a value")
                    .split(',')
                    .collect();
                assert!(
                    disabled.contains(&"SpareRendererForSitePerProcess"),
                    "REQUIRED_CONTENT_FLAGS must disable SpareRendererForSitePerProcess to prevent 30-50 MB idle PSS regression"
                );
                assert_eq!(
                    disabled, PERMANENTLY_DISABLED_FEATURES,
                    "REQUIRED_CONTENT_FLAGS must match PERMANENTLY_DISABLED_FEATURES 1:1"
                );
                for feat in &disabled {
                    assert!(
                        VERIFIED_DISABLED_FEATURES.contains(feat),
                        "unverified disabled feature `{feat}` in REQUIRED_CONTENT_FLAGS"
                    );
                }
            }
        }
        assert!(
            found_disable_features,
            "REQUIRED_CONTENT_FLAGS must include --disable-features=..."
        );

        let cfg = ChromiumFlagConfig::for_ram_gib(TargetOs::Windows, 8, false);
        let full_flags =
            build_audited_content_flags(&cfg).expect("audited content flags must build cleanly");
        audit_chromium_flags(&full_flags, &cfg).expect("full flags must pass chromium flag audit");
        for required in REQUIRED_CONTENT_FLAGS {
            assert!(
                full_flags.iter().any(|f| f == required),
                "full audited flag vector missing required base flag `{required}`"
            );
        }
    }
}
