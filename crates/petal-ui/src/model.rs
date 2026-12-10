//! Core UI view models, commands, error types, and constants for `petal-ui`.

#![forbid(unsafe_code)]

use std::fmt;

use petal_core::{TabId, TabLifecycleState};

use crate::native_home::NativeHomeModel;

/// Height in pixels of the CPU-rendered top chrome strip (tab strip + toolbar).
pub const CHROME_STRIP_HEIGHT_PX: u32 = 72;

/// Height in pixels of the optional bookmarks bar beneath the top chrome strip.
pub const BOOKMARKS_BAR_HEIGHT_PX: u32 = 34;

/// Combined height in pixels when both the top chrome strip and bookmarks bar are visible.
pub const CHROME_WITH_BOOKMARKS_HEIGHT_PX: u32 = CHROME_STRIP_HEIGHT_PX + BOOKMARKS_BAR_HEIGHT_PX;

/// Fixed width in pixels of a pinned tab slot in the left pinned zone.
pub const PINNED_TAB_WIDTH_PX: u32 = 36;

/// Fixed width in pixels of a tab group header pill.
pub const GROUP_PILL_WIDTH_PX: u32 = 88;

/// Minimum width in pixels of a normal (unpinned) tab slot before horizontal scrolling engages.
pub const MIN_TAB_WIDTH_PX: u32 = 96;

/// Maximum width in pixels of a normal (unpinned) tab slot.
pub const MAX_TAB_WIDTH_PX: u32 = 260;

/// Byte size of a strictly 16x16 `RGBA8` favicon buffer (`16 * 16 * 4 = 1024` bytes).
pub const FAVICON_RGBA_BYTES: usize = 16 * 16 * 4;

/// Platform-native window or surface handle owned by a [`crate::NativeWindowChrome`] backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeSurfaceHandle {
    /// Win32 `HWND` cast to `isize`.
    Win32Hwnd(isize),
    /// macOS `AppKit` `NSView` pointer cast to `usize`.
    AppKitNsView(usize),
    /// Linux `Wayland` `wl_surface` pointer cast to `usize`.
    WaylandSurface(usize),
    /// Linux `X11` `Window` XID.
    X11Window(u32),
    /// Deterministic headless mock surface identifier for offline tests.
    HeadlessMock(u64),
}

/// Audio playback and mute indicator state for a tab slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AudioState {
    /// Tab is not playing audio.
    #[default]
    Silent,
    /// Tab is actively playing audible media.
    Playing,
    /// Tab audio is muted by the user.
    Muted,
}

/// Opaque identifier for a visual tab group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TabGroupId(pub u32);

/// Metadata describing a visual tab group pill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabGroupMeta {
    /// Unique group identifier.
    pub id: TabGroupId,
    /// User-visible group title.
    pub label: String,
    /// Packed `0xRRGGBB` accent color.
    pub color_rgb: u32,
    /// Whether non-pinned tabs in this group are collapsed behind the group pill.
    pub collapsed: bool,
}

/// Lightweight tab metadata passed to the virtualized tab strip.
///
/// Strictly avoids thumbnail buffers; only an optional 16x16 `RGBA` favicon is permitted.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct TabStripItem {
    /// Control-plane tab identifier.
    pub id: TabId,
    /// Display title for the tab slot.
    pub title: String,
    /// Optional 16x16 `RGBA8` favicon (`1024` bytes). Zero thumbnail buffers are permitted.
    pub favicon_rgba_16x16: Option<Box<[u8; FAVICON_RGBA_BYTES]>>,
    /// Optional tab group membership.
    pub group_id: Option<TabGroupId>,
    /// Whether the tab is pinned to the compact left zone.
    pub is_pinned: bool,
    /// Whether this tab is currently active in the foreground.
    pub is_active: bool,
    /// Whether a navigation is in flight for this tab, including in the background.
    pub is_loading: bool,
    /// Current four-state lifecycle classification.
    pub lifecycle_state: TabLifecycleState,
    /// Current audio playback/mute state.
    pub audio_state: AudioState,
    /// Whether the user has marked this tab as keep-active (exempt from auto-discard).
    pub is_keep_active: bool,
}

