//! Stable `EngineAdapter` trait covering all Phases 1–4 engine capabilities for Petal Browser.
//!
//! Decouples the Rust control plane from stripped Chromium `//content` so UI, storage,
//! filtering, tab lifecycle, and integration tests run deterministically against
//! [`crate::MockEngine`] without requiring a local Chromium checkout.

use std::fmt;

/// Minimum supported per-tab zoom factor (`HostZoomMap` lower bound: 25%).
pub const MIN_ZOOM_FACTOR: f64 = 0.25;

/// Default per-tab zoom factor (`100%`).
pub const DEFAULT_ZOOM_FACTOR: f64 = 1.0;

/// Maximum supported per-tab zoom factor (`HostZoomMap` upper bound: 500%).
pub const MAX_ZOOM_FACTOR: f64 = 5.0;

/// Unique opaque identifier for a browser tab managed by the control plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TabId(u64);

impl TabId {
    /// Creates a new [`TabId`] from a monotonic non-zero integer.
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the underlying numeric identifier.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Isolation profile for a tab's `BrowserContext` / `StoragePartition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProfileMode {
    /// Standard persistent browser profile backed by unified `SQLite` WAL.
    Normal,
    /// Off-the-record Incognito profile with in-memory storage and isolated renderer pool.
    Incognito,
}

/// Four-state tab lifecycle machine governing renderer process memory usage across Phases 1–4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TabLifecycleState {
    /// Foreground active tab with full compositor and timer budget.
    Active,
    /// Background tab with throttled timers and reduced compositor priority.
    BackgroundThrottled,
    /// Frozen background tab with suspended JS execution and trimmed V8/Blink caches.
    Frozen,
    /// Discarded tab whose renderer process has been reclaimed; navigation history retained in Rust.
    Discarded,
}

/// Reload strategy invoked on an existing tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReloadMode {
    /// Standard reload honoring HTTP cache revalidation.
    Normal,
    /// Hard reload bypassing HTTP `MemoryCache` and disk Simple Cache.
    BypassingCache,
    /// Recycles the backing renderer process (fresh PID) to shed allocator fragmentation.
    CleanProcess,
}

/// Destination for a tab navigation request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavigationTarget {
    /// Native CPU-rendered Home surface (0 Blink renderers, 0 network requests).
    NativeHome,
    /// Native CPU-rendered Bookmarks surface (0 Blink renderers, 0 network requests).
    NativeBookmarks,
    /// Native CPU-rendered Downloads history surface (0 Blink renderers, 0 network requests).
    NativeDownloads,
    /// Native CPU-rendered Browsing history surface (0 Blink renderers, 0 network requests).
    NativeHistory,
    /// Native CPU-rendered Password Importer & Logins surface (0 Blink renderers, 0 network requests).
    NativeImportPasswords,
    /// Web URL routed through `//content` and `CreateURLLoaderThrottles`.
    Url(String),
}

impl NavigationTarget {
    /// Returns `true` when this target renders natively in `petal-chrome` with 0 Blink renderers.
    pub const fn is_native_surface(&self) -> bool {
        matches!(
            self,
            Self::NativeHome
                | Self::NativeBookmarks
                | Self::NativeDownloads
                | Self::NativeHistory
                | Self::NativeImportPasswords
        )
    }

    /// Extracts a normalized host key for `HostZoomMap` lookups.
    pub fn host_key(&self) -> String {
        match self {
            Self::NativeHome => "petal://home".to_owned(),
            Self::NativeBookmarks => "petal://bookmarks".to_owned(),
            Self::NativeDownloads => "petal://downloads".to_owned(),
            Self::NativeHistory => "petal://history".to_owned(),
            Self::NativeImportPasswords => "petal://import".to_owned(),
            Self::Url(url) => extract_host_from_url(url),
        }
    }
}

/// Extracts the lowercase host (and optional port) from a URL string without external crates.
pub fn extract_host_from_url(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let host_only = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    host_only.to_ascii_lowercase()
}

