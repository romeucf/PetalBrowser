//! Single workspace `cxx::bridge` (`petal::ffi`) between the Rust control plane
//! and C++ `PetalHostBridge` (stripped Chromium `//content`).
//!
//! # Allocator Ownership Contract
//! - `cxx::UniquePtr<PetalHostBridge>` is allocated and destroyed strictly on the C++ side
//!   (`std::make_unique` / `PartitionAlloc` inside Chromium `//content`).
//! - `String` (`rust::String`) and `Vec<T>` (`rust::Vec<T>`) crossing this bridge are allocated
//!   and destroyed strictly by Rust's global allocator (`mimalloc` / `PetalAllocator`).
//! - Borrowed `&str` (`rust::Str`) slices are strictly scoped to the call frame and MUST NEVER
//!   be retained by C++ past function return.
//! - Zero raw pointers cross this boundary.

#![allow(
    clippy::missing_const_for_fn,
    clippy::needless_lifetimes,
    clippy::struct_excessive_bools,
    clippy::too_many_arguments,
    missing_docs,
    unreachable_pub
)]

use crate::events::{
    ffi_on_adblock_check_request, is_bridge_token_active, on_engine_event, on_url_throttle_check,
};

#[cxx::bridge(namespace = "petal::ffi")]
pub mod ffi {
    /// Isolation profile for a tab's `BrowserContext` / `StoragePartition`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u8)]
    enum FfiProfileMode {
        /// Persistent Normal profile backed by unified SQLite WAL and disk Simple Cache.
        Normal = 0,
        /// Off-the-record Incognito profile with bounded 16 MiB RAM cache.
        Incognito = 1,
    }

    /// Four-state tab lifecycle machine governing renderer memory footprint.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u8)]
    enum FfiTabLifecycleState {
        /// Foreground active tab with full compositor and timer budget.
        Active = 0,
        /// Background tab with throttled timers and reduced compositor priority.
        BackgroundThrottled = 1,
        /// Frozen background tab with suspended JS execution and trimmed Blink/V8 caches.
        Frozen = 2,
        /// Discarded tab whose renderer process has been reclaimed.
        Discarded = 3,
    }

    /// Reload strategy invoked on an existing tab.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u8)]
    enum FfiReloadMode {
        /// Standard reload honoring HTTP cache revalidation.
        Normal = 0,
        /// Hard reload bypassing HTTP `MemoryCache` and disk Simple Cache.
        BypassingCache = 1,
        /// Recycles the backing renderer process (fresh PID) to shed allocator fragmentation.
        CleanProcess = 2,
    }

    /// System memory pressure severity passed to `purge_memory`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u8)]
    enum FfiMemoryPressureLevel {
        /// Moderate pressure: freeze background tabs and trim caches.
        Moderate = 0,
        /// Critical pressure: discard non-active tabs and terminate idle extension workers.
        Critical = 1,
    }

    /// Classification of a navigation destination across the FFI boundary.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u8)]
    enum FfiNavigationKind {
        /// Native CPU-rendered Home surface (0 Blink renderers).
        NativeHome = 0,
        /// Native CPU-rendered Bookmarks surface (0 Blink renderers).
        NativeBookmarks = 1,
        /// Web URL routed through `//content` and `CreateURLLoaderThrottles`.
        WebUrl = 2,
        /// Native CPU-rendered Downloads surface (0 Blink renderers).
        NativeDownloads = 3,
        /// Native CPU-rendered Browsing history surface (0 Blink renderers).
        NativeHistory = 4,
        /// Native CPU-rendered Password Importer surface (0 Blink renderers).
        NativeImportPasswords = 5,
    }

    /// Result returned from Rust to `ContentBrowserClient::CreateURLLoaderThrottles`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u8)]
    enum FfiThrottleDecision {
        /// Proceed with the network request.
        Proceed = 0,
        /// Cancel the network request (ad/tracker blocked by `adblock-rust` 0.13.x).
        Cancel = 1,
    }