/// Complete view model rendered by a [`crate::NativeWindowChrome`] implementation.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChromeViewModel {
    /// Ordered list of open tabs.
    pub tabs: Vec<TabStripItem>,
    /// Metadata for tab groups referenced by [`Self::tabs`].
    pub groups: Vec<TabGroupMeta>,
    /// Horizontal scroll offset in pixels for the normal tab zone.
    pub scroll_offset_px: u32,
    /// Current text displayed in the omnibox / address bar.
    pub address_bar_text: String,
    /// Whether backward navigation is currently available.
    pub can_go_back: bool,
    /// Whether forward navigation is currently available.
    pub can_go_forward: bool,
    /// Whether the active tab is currently loading.
    pub is_loading: bool,
    /// Whether Petal Shields resource filtering is active for the active tab.
    pub shields_active: bool,
    /// Whether the active tab's URL is currently saved in bookmarks.
    pub current_url_bookmarked: bool,
    /// Whether the 26 px bookmarks bar is visible beneath the 72 px chrome strip.
    pub show_bookmarks_bar: bool,
    /// Saved bookmarks for the bar when the Home tiles show Speed Dial shortcuts.
    pub bookmarks_bar_tiles: Option<Vec<crate::native_home::BookmarkTile>>,
    /// Whether the native zero-renderer Home surface is currently shown.
    pub showing_native_home: bool,
    /// Whether the window is currently in borderless full-screen mode.
    pub fullscreen: bool,
    /// Summaries of other open browser windows that can be merged into this window.
    pub mergeable_windows: Vec<String>,
    /// State for the native zero-renderer Home and Bookmarks surfaces.
    pub native_home: NativeHomeModel,
    /// Optional floating "Save password?" / "Update password?" prompt for the active tab.
    pub password_prompt: Option<PasswordPromptModel>,
}

/// Floating native prompt offering to save or update captured login credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordPromptModel {
    /// Origin URL of the submitted login form (scheme + host).
    pub origin_url: String,
    /// User-friendly site host label (e.g., `"github.com"`).
    pub host_label: String,
    /// Captured username or email (may be empty).
    pub username: String,
    /// Captured password.
    pub password: String,
    /// True when updating an existing saved username on this site.
    pub is_update: bool,
}

impl ChromeViewModel {
    /// Saved bookmarks displayed in the bar.
    pub fn bookmarks_bar_tiles(&self) -> &[crate::native_home::BookmarkTile] {
        self.bookmarks_bar_tiles
            .as_deref()
            .unwrap_or(&self.native_home.pinned_tiles)
    }

    /// Returns the total height in pixels occupied by native browser chrome (`98` when
    /// `show_bookmarks_bar` is `true`, otherwise `72`).
    pub const fn chrome_height_px(&self) -> u32 {
        if self.show_bookmarks_bar {
            CHROME_WITH_BOOKMARKS_HEIGHT_PX
        } else {
            CHROME_STRIP_HEIGHT_PX
        }
    }
}

/// Category of an omnibox dropdown suggestion row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OmniboxPopupKind {
    /// Previously visited website or bookmark (`globe` icon).
    Site,
    /// Search engine fallback (`magnifying glass` icon).
    SearchEngine,
    /// Previously executed search query (`clock` icon).
    PastSearch,
}

/// Single prediction item displayed in the floating Win32 omnibox dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OmniboxPopupItem {
    /// Icon category rendered on the left of the row.
    pub kind: OmniboxPopupKind,
    /// Primary display text (site title or query string).
    pub primary_text: String,
    /// Secondary muted text (`"youtube.com"`, `"Google Search"`, or empty).
    pub secondary_text: String,
    /// Value placed in the omnibox editor when this item is selected.
    pub edit_text: String,
    /// Destination URL or search URL navigated when activated.
    pub target_url: String,
    /// Raw search query if activating this item should record a search.
    pub search_query: Option<String>,
}