/// Canonical "site" key used to group and forget history: lowercase host without `www.` or port.
///
/// Non-host schemes (`about:`, `file:`) yield an empty string.
pub fn site_key_from_url(url: &str) -> String {
    let trimmed = url.trim();
    if !trimmed.contains("://") || trimmed.starts_with("file://") {
        return String::new();
    }
    let host = extract_host_from_url(trimmed);
    let host = host.rsplit_once(':').map_or(host.as_str(), |(h, port)| {
        if port.bytes().all(|b| b.is_ascii_digit()) {
            h
        } else {
            host.as_str()
        }
    });
    host.strip_prefix("www.").unwrap_or(host).to_owned()
}

#[cfg(test)]
mod site_key_tests {
    use super::site_key_from_url;

    #[test]
    fn normalizes_www_port_case_and_rejects_non_host_urls() {
        assert_eq!(
            site_key_from_url("https://WWW.Example.com/a?b=1&c=2"),
            "example.com"
        );
        assert_eq!(site_key_from_url("http://localhost:8080/x"), "localhost");
        assert_eq!(
            site_key_from_url("https://sub.example.com/"),
            "sub.example.com"
        );
        assert_eq!(site_key_from_url("about:blank"), "");
        assert_eq!(site_key_from_url("file:///C:/a.html"), "");
    }
}

/// Parameters for creating a new browser tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateTabRequest {
    /// Profile isolation mode (`Normal` or `Incognito`).
    pub profile: ProfileMode,
    /// Initial navigation destination.
    pub initial_target: NavigationTarget,
    /// Whether the tab is pinned in the strip (resists automatic background discarding).
    pub pinned: bool,
}

impl CreateTabRequest {
    /// Convenience constructor for a normal-profile tab.
    pub const fn normal(initial_target: NavigationTarget) -> Self {
        Self {
            profile: ProfileMode::Normal,
            initial_target,
            pinned: false,
        }
    }

    /// Convenience constructor for an off-the-record Incognito tab.
    pub const fn incognito(initial_target: NavigationTarget) -> Self {
        Self {
            profile: ProfileMode::Incognito,
            initial_target,
            pinned: false,
        }
    }
}

/// Single entry in a tab's serialized back/forward navigation stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    /// Navigation destination at this stack index.
    pub target: NavigationTarget,
    /// Document title captured when committed.
    pub title: String,
    /// Vertical scroll offset preserved across discard/restore.
    pub scroll_y_px: u32,
}

/// Serializable back/forward navigation stack for session persistence and tab discard recovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerializedHistory {
    /// Ordered navigation entries (oldest first).
    pub entries: Vec<HistoryEntry>,
    /// Index of the currently active entry in `entries`.
    pub current_index: usize,
}

/// Options governing a find-in-page query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FindInPageOptions {
    /// Case-sensitive matching when `true`.
    pub match_case: bool,
    /// Search forward (`true`) or backward (`false`).
    pub forward: bool,
    /// Continue stepping through existing matches (`true`) or start a fresh search (`false`).
    pub find_next: bool,
}

impl Default for FindInPageOptions {
    fn default() -> Self {
        Self {
            match_case: false,
            forward: true,
            find_next: false,
        }
    }
}

/// Match counters returned by [`EngineAdapter::find_in_page`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FindInPageResult {
    /// 1-based ordinal of the active highlighted match (`0` when `total_matches == 0`).
    pub active_match_ordinal: u32,
    /// Total number of matches in the document.
    pub total_matches: u32,
}

/// Headless print-to-PDF export options (no heavy `WebUI` Print Preview renderer).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrintToPdfOptions {
    /// Landscape orientation when `true`, portrait when `false`.
    pub landscape: bool,
    /// Include CSS background colors and images.
    pub print_background: bool,
    /// Page scale factor (clamped/validated within `0.1..=2.0`).
    pub scale: f64,
    /// Page width in inches (default US Letter `8.5`).
    pub page_width_inches: f64,
    /// Page height in inches (default US Letter `11.0`).
    pub page_height_inches: f64,
}

impl Default for PrintToPdfOptions {
    fn default() -> Self {
        Self {
            landscape: false,
            print_background: true,
            scale: 1.0,
            page_width_inches: 8.5,
            page_height_inches: 11.0,
        }
    }
}

/// System memory pressure severity passed to [`EngineAdapter::purge_memory`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryPressureLevel {
    /// Moderate pressure: freezes background tabs and trims renderer/Blink caches.
    Moderate,
    /// Critical pressure: discards non-active tabs and terminates idle extension service workers.
    Critical,
}

