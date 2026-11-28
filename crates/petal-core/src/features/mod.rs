//! Mandatory non-extension, non-translation core browser features (Section 5A).
//!
//! Covers:
//! - **5A.1** (`tabs_groups`): Multi-tab management, pinning, bounded recently-closed
//!   (`Ctrl+Shift+T`), and `Normal`-profile session snapshot/restore.
//! - **5A.2** (`tabs_groups`): Color-coded, collapsible tab groups.
//! - **5A.3** (`incognito_bookmarks`): Off-the-record `Incognito` sessions with strict `16 MiB`
//!   RAM cache cap, zero disk persistence, and full memory wipe on close.
//! - **5A.4** (`incognito_bookmarks`): Local bookmarks CRUD, folder tree, search, and
//!   `Netscape` HTML / `JSON` export/import (cloud sync strictly forbidden per Section 5C).
//! - **5A.7** (`downloads_history`): Local download lifecycle, filename sanitization,
//!   pause/resume/retry, and `Incognito` download purge.
//! - **5A.8** (`downloads_history`): Local browsing history (zero `Incognito` recording) and
//!   time-range clear browsing data.
//! - **5A.9** (`controls_zoom_reload`): Per-host `HostZoomMap` zoom ladder, audio mute,
//!   find-in-page, `DevTools` toggle, and headless Print-to-PDF (no `WebUI` Print Preview).
//! - **5A.10** (`controls_zoom_reload`): `Normal` / `BypassingCache` / `CleanProcess` reloads,
//!   omnibox resolution, back/forward, and history-preserving tab duplication.

use std::fmt;

use crate::engine::EngineError;
use crate::invariants::PolicyError;
use crate::traits::StorageError;

pub mod controls_zoom_reload;
pub mod downloads_history;
pub mod incognito_bookmarks;
pub mod tabs_groups;

pub use controls_zoom_reload::{
    FindInPageController, FindInPageState, HostZoomController, NavigationController,
    ReloadController, TabControlsController, ZOOM_STEPS, resolve_omnibox_input,
};
pub use downloads_history::{
    ClearDataReport, ClearDataRequest, ClearDataScope, DownloadId, DownloadItem, DownloadManager,
    DownloadState, HistoryItem, HistoryManager, TimeRange, sanitize_filename,
};
pub use incognito_bookmarks::{
    BookmarkFolderNode, BookmarkId, BookmarkManager, IncognitoManager, IncognitoPolicy,
    IncognitoSession, IncognitoSessionId, IncognitoWipeReport, normalize_folder_path,
};
pub use tabs_groups::{
    ClosedTabRecord, MAX_RECENTLY_CLOSED_TABS, ManagedTab, SessionSnapshot, SessionTabRecord,
    TabGroup, TabGroupColor, TabGroupId, TabManager,
};

/// Hard in-memory HTTP cache ceiling (`16 MiB`) enforced for off-the-record `Incognito` sessions.
pub const INCOGNITO_RAM_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Mandatory non-extension, non-translation core browser features defined in Section 5A.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section5AFeature {
    /// Section 5A.1: Multi-tab lifecycle, pinning, recently-closed reopen, and session restore.
    TabsAndSessionRestore,
    /// Section 5A.2: Color-coded collapsible tab groups.
    TabGroups,
    /// Section 5A.3: Off-the-record `Incognito` mode (`16 MiB` RAM cap, zero disk writes).
    IncognitoMode,
    /// Section 5A.4: Local bookmarks CRUD, folders, search, and HTML/`JSON` export/import.
    LocalBookmarks,
    /// Section 5A.7: Local download manager and `Incognito` download cleanup.
    DownloadManager,
    /// Section 5A.8: Local browsing history and Clear Browsing Data.
    BrowsingHistory,
    /// Section 5A.9: Per-host `HostZoomMap`, audio mute, find-in-page, `DevTools`, and PDF export.
    TabControlsAndZoom,
    /// Section 5A.10: Reload strategies, omnibox URL resolution, and history-preserving navigation.
    ReloadAndNavigation,
}

impl Section5AFeature {
    /// Returns the canonical Section 5A specification identifier (e.g., `"5A.1"`).
    pub const fn code(self) -> &'static str {
        match self {
            Self::TabsAndSessionRestore => "5A.1",
            Self::TabGroups => "5A.2",
            Self::IncognitoMode => "5A.3",
            Self::LocalBookmarks => "5A.4",
            Self::DownloadManager => "5A.7",
            Self::BrowsingHistory => "5A.8",
            Self::TabControlsAndZoom => "5A.9",
            Self::ReloadAndNavigation => "5A.10",
        }
    }
}

/// Complete list of all 8 non-extension, non-translation Section 5A mandatory features.
pub const ALL_SECTION_5A_FEATURES: [Section5AFeature; 8] = [
    Section5AFeature::TabsAndSessionRestore,
    Section5AFeature::TabGroups,
    Section5AFeature::IncognitoMode,
    Section5AFeature::LocalBookmarks,
    Section5AFeature::DownloadManager,
    Section5AFeature::BrowsingHistory,
    Section5AFeature::TabControlsAndZoom,
    Section5AFeature::ReloadAndNavigation,
];

/// Unified error type returned across Section 5A core browser feature controllers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeatureError {
    /// Referenced tab, group, bookmark, download, or `Incognito` session does not exist.
    NotFound(String),
    /// Caller supplied an invalid URL, empty query, out-of-range zoom, or malformed payload.
    InvalidArgument(String),
    /// Requested state transition is invalid (e.g., grouping a pinned tab or invalid download state).
    InvalidState(String),
    /// Operation attempted to persist or leak off-the-record `Incognito` state.
    IncognitoIsolationViolation(String),
    /// Requested allocation exceeds a hard constitutional RAM budget (e.g., `16 MiB` `Incognito` cap).
    MemoryBudgetExceeded {
        /// Requested allocation size in bytes.
        requested_bytes: usize,
        /// Enforced hard ceiling in bytes.
        limit_bytes: usize,
    },
    /// Underlying [`crate::EngineAdapter`] error.
    Engine(EngineError),
    /// Underlying [`crate::StorageBackend`] / export-import error.
    Storage(StorageError),
    /// Section 5C forbidden bloat policy rejection.
    Policy(PolicyError),
}

impl fmt::Display for FeatureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(msg) => write!(f, "feature item not found: {msg}"),
            Self::InvalidArgument(msg) => write!(f, "invalid feature argument: {msg}"),
            Self::InvalidState(msg) => write!(f, "invalid feature state: {msg}"),
            Self::IncognitoIsolationViolation(msg) => {
                write!(f, "incognito isolation violation: {msg}")
            }
            Self::MemoryBudgetExceeded {
                requested_bytes,
                limit_bytes,
            } => write!(
                f,
                "memory budget exceeded: requested {requested_bytes} bytes, limit {limit_bytes} bytes"
            ),
            Self::Engine(err) => write!(f, "{err}"),
            Self::Storage(err) => write!(f, "{err}"),
            Self::Policy(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for FeatureError {}

impl From<EngineError> for FeatureError {
    fn from(value: EngineError) -> Self {
        Self::Engine(value)
    }
}

impl From<StorageError> for FeatureError {
    fn from(value: StorageError) -> Self {
        Self::Storage(value)
    }
}

impl From<PolicyError> for FeatureError {
    fn from(value: PolicyError) -> Self {
        Self::Policy(value)
    }
}