/// User-initiated UI commands emitted by a [`crate::NativeWindowChrome`] surface.
#[derive(Debug, Clone, PartialEq)]
pub enum UiCommand {
    /// Evaluate background tabs on the owning UI thread.
    ReclaimIdle,
    /// Toggle resource filtering for the active tab.
    ToggleShields,
    /// Open an isolated private tab.
    NewPrivateTab,
    /// Cancel current navigation.
    Stop,
    /// Close the interactive window after releasing engine resources.
    CloseWindow,
    /// Synchronize the child surface with the client area.
    Resize,
    /// Open a new tab on the native Home surface.
    NewTab,
    /// Close the specified tab.
    CloseTab(TabId),
    /// Reopen the most recently closed tab.
    ReopenClosedTab,
    /// Activate/focus the specified tab.
    SelectTab(TabId),
    /// Move a tab to a zero-based index in strip order.
    ReorderTab {
        /// Tab being dragged.
        tab: TabId,
        /// Destination index within the current tab order.
        index: usize,
    },
    /// Cycle to the next tab in strip order.
    NextTab,
    /// Toggle pinned state for the specified tab.
    TogglePin(TabId),
    /// Toggle audio mute state for the specified tab.
    ToggleMute(TabId),
    /// Toggle collapsed/expanded state for a tab group.
    ToggleGroupCollapse(TabGroupId),
    /// Navigate the active tab to the given URL or search query.
    Navigate(String),
    /// User edited the omnibox text and wants updated offline predictions.
    OmniboxInputChanged {
        /// Current typed query string.
        query: String,
        /// True when forward-typing at the end of the text allows inline suffix completion.
        allow_inline: bool,
    },
    /// Activate a specific prediction item from the omnibox dropdown.
    SelectOmniboxSuggestion(OmniboxPopupItem),
    /// Navigate backward in the active tab.
    GoBack,
    /// Navigate forward in the active tab.
    GoForward,
    /// Open the native browser print dialog for the active tab.
    Print,
    /// Export the active tab's page as a PDF file.
    ExportPdf,
    /// Reload the active tab using the requested [`petal_core::ReloadMode`].
    Reload(petal_core::ReloadMode),
    /// Focus and select the address bar text.
    FocusAddressBar,
    /// Move native keyboard focus to the active `WebContents`.
    FocusWebContent {
        /// Active tab that owns the web view.
        tab: TabId,
        /// For Tab traversal, false enters at the first DOM stop and true at the last.
        reverse: Option<bool>,
    },
    /// Apply or release Petal's tab-scoped accessibility request.
    SetWebAccessibility {
        /// Tab whose web tree is requested.
        tab: TabId,
        /// Whether the tree is needed.
        enabled: bool,
    },
    /// Open the in-page find bar.
    OpenFindInPage,
    /// Print the active page to PDF.
    PrintToPdf,
    /// Save the active page to disk.
    SavePage,
    /// Adjust zoom factor by a relative delta.
    ZoomDelta(f64),
    /// Reset zoom factor to `1.0` (100%).
    ZoomReset,
    /// Toggle developer tools for the active tab.
    ToggleDevTools,
    /// Toggle keep-active exemption for the specified tab.
    ToggleKeepActive(TabId),
    /// Toggle borderless full-screen window mode (`F11`).
    ToggleFullscreen,
    /// Toggle visibility of the 26 px bookmarks bar.
    ToggleBookmarksBar,
    /// Toggle bookmark status for the active tab's URL.
    ToggleBookmark,
    /// Remove the saved bookmark with this URL.
    RemoveBookmark(String),
    /// Open the lightweight native task manager view.
    OpenTaskManager,
    /// Open the native zero-renderer Bookmarks surface.
    OpenBookmarks,
    /// Open the native zero-renderer Downloads history surface (`Ctrl+J`).
    OpenDownloads,
    /// Open the native zero-renderer Browsing history search tab (`Ctrl+H`).
    OpenHistory,
    /// Filter browsing history results inside the native History view.
    SearchHistory(String),
    /// Delete a single browsing history URL entry.
    DeleteHistoryEntry(String),
    /// Delete multiple browsing history URLs in a single transaction.
    DeleteHistoryUrls(Vec<String>),
    /// Delete all browsing history entries visited at or after `start_secs` (inclusive).
    DeleteHistorySince(i64),
    /// Delete all browsing history entries matching the normalized site key (`example.com`).
    ForgetHistorySite(String),
    /// Re-insert previously deleted history entries with their original visit counts and timestamps (undo).
    RestoreHistoryEntries(Vec<crate::history_state::DeletedEntry>),
    /// Open a URL in a new incognito tab.
    OpenUrlInIncognito(String),
    /// Copy plain UTF-8 text to the OS clipboard.
    CopyToClipboard(String),
    /// Bookmark a specific URL and title without requiring it to be the active tab.
    BookmarkUrl {
        /// Page title.
        title: String,
        /// Page URL.
        url: String,
    },
    /// Reopen a specific recently-closed tab by its `TabManager` stack index.
    ReopenClosedTabAt(usize),
    /// Open an external URL or local file passed from the OS shell in a new tab.
    OpenExternalUrl(String),
    /// Open a new standalone browser window (`Ctrl+N`).
    NewWindow,
    /// Open a new standalone browser window preloaded with external URLs.
    NewWindowWithUrls(Vec<String>),
    /// Merge all other open windows (or the single other window) into this window (`Ctrl+Shift+M`).
    MergeWindows,
    /// Merge the other open window at the given index (`mergeable_windows[idx]`) into this window.
    MergeWindow(usize),
    /// Register Petal on Windows and open Default Apps settings to set it as default browser.
    SetDefaultBrowser,
    /// Clear all browsing history entries.
    ClearHistory,
    /// Open a downloaded file at the given local path.
    OpenDownload(String),
    /// Invoke a download manager action on a stable row.
    DownloadAction(u64, DownloadAction),
    /// Open the configured downloads folder.
    OpenDownloadsFolder,
    /// Remove the selected category of inactive list entries.
    ClearDownloads(DownloadClearScope),
    /// Restore the most recently removed download entries.
    UndoDownloads,
    /// Refresh existence status for files in Downloads.
    RefreshDownloads,
    /// Open the native zero-renderer Import Passwords & Logins surface.
    OpenImportPasswords,
    /// Rescan the machine for installed browsers and saved login profiles.
    RefreshDetectedBrowsers,
    /// Select a detected browser card by index in [`crate::NativeHomeModel::detected_browsers`].
    SelectImportBrowser(usize),
    /// Import saved passwords and logins from the detected browser at the given index.
    ImportPasswordsFromBrowser(usize),
    /// Open an OS file picker to import passwords from a local CSV export file.
    ImportPasswordsFromCsv,
    /// Delete a saved password entry by database row ID.
    DeleteSavedPassword(i64),
    /// Clear all saved/imported password entries.
    ClearSavedPasswords,
    /// Toggle plaintext/masked password visibility in the Import Passwords view.
    ToggleShowPasswords,
    /// Persist a captured website credential to local `SQLite` storage.
    SaveCapturedPassword {
        /// Origin URL of the login site.
        origin_url: String,
        /// Username or email.
        username: String,
        /// Password to save or update.
        password: String,
    },
    /// Dismiss the active "Save password?" prompt without saving.
    DismissPasswordPrompt,
    /// Trigger page translation for the active tab.
    TranslatePage,
    /// User edited the New Tab hero search input and wants local autocomplete predictions.
    HomeSearchInputChanged {
        /// Current typed query string.
        query: String,
    },
    /// Open a URL in a new normal tab (optionally in the background).
    OpenUrlInNewTab {
        /// Target URL to navigate.
        url: String,
        /// When `true`, keep the current tab active.
        background: bool,
    },
    /// Open a URL in a new isolated private (incognito) tab.
    OpenUrlInPrivateTab(String),
    /// Add a new Speed Dial shortcut on the New Tab page.
    AddSpeedDialTile {
        /// Display name (may be empty to derive from domain).
        title: String,
        /// Normalized URL.
        url: String,
    },
    /// Edit an existing Speed Dial shortcut at `index`.
    EditSpeedDialTile {
        /// Zero-based tile index.
        index: usize,
        /// Updated display name.
        title: String,
        /// Updated normalized URL.
        url: String,
    },
    /// Reorder a Speed Dial shortcut from `from` to `to`.
    MoveSpeedDialTile {
        /// Source index.
        from: usize,
        /// Destination index.
        to: usize,
    },
    /// Remove the Speed Dial shortcut at `index` (retaining Undo rollback).
    RemoveSpeedDialTile(usize),
    /// Undo the most recent Speed Dial shortcut removal.
    UndoRemoveSpeedDialTile,
    /// Dismiss the active Undo banner without restoring.
    DismissUndoToast,
    /// Permanently pin a suggested Most Visited site into Speed Dial.
    PinMostVisitedSite {
        /// Display title.
        title: String,
        /// Target URL.
        url: String,
    },
    /// Dismiss a Most Visited host so it no longer appears in suggestions.
    DismissMostVisitedSite(String),
    /// Persist updated New Tab visibility/background customization preferences.
    UpdateNewTabPrefs(crate::ntp_state::NewTabPrefs),
    /// Open the native Windows image file picker for a custom New Tab wallpaper.
    PickNewTabWallpaper,
}