/// Summary of resources reclaimed by [`EngineAdapter::purge_memory`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemoryPurgeReport {
    /// Estimated bytes reclaimed across renderer processes and caches.
    pub reclaimed_bytes: u64,
    /// Number of tabs transitioned to [`TabLifecycleState::Discarded`].
    pub discarded_tabs: usize,
    /// Number of extension service workers terminated.
    pub terminated_workers: usize,
}

/// Runtime introspection snapshot of a live Chromium `//content` renderer process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendererProcessInfo {
    /// OS (or deterministic simulated) process ID.
    pub pid: u32,
    /// Profile isolation mode (`Normal` or `Incognito`).
    pub profile: ProfileMode,
    /// Tabs currently attached to this renderer process.
    pub attached_tabs: Vec<TabId>,
    /// Unique Set Size (USS) attributed to this renderer in bytes.
    pub uss_bytes: u64,
    /// Proportional Set Size (PSS) attributed to this renderer in bytes.
    pub pss_bytes: u64,
}

/// Lightweight immutable snapshot of a tab's control-plane and engine state.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct TabSnapshot {
    /// Unique tab identifier.
    pub id: TabId,
    /// Profile isolation mode (`Normal` or `Incognito`).
    pub profile: ProfileMode,
    /// Current navigation target.
    pub target: NavigationTarget,
    /// Current 4-state lifecycle phase.
    pub lifecycle: TabLifecycleState,
    /// Whether the tab is pinned.
    pub pinned: bool,
    /// Whether audio output is muted.
    pub audio_muted: bool,
    /// Active per-tab zoom factor (`HostZoomMap`).
    pub zoom_factor: f64,
    /// Whether `DevTools` is currently open for this tab.
    pub devtools_open: bool,
    /// Backing renderer process ID (`None` when on a native surface or discarded).
    pub renderer_pid: Option<u32>,
    /// Whether `go_back` is currently possible.
    pub can_go_back: bool,
    /// Whether `go_forward` is currently possible.
    pub can_go_forward: bool,
    /// Estimated per-tab USS in bytes.
    pub simulated_uss_bytes: u64,
    /// Estimated per-tab PSS in bytes.
    pub simulated_pss_bytes: u64,
}

/// Structured lifecycle and navigation events emitted by an [`EngineAdapter`].
#[derive(Debug, Clone, PartialEq)]
pub enum EngineEvent {
    /// A new tab was created.
    TabCreated {
        /// Identifier of the new tab.
        tab: TabId,
        /// Profile isolation mode of the new tab.
        profile: ProfileMode,
    },
    /// A tab was destroyed and its renderer slot released.
    TabDestroyed {
        /// Identifier of the destroyed tab.
        tab: TabId,
    },
    /// A navigation committed to a tab's history stack.
    NavigationCommitted {
        /// Tab that navigated.
        tab: TabId,
        /// Committed destination.
        target: NavigationTarget,
    },
    /// A tab transitioned between lifecycle states.
    LifecycleChanged {
        /// Tab whose lifecycle changed.
        tab: TabId,
        /// Previous lifecycle state.
        from: TabLifecycleState,
        /// New lifecycle state.
        to: TabLifecycleState,
    },
    /// A live web view handed keyboard focus back to native chrome.
    ChromeFocusRequested {
        /// Tab yielding focus.
        tab: TabId,
        /// DOM traversal direction, or None for a pane shortcut.
        reverse: Option<bool>,
    },
    /// A tab reloaded using the specified [`ReloadMode`].
    TabReloaded {
        /// Reloaded tab.
        tab: TabId,
        /// Reload strategy executed.
        mode: ReloadMode,
        /// Renderer PID after reload (`None` for native surfaces).
        renderer_pid: Option<u32>,
    },
    /// A tab's audio mute flag changed.
    AudioMuteChanged {
        /// Affected tab.
        tab: TabId,
        /// New muted state.
        muted: bool,
    },
    /// Per-host zoom factor changed in `HostZoomMap`.
    ZoomChanged {
        /// Tab where zoom was updated.
        tab: TabId,
        /// Host key updated in `HostZoomMap`.
        host: String,
        /// New zoom factor.
        zoom_factor: f64,
    },
    /// `DevTools` inspector was opened or closed for a tab.
    DevToolsToggled {
        /// Affected tab.
        tab: TabId,
        /// `true` if `DevTools` is now open.
        open: bool,
    },
    /// A tab requested entry into or exit from HTML5 full-screen mode.
    FullscreenChanged {
        /// Affected tab.
        tab: TabId,
        /// `true` when full-screen mode is active.
        fullscreen: bool,
    },
    /// A memory pressure purge completed.
    MemoryPurged {
        /// Requested severity level.
        level: MemoryPressureLevel,
        /// Summary of reclaimed memory and processes.
        report: MemoryPurgeReport,
    },
    /// An extension service worker was terminated.
    ExtensionWorkerTerminated {
        /// Extension identifier whose worker was terminated.
        extension_id: String,
    },
    /// The engine shut down cleanly with zero lingering processes.
    EngineShutdown,
}