    /// Structured status code returned by C++ `PetalHostBridge` entry points.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u8)]
    enum FfiStatusCode {
        /// Operation completed successfully.
        Ok = 0,
        /// Requested tab ID does not exist.
        TabNotFound = 1,
        /// Navigation target is invalid or disallowed by policy.
        InvalidTarget = 2,
        /// Caller supplied an out-of-range zoom, scale, or history payload.
        InvalidArgument = 3,
        /// Operation cannot proceed because the engine has already shut down.
        EngineShutDown = 4,
        /// Underlying engine backend is unavailable or failed to initialize.
        BackendUnavailable = 5,
        /// C++ entry point was invoked off `BrowserThread::UI`.
        WrongThread = 6,
    }

    /// Event discriminant emitted from C++ `PetalHostBridge` into Rust's bounded MPSC queue.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u8)]
    enum FfiEventKind {
        /// A new tab was created.
        TabCreated = 0,
        /// A tab was destroyed and its renderer slot released.
        TabDestroyed = 1,
        /// A navigation committed to a tab's history stack.
        NavigationCommitted = 2,
        /// A tab transitioned between lifecycle states.
        LifecycleChanged = 3,
        /// A tab reloaded using the specified reload mode.
        TabReloaded = 4,
        /// A tab's audio mute flag changed.
        AudioMuteChanged = 5,
        /// Per-host zoom factor changed in `HostZoomMap`.
        ZoomChanged = 6,
        /// DevTools inspector was opened or closed.
        DevToolsToggled = 7,
        /// A memory pressure purge completed.
        MemoryPurged = 8,
        /// An extension service worker was terminated.
        ExtensionWorkerTerminated = 9,
        /// The engine shut down cleanly with zero lingering processes.
        EngineShutdown = 10,
        /// `WebContents` loading state toggled (consumed by native CPU top strip).
        LoadingStateChanged = 11,
        /// Async find-in-page reply from `WebContentsDelegate::FindReply`.
        FindReply = 12,
        /// DOM traversal or a pane shortcut handed focus to native chrome.
        ChromeFocusRequested = 13,
        /// A tab entered or exited HTML5 full-screen mode.
        FullscreenChanged = 14,
    }