/// Operations exposed for a single download manager row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadAction {
    /// Open the completed file.
    Open,
    /// Reveal the completed file in Explorer.
    Reveal,
    /// Copy the full download source URL.
    CopyLink,
    /// Copy the local file path.
    CopyPath,
    /// Pause the live transfer.
    Pause,
    /// Resume the live transfer.
    Resume,
    /// Cancel the live transfer.
    Cancel,
    /// Request the original URL again.
    Retry,
    /// Remove this entry from the list only.
    Remove,
    /// Delete the file and then remove its entry, after confirmation.
    DeleteFile,
}

/// Inactive entries selected by the Clear downloads confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadClearScope {
    /// Completed entries, including moved or deleted files.
    Completed,
    /// Failed and canceled entries.
    Failed,
    /// All inactive entries.
    All,
}

impl UiCommand {
    /// Dispatch a web focus or accessibility command through the engine boundary.
    pub fn dispatch_to_web(
        &self,
        engine: &mut impl petal_core::EngineAdapter,
    ) -> Option<Result<(), petal_core::EngineError>> {
        match *self {
            Self::FocusWebContent { tab, reverse } => Some(engine.focus_web_content(tab, reverse)),
            Self::SetWebAccessibility { tab, enabled } => {
                Some(engine.set_web_accessibility(tab, enabled))
            }
            _ => None,
        }
    }
}

/// Errors returned by [`crate::NativeWindowChrome`] backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiError {
    /// Requested native backend is unavailable on this host or build configuration.
    BackendUnavailable(String),
    /// Native OS window or software surface creation failed.
    WindowCreationFailed(String),
    /// Invalid viewport dimensions or layout geometry were supplied.
    InvalidGeometry(String),
}

impl fmt::Display for UiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BackendUnavailable(msg) => write!(f, "UI backend unavailable: {msg}"),
            Self::WindowCreationFailed(msg) => write!(f, "window creation failed: {msg}"),
            Self::InvalidGeometry(msg) => write!(f, "invalid UI geometry: {msg}"),
        }
    }
}

impl std::error::Error for UiError {}