/// Callback type invoked synchronously on the control-plane thread for engine events.
pub type EngineEventCallback = Box<dyn FnMut(EngineEvent)>;

/// Control for an engine-owned download on its owner thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadControl {
    /// Pause a transfer that is in progress.
    Pause,
    /// Resume an interrupted transfer if the engine supports it.
    Resume,
    /// Cancel a live transfer.
    Cancel,
}

/// Errors returned by an [`EngineAdapter`] implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    /// Requested tab ID does not exist.
    TabNotFound(TabId),
    /// Navigation target is invalid or disallowed by policy.
    InvalidTarget(String),
    /// Caller supplied an out-of-range zoom, scale, or history payload.
    InvalidArgument(String),
    /// Operation cannot proceed because the engine has already shut down.
    EngineShutDown,
    /// Underlying engine backend is not attached or failed to initialize.
    BackendUnavailable(String),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TabNotFound(id) => write!(f, "tab {} not found", id.get()),
            Self::InvalidTarget(msg) => write!(f, "invalid navigation target: {msg}"),
            Self::InvalidArgument(msg) => write!(f, "invalid engine argument: {msg}"),
            Self::EngineShutDown => write!(f, "engine has already shut down"),
            Self::BackendUnavailable(msg) => write!(f, "engine backend unavailable: {msg}"),
        }
    }
}

impl std::error::Error for EngineError {}

/// Stable Rust trait abstracting stripped Chromium `//content` across Phases 1–4.
///
/// Every method is designed to map 1:1 onto public `ContentBrowserClient`, `WebContents`,
/// `WebContentsDelegate`, `HostZoomMap`, and `RenderProcessHost` APIs via the single
/// `petal::ffi` bridge in `petal-ffi`, while [`crate::MockEngine`] provides a full
/// deterministic zero-network simulator for tests and offline development.
pub trait EngineAdapter {
    /// Applies a control to a live download using its session-local operation identifier.
    fn control_download(&mut self, _id: u64, _control: DownloadControl) -> Result<(), EngineError> {
        Err(EngineError::BackendUnavailable(
            "download controls unavailable".into(),
        ))
    }

    /// Returns the configured download folder when the engine has an initialized profile.
    fn download_directory(&self) -> Option<&std::path::Path> {
        None
    }

    /// Request tab-scoped web accessibility for a live `WebContents`.
    fn set_web_accessibility(&mut self, _tab: TabId, enabled: bool) -> Result<(), EngineError> {
        if enabled {
            Err(EngineError::BackendUnavailable(
                "web accessibility requires live WebContents".into(),
            ))
        } else {
            Ok(())
        }
    }

    /// Move focus into a live `WebContents`, optionally entering DOM traversal.
    fn focus_web_content(
        &mut self,
        _tab: TabId,
        _reverse: Option<bool>,
    ) -> Result<(), EngineError> {
        Err(EngineError::BackendUnavailable(
            "keyboard focus requires live WebContents".into(),
        ))
    }

    /// Creates a new normal or off-the-record Incognito tab.
    fn create_tab(&mut self, request: CreateTabRequest) -> Result<TabId, EngineError>;

    /// Destroys a tab and releases any associated renderer resources.
    fn destroy_tab(&mut self, tab: TabId) -> Result<(), EngineError>;