    /// Read-only snapshot of effective runtime configuration applied inside C++ `PetalHostBridge`.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct FfiHostRuntimeInfo {
        /// Effective HTTP Simple Cache directory path.
        http_cache_dir: String,
        /// Effective clamped `MemoryCache` cap in bytes (8–16 MiB).
        memory_cache_cap_bytes: usize,
        /// Effective clamped Incognito RAM HTTP cache ceiling in bytes (<= 16 MiB).
        incognito_ram_cache_cap_bytes: usize,
        /// Maximum renderer process pool slots.
        max_renderer_pool_slots: usize,
        /// Whether Skia Graphite is enabled.
        enable_skia_graphite: bool,
        /// Whether V8 pointer compression is preserved.
        v8_pointer_compression: bool,
    }

    /// Startup configuration passed across `petal::ffi` to construct `PetalHostBridge`.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct FfiRuntimeOptions {
        /// Opaque monotonic Rust bridge token (never a raw pointer).
        bridge_token: u64,
        /// Disk HTTP Simple Cache directory path (UTF-8).
        http_cache_dir: String,
        /// Hard `MemoryCache` cap in bytes (enforced within 8–16 MiB).
        memory_cache_cap_bytes: usize,
        /// Off-the-record Incognito RAM HTTP cache ceiling in bytes (<= 16 MiB).
        incognito_ram_cache_cap_bytes: usize,
        /// Maximum renderer process pool slots before normal tabs share processes.
        max_renderer_pool_slots: usize,
        /// Enable Skia Graphite renderer inside `//content`.
        enable_skia_graphite: bool,
        /// Preserve V8 pointer compression inside renderer isolates.
        v8_pointer_compression: bool,
    }

    /// Parameters for creating a new browser tab across FFI.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct FfiCreateTabParams {
        /// Profile isolation mode (`Normal` or `Incognito`).
        profile: FfiProfileMode,
        /// Navigation destination classification.
        nav_kind: FfiNavigationKind,
        /// URL string (non-empty only when `nav_kind == WebUrl`).
        url: String,
        /// Whether the tab is pinned in the tab strip.
        pinned: bool,
    }

    /// Result returned by `create_tab`.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct FfiTabResult {
        /// Operation status.
        status: FfiStatusCode,
        /// Newly assigned tab ID (`0` on error).
        tab_id: u64,
        /// Monotonic per-tab generation counter for stale-event rejection.
        generation: u64,
        /// Diagnostic message on error (empty on `Ok`).
        error_message: String,
    }

    /// Generic status-only result returned by fallible C++ operations.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct FfiStatusResult {
        /// Operation status.
        status: FfiStatusCode,
        /// Diagnostic message on error (empty on `Ok`).
        error_message: String,
    }

    /// Boolean result returned by fallible C++ operations.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct FfiBoolResult {
        /// Operation status.
        status: FfiStatusCode,
        /// Returned boolean value.
        value: bool,
        /// Diagnostic message on error (empty on `Ok`).
        error_message: String,
    }

    /// Floating-point result returned by fallible C++ operations (`zoom_level`).
    #[derive(Debug, Clone, PartialEq)]
    struct FfiF64Result {
        /// Operation status.
        status: FfiStatusCode,
        /// Returned `f64` value.
        value: f64,
        /// Diagnostic message on error (empty on `Ok`).
        error_message: String,
    }

    /// Single entry in a tab's serialized back/forward navigation stack.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct FfiHistoryEntry {
        /// Navigation destination kind.
        nav_kind: FfiNavigationKind,
        /// URL string (populated for `WebUrl`).
        url: String,
        /// Document title captured when committed.
        title: String,
        /// Vertical scroll offset preserved across discard/restore.
        scroll_y_px: u32,
    }

    /// Serializable back/forward navigation stack transferred across FFI.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct FfiSerializedHistory {
        /// Operation status (used when returning from `serialize_history`).
        status: FfiStatusCode,
        /// Ordered navigation entries (oldest first).
        entries: Vec<FfiHistoryEntry>,
        /// Index of the currently active entry in `entries`.
        current_index: usize,
        /// Diagnostic message on error.
        error_message: String,
    }

    /// Options governing a find-in-page query.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct FfiFindInPageOptions {
        /// Case-sensitive matching when `true`.
        match_case: bool,
        /// Search forward (`true`) or backward (`false`).
        forward: bool,
        /// Step through existing matches (`true`) or start a fresh search (`false`).
        find_next: bool,
    }

    /// Match counters returned by `find_in_page`.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct FfiFindInPageResult {
        /// Operation status.
        status: FfiStatusCode,
        /// 1-based ordinal of the active highlighted match (`0` when `total_matches == 0`).
        active_match_ordinal: u32,
        /// Total number of matches in the document.
        total_matches: u32,
        /// Diagnostic message on error.
        error_message: String,
    }

    /// Headless print-to-PDF options (zero WebUI Print Preview renderer).
    #[derive(Debug, Clone, Copy, PartialEq)]
    struct FfiPrintToPdfOptions {
        /// Landscape orientation when `true`, portrait when `false`.
        landscape: bool,
        /// Include CSS background colors and images.
        print_background: bool,
        /// Page scale factor (`0.1..=2.0`).
        scale: f64,
        /// Page width in inches.
        page_width_inches: f64,
        /// Page height in inches.
        page_height_inches: f64,
    }

    /// PDF bytes returned by `print_to_pdf` (allocated on Rust's allocator via `rust::Vec<u8>`).
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct FfiPdfResult {
        /// Operation status.
        status: FfiStatusCode,
        /// Generated PDF payload bytes.
        pdf_bytes: Vec<u8>,
        /// Diagnostic message on error.
        error_message: String,
    }

    /// Summary of resources reclaimed by `purge_memory`.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct FfiMemoryPurgeReport {
        /// Operation status.
        status: FfiStatusCode,
        /// Estimated bytes reclaimed across renderer processes and caches.
        reclaimed_bytes: u64,
        /// Number of tabs transitioned to `Discarded`.
        discarded_tabs: usize,
        /// Number of extension service workers terminated.
        terminated_workers: usize,
        /// Diagnostic message on error.
        error_message: String,
    }

    /// Runtime introspection snapshot of a live renderer process.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct FfiRendererProcessInfo {
        /// OS or deterministic simulated process ID.
        pid: u32,
        /// Profile isolation mode (`Normal` or `Incognito`).
        profile: FfiProfileMode,
        /// Tab IDs currently attached to this renderer process.
        attached_tabs: Vec<u64>,
        /// Unique Set Size (USS) attributed to this renderer in bytes.
        uss_bytes: u64,
        /// Proportional Set Size (PSS) attributed to this renderer in bytes.
        pss_bytes: u64,
    }

    /// Immutable snapshot of a tab's C++ host state.
    #[derive(Debug, Clone, PartialEq)]
    struct FfiTabSnapshot {
        /// `true` if the requested tab exists.
        found: bool,
        /// Unique tab identifier.
        tab_id: u64,
        /// Per-tab monotonic generation counter.
        generation: u64,
        /// Profile isolation mode.
        profile: FfiProfileMode,
        /// Current navigation destination kind.
        nav_kind: FfiNavigationKind,
        /// Current URL string (populated for `WebUrl`).
        url: String,
        /// Current 4-state lifecycle phase.
        lifecycle: FfiTabLifecycleState,
        /// Whether the tab is pinned.
        pinned: bool,
        /// Whether audio output is muted.
        audio_muted: bool,
        /// Active per-tab zoom factor (`HostZoomMap`).
        zoom_factor: f64,
        /// Whether DevTools is currently open.
        devtools_open: bool,
        /// Whether `renderer_pid` holds a live renderer process ID.
        has_renderer_pid: bool,
        /// Backing renderer process ID (valid only when `has_renderer_pid == true`).
        renderer_pid: u32,
        /// Whether `go_back` is currently possible.
        can_go_back: bool,
        /// Whether `go_forward` is currently possible.
        can_go_forward: bool,
        /// Attributed per-tab USS in bytes.
        uss_bytes: u64,
        /// Attributed per-tab PSS in bytes.
        pss_bytes: u64,
    }

    /// Value-copied event payload pushed from C++ into Rust's bounded MPSC queue.
    #[derive(Debug, Clone, PartialEq)]
    struct FfiEngineEvent {
        /// Opaque monotonic Rust bridge token (zero raw pointers).
        bridge_token: u64,
        /// Event discriminant.
        kind: FfiEventKind,
        /// Tab ID (`0` for engine-global events such as `MemoryPurged` / `EngineShutdown`).
        tab_id: u64,
        /// Per-tab generation counter for stale post-close filtering.
        generation: u64,
        /// Profile mode (for `TabCreated`).
        profile: FfiProfileMode,
        /// Navigation kind (for `NavigationCommitted`).
        nav_kind: FfiNavigationKind,
        /// Previous lifecycle state (for `LifecycleChanged`).
        from_lifecycle: FfiTabLifecycleState,
        /// New lifecycle state (for `LifecycleChanged`).
        to_lifecycle: FfiTabLifecycleState,
        /// Reload mode (for `TabReloaded`).
        reload_mode: FfiReloadMode,
        /// Memory pressure level (for `MemoryPurged`).
        pressure_level: FfiMemoryPressureLevel,
        /// Event-specific flag, including traversal direction for `ChromeFocusRequested`.
        flag: bool,
        /// Whether a focus request followed Tab or Shift+Tab traversal.
        focus_through_tab: bool,
        /// Whether `pid` is populated.
        has_pid: bool,
        /// Renderer process ID.
        pid: u32,
        /// Updated zoom factor (for `ZoomChanged`).
        zoom_factor: f64,
        /// 1-based match ordinal (for `FindReply`).
        match_ordinal: u32,
        /// Total match count (for `FindReply`).
        total_matches: u32,
        /// Reclaimed bytes (for `MemoryPurged`).
        reclaimed_bytes: u64,
        /// Discarded tab count (for `MemoryPurged`).
        discarded_tabs: usize,
        /// Terminated worker count (for `MemoryPurged`).
        terminated_workers: usize,
        /// Primary UTF-8 payload (URL, host key, or extension ID).
        text_primary: String,
    }

    /// Network throttle request forwarded from `ContentBrowserClient::CreateURLLoaderThrottles`.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct FfiUrlThrottleRequest {
        /// Opaque monotonic Rust bridge token.
        bridge_token: u64,
        /// Originating tab ID (`0` if browser-initiated).
        tab_id: u64,
        /// Request destination URL.
        url: String,
        /// First-party / initiator source URL.
        source_url: String,
        /// Blink resource type label (`script`, `image`, `xmlhttprequest`, etc.).
        resource_type: String,
    }

    unsafe extern "C++" {
        include!("petal_host_bridge.h");

        /// Opaque C++ host managing Chromium `//content` `WebContents` on `BrowserThread::UI`.
        ///
        /// Allocated and destroyed exclusively via C++'s allocator (`PartitionAlloc` inside
        /// Chromium `//content`) and exposed to Rust strictly as `cxx::UniquePtr<PetalHostBridge>`.
        type PetalHostBridge;

        /// Constructs a new C++ `PetalHostBridge` bound to the calling UI thread.
        fn create_petal_host_bridge(options: &FfiRuntimeOptions) -> UniquePtr<PetalHostBridge>;

        /// Returns the compiled ABI version from `petal_content_abi.h`.
        fn petal_host_abi_version() -> u32;

        /// Creates a new normal or Incognito tab on `BrowserThread::UI`.
        fn create_tab(self: Pin<&mut PetalHostBridge>, params: &FfiCreateTabParams)
        -> FfiTabResult;

        /// Destroys an existing tab and releases its renderer slot on `BrowserThread::UI`.
        fn destroy_tab(self: Pin<&mut PetalHostBridge>, tab_id: u64) -> FfiStatusResult;

        /// Navigates an existing tab to a native surface or web URL.
        fn navigate(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
            nav_kind: FfiNavigationKind,
            url: &str,
        ) -> FfiStatusResult;

        /// Navigates backward in the tab's session history.
        fn go_back(self: Pin<&mut PetalHostBridge>, tab_id: u64) -> FfiBoolResult;

        /// Navigates forward in the tab's session history.
        fn go_forward(self: Pin<&mut PetalHostBridge>, tab_id: u64) -> FfiBoolResult;

        /// Serializes a tab's back/forward navigation stack.
        fn serialize_history(self: &PetalHostBridge, tab_id: u64) -> FfiSerializedHistory;

        /// Restores a serialized navigation stack onto an existing tab.
        fn restore_history(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
            history: &FfiSerializedHistory,
        ) -> FfiStatusResult;

        /// Transitions a tab across the 4-state lifecycle machine.
        fn set_lifecycle_state(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
            state: FfiTabLifecycleState,
        ) -> FfiStatusResult;

        /// Reloads a tab with the specified reload strategy.
        fn reload(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
            mode: FfiReloadMode,
        ) -> FfiStatusResult;

        /// Mutes or unmutes audio output for a tab.
        fn set_audio_muted(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
            muted: bool,
        ) -> FfiStatusResult;

        /// Returns whether audio output is muted for a tab.
        fn is_audio_muted(self: &PetalHostBridge, tab_id: u64) -> FfiBoolResult;

        /// Sets per-tab zoom factor and updates `HostZoomMap`.
        fn set_zoom_level(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
            zoom_factor: f64,
        ) -> FfiStatusResult;

        /// Returns the active zoom factor for a tab.
        fn zoom_level(self: &PetalHostBridge, tab_id: u64) -> FfiF64Result;

        /// Searches the tab's active document for `query`.
        fn find_in_page(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
            query: &str,
            options: &FfiFindInPageOptions,
        ) -> FfiFindInPageResult;

        /// Clears active find-in-page highlights for a tab.
        fn stop_find_in_page(self: Pin<&mut PetalHostBridge>, tab_id: u64) -> FfiStatusResult;

        /// Toggles the DevTools inspector for a tab.
        fn toggle_devtools(self: Pin<&mut PetalHostBridge>, tab_id: u64) -> FfiBoolResult;

        /// Exports the tab's active document directly to PDF bytes.
        fn print_to_pdf(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
            options: &FfiPrintToPdfOptions,
        ) -> FfiPdfResult;

        /// Triggers a memory pressure purge across background tabs, caches, and workers.
        fn purge_memory(
            self: Pin<&mut PetalHostBridge>,
            level: FfiMemoryPressureLevel,
        ) -> FfiMemoryPurgeReport;

        /// Returns the number of live Blink renderer processes.
        fn active_renderer_count(self: &PetalHostBridge) -> u32;

        /// Returns process-level introspection snapshots for every live renderer process.
        fn renderer_processes(self: &PetalHostBridge) -> Vec<FfiRendererProcessInfo>;

        /// Returns a snapshot of the requested tab, if present.
        fn tab_snapshot(self: &PetalHostBridge, tab_id: u64) -> FfiTabSnapshot;

        /// Apply or release the accessibility scope for a live tab.
        fn set_web_accessibility(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
            enabled: bool,
        ) -> FfiStatusResult;

        /// Focus a live tab, optionally using DOM traversal.
        fn focus_web_content(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
            through_tab: bool,
            reverse: bool,
        ) -> FfiStatusResult;

        /// Terminates an extension's background service worker.
        fn terminate_extension_service_worker(
            self: Pin<&mut PetalHostBridge>,
            extension_id: &str,
        ) -> FfiBoolResult;

        /// Executes any cross-thread tasks marshaled onto `BrowserThread::UI`.
        fn pump_ui_tasks(self: Pin<&mut PetalHostBridge>) -> usize;

        /// Shuts down the C++ host cleanly, leaving zero live renderers or background tasks.
        fn shutdown(self: Pin<&mut PetalHostBridge>) -> FfiStatusResult;

        /// Returns whether the calling thread matches the bridge's `BrowserThread::UI`.
        fn is_on_ui_thread(self: &PetalHostBridge) -> bool;

        /// Returns the number of rejected off-UI-thread access attempts observed by C++.
        fn ui_thread_violation_count(self: &PetalHostBridge) -> u64;

        /// Returns the effective clamped `MemoryCache` cap in bytes.
        fn effective_memory_cache_cap_bytes(self: &PetalHostBridge) -> usize;

        /// Returns a snapshot of the effective runtime configuration inside C++ `PetalHostBridge`.
        fn runtime_info(self: &PetalHostBridge) -> FfiHostRuntimeInfo;

        /// Sets deterministic document text for local C++ <-> Rust integration tests.
        fn set_document_text_for_test(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
            text: &str,
        ) -> FfiStatusResult;

        /// Registers an extension service worker for local C++ <-> Rust integration tests.
        fn register_extension_worker_for_test(
            self: Pin<&mut PetalHostBridge>,
            extension_id: &str,
        ) -> FfiStatusResult;

        /// Simulates a C++ `WebContentsDelegate` callback firing synchronously inside a C++
        /// stack frame while simultaneously closing the tab mid-callback (tests UaF/re-entrancy).
        fn simulate_mid_callback_tab_close_for_test(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
        ) -> FfiStatusResult;

        /// Emits a stale event with an explicit `(tab_id, generation)` to test stale rejection.
        fn simulate_stale_event_for_test(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
            stale_generation: u64,
            url: &str,
        ) -> FfiStatusResult;

        /// Spawns a real C++ worker thread (simulating `BrowserThread::IO`), runs
        /// `on_url_throttle_check` on the IO thread, marshals a UI event onto the UI task queue,
        /// and joins the IO thread cleanly. Returns the throttle decision observed on the IO thread.
        fn simulate_io_thread_marshal_and_throttle_for_test(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
            request_url: &str,
            source_url: &str,
            resource_type: &str,
        ) -> FfiThrottleDecision;

        /// Spawns a C++ worker thread and intentionally invokes a UI-thread-guarded method off-thread
        /// to verify C++ rejects off-UI-thread access with `FfiStatusCode::WrongThread`.
        fn simulate_wrong_thread_call_for_test(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
        ) -> FfiStatusCode;

        /// Emits `count` rapid events from C++ to test bounded MPSC backpressure (zero deadlock).
        fn simulate_event_burst_for_test(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
            count: u32,
        ) -> u32;

        /// Spawns a real C++ worker thread (`BrowserThread::IO`) invoking
        /// `petal::ffi::ffi_on_adblock_check_request` with this bridge's token.
        fn simulate_adblock_check_request_for_test(
            self: &PetalHostBridge,
            tab_id: u64,
            request_url: &str,
            source_url: &str,
            resource_type: &str,
        ) -> FfiThrottleDecision;

        /// Invokes `petal::ffi::ffi_on_adblock_check_request` with `bridge_token = 0`
        /// on a real C++ worker thread (`BrowserThread::IO`) to verify global handler dispatch.
        fn simulate_global_adblock_check_for_test(
            request_url: &str,
            source_url: &str,
            resource_type: &str,
        ) -> FfiThrottleDecision;

        /// Enqueues a UI task whose captured destructor re-entrantly calls `PostTaskToChannel`,
        /// then executes `shutdown()` to verify `CloseUiTaskChannel` drops queued tasks outside
        /// `ui_channel_->mutex` without self-deadlock.
        fn simulate_ui_channel_reentrant_destructor_on_shutdown_for_test(
            self: Pin<&mut PetalHostBridge>,
        ) -> bool;

        /// Spawns concurrent C++ IO threads hammering `PostTaskToChannel`, `on_url_throttle_check`,
        /// and `ffi_on_adblock_check_request` while the UI thread races `pump_ui_tasks`,
        /// `destroy_tab`, and `shutdown`. Returns total IO iterations completed cleanly.
        fn simulate_concurrent_io_race_with_tab_close_and_shutdown_for_test(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
            iterations: u32,
        ) -> u32;

        /// Marshals an IO->UI task for `tab_id`, destroys `tab_id` BEFORE pumping UI tasks,
        /// then pumps `pump_ui_tasks` and verifies C++ drops the stale marshaled tab event.
        fn simulate_stale_io_marshal_after_tab_close_for_test(
            self: Pin<&mut PetalHostBridge>,
            tab_id: u64,
        ) -> usize;

        /// Spawns a C++ worker thread attempting off-UI-thread `runtime_info()` and
        /// `simulate_adblock_check_request_for_test()` calls, verifying both fail closed
        /// and increment `ui_thread_violation_count()`.
        fn simulate_wrong_thread_runtime_info_for_test(self: &PetalHostBridge) -> bool;

        /// Queues multiple UI tasks where Task 1 invokes `shutdown()`, then calls
        /// `pump_ui_tasks()` and returns the executed task count (MUST equal 1, never
        /// running or miscounting tasks queued behind shutdown).
        fn simulate_mid_pump_shutdown_cancels_remaining_tasks_for_test(
            self: Pin<&mut PetalHostBridge>,
        ) -> usize;

        /// Constructs a real `std::unique_ptr<PetalHostBridge>`, spawns two C++ IO worker
        /// threads hammering `PostTaskToChannel`, `ffi_on_adblock_check_request`,
        /// `on_url_throttle_check`, and `is_bridge_token_active`, and destroys (`delete`s)
        /// the bridge on the UI thread WHILE both IO threads are still actively running.
        fn simulate_io_race_across_bridge_destruction_for_test(
            options: &FfiRuntimeOptions,
            iterations: u32,
        ) -> u32;
    }

    extern "Rust" {
        /// Enqueues a value-copied C++ event onto the bridge's bounded non-blocking MPSC channel.
        ///
        /// NEVER mutates `ContentEngineAdapter` and NEVER invokes user callbacks re-entrantly
        /// inside the C++ stack frame.
        fn on_engine_event(event: FfiEngineEvent);

        /// Evaluates a URL request against the bridge's thread-safe adblock throttle hook
        /// (callable safely from Chromium's `BrowserThread::IO` / network sequence).
        fn on_url_throttle_check(request: &FfiUrlThrottleRequest) -> FfiThrottleDecision;

        /// Evaluates an outbound network request from Chromium's `PetalUrlLoaderThrottle`
        /// (`ContentBrowserClient::CreateURLLoaderThrottles`) against the Rust adblock engine.
        ///
        /// Callable safely from `BrowserThread::IO` / network sequences with zero Rust heap
        /// allocations on the FFI call boundary.
        fn ffi_on_adblock_check_request(
            bridge_token: u64,
            tab_id: u64,
            url: &str,
            source_url: &str,
            resource_type: &str,
        ) -> FfiThrottleDecision;

        /// Returns `true` if `bridge_token` is still registered and live in Rust.
        fn is_bridge_token_active(bridge_token: u64) -> bool;
    }
}