    /// Navigates an existing tab to a new [`NavigationTarget`].
    fn navigate(&mut self, tab: TabId, target: NavigationTarget) -> Result<(), EngineError>;

    /// Navigates backward in the tab's session history, returning `true` if navigation occurred.
    fn go_back(&mut self, tab: TabId) -> Result<bool, EngineError>;

    /// Navigates forward in the tab's session history, returning `true` if navigation occurred.
    fn go_forward(&mut self, tab: TabId) -> Result<bool, EngineError>;

    /// Serializes a tab's back/forward navigation stack for storage or discard recovery.
    fn serialize_history(&self, tab: TabId) -> Result<SerializedHistory, EngineError>;

    /// Restores a previously serialized navigation stack onto an existing tab.
    fn restore_history(
        &mut self,
        tab: TabId,
        history: SerializedHistory,
    ) -> Result<(), EngineError>;

    /// Transitions a tab across the 4-state lifecycle machine.
    fn set_lifecycle_state(
        &mut self,
        tab: TabId,
        state: TabLifecycleState,
    ) -> Result<(), EngineError>;

    /// Reloads a tab using [`ReloadMode::Normal`], [`ReloadMode::BypassingCache`], or
    /// [`ReloadMode::CleanProcess`].
    fn reload(&mut self, tab: TabId, mode: ReloadMode) -> Result<(), EngineError>;

    /// Mutes or unmutes audio output for a tab.
    fn set_audio_muted(&mut self, tab: TabId, muted: bool) -> Result<(), EngineError>;

    /// Returns whether audio output is currently muted for a tab.
    fn is_audio_muted(&self, tab: TabId) -> Result<bool, EngineError>;

    /// Sets the per-tab zoom factor and updates `HostZoomMap` for the tab's host.
    fn set_zoom_level(&mut self, tab: TabId, zoom_factor: f64) -> Result<(), EngineError>;

    /// Returns the active zoom factor for a tab.
    fn zoom_level(&self, tab: TabId) -> Result<f64, EngineError>;

    /// Searches the tab's active document for `query`.
    fn find_in_page(
        &mut self,
        tab: TabId,
        query: &str,
        options: FindInPageOptions,
    ) -> Result<FindInPageResult, EngineError>;

    /// Clears active find-in-page highlights and state for a tab.
    fn stop_find_in_page(&mut self, tab: TabId) -> Result<(), EngineError>;

    /// Toggles the `DevTools` inspector for a tab, returning the new open state (`true` = open).
    fn toggle_devtools(&mut self, tab: TabId) -> Result<bool, EngineError>;

    /// Exports the tab's active document directly to PDF bytes (no `WebUI` Print Preview).
    fn print_to_pdf(
        &mut self,
        tab: TabId,
        options: PrintToPdfOptions,
    ) -> Result<Vec<u8>, EngineError>;

    /// Triggers a memory pressure purge across background tabs, caches, and extension workers.
    fn purge_memory(
        &mut self,
        level: MemoryPressureLevel,
    ) -> Result<MemoryPurgeReport, EngineError>;

    /// Returns the number of live Blink renderer processes currently owned by the engine.
    fn active_renderer_count(&self) -> u32;

    /// Returns process-level introspection snapshots for every live renderer process.
    fn renderer_processes(&self) -> Vec<RendererProcessInfo>;

    /// Returns a snapshot of the requested tab, if present.
    fn tab_snapshot(&self, tab: TabId) -> Option<TabSnapshot>;

    /// Terminates an extension's background service worker, returning `true` if one was running.
    fn terminate_extension_service_worker(
        &mut self,
        extension_id: &str,
    ) -> Result<bool, EngineError>;

    /// Installs or clears the synchronous event callback invoked on engine state transitions.
    fn set_event_callback(&mut self, callback: Option<EngineEventCallback>);

    /// Shuts down the engine cleanly, destroying all tabs and leaving 0 background processes.
    fn shutdown(&mut self) -> Result<(), EngineError>;
}
/// Keep diagnostic slices chronological and amortize the cost of moving older records.
pub(crate) fn record_diagnostic_event<T>(log: &mut Vec<T>, event: T) {
    const MAX_RECORDS: usize = 512;
    if log.len() == MAX_RECORDS {
        log.drain(..MAX_RECORDS / 2);
    }
    log.push(event);
}
