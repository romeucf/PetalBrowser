//! Native zero-renderer Home and Bookmarks view models (`0` Blink renderers).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::Arc;

use petal_core::BookmarkRecord;

use crate::model::FAVICON_RGBA_BYTES;

/// Accent palette cycled deterministically for pinned Home tiles.
const TILE_ACCENTS_RGB: [u32; 6] = [
    0x3B_82_F6, 0x10_B9_81, 0xF5_9E_0B, 0xEF_44_44, 0x8B_5C_F6, 0xEC_48_99,
];

/// Maximum number of pinned tiles surfaced on the native Home grid.
const MAX_PINNED_TILES: usize = 8;

/// Pinned bookmark tile rendered natively on the CPU Home surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookmarkTile {
    /// Underlying bookmark database row ID.
    pub id: i64,
    /// Display title.
    pub title: String,
    /// Target URL.
    pub url: String,
    /// Packed `0xRRGGBB` tile accent color.
    pub accent_rgb: u32,
    /// Optional 16x16 `RGBA8` site favicon (`1024` bytes) for pinned bookmark chips.
    pub favicon_rgba_16x16: Option<Box<[u8; FAVICON_RGBA_BYTES]>>,
}

impl BookmarkTile {
    /// Builds the bounded list of pinned tiles for saved bookmarks.
    pub fn from_bookmarks(bookmarks: &[BookmarkRecord]) -> Vec<Self> {
        bookmarks
            .iter()
            .take(MAX_PINNED_TILES)
            .enumerate()
            .map(|(idx, record)| Self {
                id: record.id,
                title: record.title.clone(),
                url: record.url.clone(),
                accent_rgb: TILE_ACCENTS_RGB[idx % TILE_ACCENTS_RGB.len()],
                favicon_rgba_16x16: None,
            })
            .collect()
    }
}

/// Folder grouping of bookmarks for the native Bookmarks tree surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookmarkTreeNode {
    /// Folder path label (empty string for root bookmarks).
    pub folder: String,
    /// Bookmarks contained in this folder.
    pub items: Vec<BookmarkRecord>,
}

/// Lightweight download entry rendered in the recent downloads popup and native Downloads page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadViewItem {
    /// Session-local identity for row actions and asynchronous results.
    pub id: u64,
    /// Active engine or native transfer handle, when available.
    pub operation_id: Option<u64>,
    /// Whether the paused transfer can be resumed.
    pub can_resume: bool,
    /// Off-the-record entries are kept in memory only.
    pub private: bool,
    /// Original response MIME type for restoring history records.
    pub mime_type: String,
    /// Start time of the transfer, in Unix seconds.
    pub started_at_secs: i64,
    /// Display filename.
    pub filename: String,
    /// Source URL.
    pub url: String,
    /// Local target path on disk.
    pub target_path: String,
    /// Bytes received so far.
    pub bytes_received: u64,
    /// Total expected bytes, if known.
    pub total_bytes: Option<u64>,
    /// Current status as shown in the native UI.
    pub status: DownloadViewStatus,
    /// Local transfer date is derived from this Unix timestamp (completion time when available).
    pub timestamp_secs: i64,
    /// Measured live transfer rate, when available.
    pub bytes_per_second: Option<u64>,
}

/// Download states shown by the native Downloads page and toolbar menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadViewStatus {
    /// A transfer with incoming data.
    InProgress,
    /// A transfer explicitly paused by the engine.
    Paused,
    /// A completed transfer.
    Completed,
    /// A transfer interrupted before completion.
    Failed,
    /// A transfer canceled by the user.
    Canceled,
    /// A completed transfer whose local file is gone.
    Missing,
}

impl DownloadViewStatus {
    /// Short status label for row badges and the recent downloads popup.
    pub const fn label(self) -> &'static str {
        match self {
            Self::InProgress => "In progress",
            Self::Paused => "Paused",
            Self::Completed => "Completed",
            Self::Failed => "Interrupted",
            Self::Canceled => "Canceled",
            Self::Missing => "Moved or deleted",
        }
    }

    /// Whether a transfer is protected from list clearing and file deletion.
    pub const fn is_active(self) -> bool {
        matches!(self, Self::InProgress | Self::Paused)
    }
}

impl DownloadViewItem {
    /// Whether the row can open a local file.
    pub fn can_open(&self) -> bool {
        self.status == DownloadViewStatus::Completed && !self.target_path.is_empty()
    }

    /// HTTP and HTTPS sources can be requested again by the native download worker.
    pub fn can_retry(&self) -> bool {
        !self.status.is_active()
            && self.url.split_once("://").is_some_and(|(scheme, rest)| {
                !rest.is_empty()
                    && (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
            })
    }
}

/// Transient feedback for a download action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadsFeedback {
    /// User-visible result.
    pub message: String,
    /// When the toast disappears.
    pub expires_at: std::time::Instant,
    /// Whether it exposes the undo action.
    pub undo: bool,
}

/// Lightweight browsing history entry rendered in the native History surface (`Ctrl+H`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryViewItem {
    /// Page title (may be empty for URL-only entries).
    pub title: String,
    /// Visited page URL.
    pub url: String,
    /// Unix epoch seconds of the most recent visit.
    pub visited_at_secs: i64,
    /// Total number of recorded visits to this URL.
    pub visit_count: u32,
    /// Optional shared 16x16 `RGBA8` site favicon (`1024` bytes) from the live favicon cache.
    pub favicon_rgba_16x16: Option<Arc<[u8; FAVICON_RGBA_BYTES]>>,
}

/// Recently closed tab shown in the History page's "Recently closed" pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedTabViewItem {
    /// Last known tab title.
    pub title: String,
    /// Last visited URL.
    pub url: String,
    /// Unix seconds when the tab was closed.
    pub closed_at_secs: i64,
    /// Index into the window's recently-closed stack (oldest first) used to restore it.
    pub stack_index: usize,
    /// Optional shared 16x16 `RGBA8` site favicon.
    pub favicon_rgba_16x16: Option<Arc<[u8; FAVICON_RGBA_BYTES]>>,
}

/// Supported external browser family for icon/badge rendering in the Password Importer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserKind {
    /// Google Chrome.
    Chrome,
    /// Microsoft Edge.
    Edge,
    /// Brave Browser.
    Brave,
    /// Mozilla Firefox (or Gecko fork).
    Firefox,
    /// Waterfox.
    Waterfox,
    /// Zen Browser.
    Zen,
    /// Tor Browser.
    Tor,
    /// Opera.
    Opera,
    /// Opera GX.
    OperaGx,
    /// Vivaldi.
    Vivaldi,
    /// Arc.
    Arc,
    /// Apple Safari.
    Safari,
    /// `DuckDuckGo` Browser.
    DuckDuckGo,
    /// Baidu Browser.
    Baidu,
    /// Chromium or other compatible browser.
    Other,
}

impl BrowserKind {
    /// Short badge monogram rendered inside the browser card icon circle.
    pub const fn badge_letter(self) -> &'static str {
        match self {
            Self::Chrome => "C",
            Self::Edge => "E",
            Self::Brave | Self::Baidu => "B",
            Self::Firefox => "F",
            Self::Waterfox | Self::Other => "W",
            Self::Zen => "Z",
            Self::Tor => "T",
            Self::Opera => "O",
            Self::OperaGx => "G",
            Self::Vivaldi => "V",
            Self::Arc => "A",
            Self::Safari => "S",
            Self::DuckDuckGo => "D",
        }
    }
}

/// Detected external browser installation/profile available to import passwords from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedBrowserItem {
    /// Stable identifier (e.g., `"chrome:Default"`).
    pub id: String,
    /// User-friendly browser name (e.g., `"Google Chrome"`).
    pub name: String,
    /// Profile display label (e.g., `"Personal"` or `"Default"`).
    pub profile_label: String,
    /// Browser brand family for badge icon & accent styling.
    pub kind: BrowserKind,
    /// Packed `0xRRGGBB` brand accent color.
    pub accent_rgb: u32,
    /// Number of saved login entries detected before decryption, if readable.
    pub detected_logins_hint: Option<usize>,
    /// Whether this browser profile has importable login storage present.
    pub has_data: bool,
    /// Friendly single-line status summary (e.g., `"24 logins ready to import"`).
    pub status_hint: String,
}

/// Saved or imported login credential displayed in the Import Passwords & Logins view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedPasswordViewItem {
    /// Database row ID.
    pub id: i64,
    /// Site origin URL or host.
    pub origin_url: String,
    /// Account username or email.
    pub username: String,
    /// Decrypted password (masked in UI unless `reveal_passwords` is enabled).
    pub password: String,
    /// Source browser or CSV label.
    pub source_browser: String,
}

/// Visual tone for an import result feedback banner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportStatusTone {
    /// Informational prompt.
    Info,
    /// Import succeeded.
    Success,
    /// Partial import or browser-protected entries (e.g., Chrome App-Bound `v20` / Primary Password).
    Warning,
    /// Error reading browser data.
    Error,
}

/// Friendly status banner displayed after scanning or importing passwords.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportFeedback {
    /// Banner tone.
    pub tone: ImportStatusTone,
    /// Concise headline.
    pub title: String,
    /// Helpful detail or guidance text.
    pub detail: String,
}

/// View model for Petal's native CPU-rendered Home, Bookmarks, History, Downloads, and Import surfaces.
///
/// Renders with strictly `0` Blink renderer processes and `0` network requests.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NativeHomeModel {
    /// Active filter query entered in the Home/Bookmarks/History search box.
    pub search_query: String,
    /// Pinned bookmark quick-launch tiles.
    pub pinned_tiles: Vec<BookmarkTile>,
    /// Bookmarks grouped by folder for the native Bookmarks view.
    pub recent_tree: Vec<BookmarkTreeNode>,
    /// Whether the full Bookmarks tree view is currently active.
    pub show_bookmarks_view: bool,
    /// Whether the native Downloads history view (`Ctrl+J`) is currently active.
    pub show_downloads_view: bool,
    /// Whether the native Browsing history search view (`Ctrl+H`) is currently active.
    pub show_history_view: bool,
    /// Whether the native Import Passwords & Logins view (`petal://import`) is currently active.
    pub show_import_passwords_view: bool,
    /// Recent and persisted downloads ordered newest first.
    pub downloads: Vec<Arc<DownloadViewItem>>,
    /// Feedback shared across open Downloads views.
    pub downloads_feedback: Option<DownloadsFeedback>,
    /// Browsing history snapshot (newest first, capped); filtering and grouping happen in the UI.
    pub history: Arc<Vec<HistoryViewItem>>,
    /// Bumped whenever [`Self::history`] contents change so the UI can invalidate caches.
    pub history_revision: u64,
    /// Recently closed tabs of the current window, newest first.
    pub recently_closed: Vec<ClosedTabViewItem>,
    /// Installed browsers detected on this computer.
    pub detected_browsers: Vec<DetectedBrowserItem>,
    /// Currently selected browser index in [`Self::detected_browsers`].
    pub selected_browser_index: Option<usize>,
    /// Friendly feedback banner from the most recent scan or import.
    pub import_feedback: Option<ImportFeedback>,
    /// Saved and imported password entries persisted locally in `SQLite`.
    pub saved_passwords: Vec<SavedPasswordViewItem>,
    /// Whether saved passwords are shown unmasked in the UI.
    pub reveal_passwords: bool,
    /// Persisted New Tab visibility and background preferences.
    pub ntp_prefs: crate::ntp_state::NewTabPrefs,
    /// Optional suggested Most Visited sites derived from local history.
    pub most_visited: Vec<crate::ntp_state::MostVisitedSite>,
    /// Cached decoded custom wallpaper texture (`None` unless custom image loaded off-UI-thread).
    pub wallpaper: Option<Arc<crate::ntp_state::WallpaperTexture>>,
    /// True when the configured custom wallpaper file is missing or unreadable on disk.
    pub wallpaper_missing: bool,
    /// Optional shortcut title available for one-click Undo restoration.
    pub undo_removed_shortcut_title: Option<String>,
}

impl NativeHomeModel {
    /// Creates an empty [`NativeHomeModel`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a [`NativeHomeModel`] from persisted [`BookmarkRecord`] entries.
    pub fn from_bookmarks(bookmarks: &[BookmarkRecord]) -> Self {
        let pinned_tiles = BookmarkTile::from_bookmarks(bookmarks);

        let mut grouped: BTreeMap<String, Vec<BookmarkRecord>> = BTreeMap::new();
        for record in bookmarks {
            grouped
                .entry(record.folder.clone())
                .or_default()
                .push(record.clone());
        }

        let recent_tree = grouped
            .into_iter()
            .map(|(folder, items)| BookmarkTreeNode { folder, items })
            .collect();

        Self {
            search_query: String::new(),
            pinned_tiles,
            recent_tree,
            show_bookmarks_view: false,
            show_downloads_view: false,
            show_history_view: false,
            show_import_passwords_view: false,
            downloads: Vec::new(),
            downloads_feedback: None,
            history: Arc::new(Vec::new()),
            history_revision: 0,
            recently_closed: Vec::new(),
            detected_browsers: Vec::new(),
            selected_browser_index: None,
            import_feedback: None,
            saved_passwords: Vec::new(),
            reveal_passwords: false,
            ntp_prefs: crate::ntp_state::NewTabPrefs::default(),
            most_visited: Vec::new(),
            wallpaper: None,
            wallpaper_missing: false,
            undo_removed_shortcut_title: None,
        }
    }

    /// Updates the case-insensitive search query used by [`Self::filtered_bookmarks`].
    pub fn set_search_query(&mut self, query: impl Into<String>) {
        self.search_query = query.into();
    }

    /// Returns references to all bookmarks matching [`Self::search_query`] (case-insensitive
    /// substring match across title, URL, and folder).
    pub fn filtered_bookmarks(&self) -> Vec<&BookmarkRecord> {
        let needle = self.search_query.trim().to_ascii_lowercase();
        self.recent_tree
            .iter()
            .flat_map(|node| node.items.iter())
            .filter(|record| {
                if needle.is_empty() {
                    return true;
                }
                record.title.to_ascii_lowercase().contains(&needle)
                    || record.url.to_ascii_lowercase().contains(&needle)
                    || record.folder.to_ascii_lowercase().contains(&needle)
            })
            .collect()
    }

    /// Always returns `0`: native Home and Bookmarks surfaces never spawn a Blink renderer.
    pub const fn renderer_count(&self) -> u32 {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_bookmarks() -> Vec<BookmarkRecord> {
        vec![
            BookmarkRecord {
                id: 1,
                title: "Rust Language".to_owned(),
                url: "https://www.rust-lang.org".to_owned(),
                folder: "Dev".to_owned(),
                created_at_secs: 1_700_000_000,
            },
            BookmarkRecord {
                id: 2,
                title: "Chromium Content API".to_owned(),
                url: "https://chromium.googlesource.com/chromium/src/+/main/content".to_owned(),
                folder: "Browsers".to_owned(),
                created_at_secs: 1_700_000_100,
            },
            BookmarkRecord {
                id: 3,
                title: "Cargo Book".to_owned(),
                url: "https://doc.rust-lang.org/cargo".to_owned(),
                folder: "Dev".to_owned(),
                created_at_secs: 1_700_000_200,
            },
        ]
    }

    #[test]
    fn from_bookmarks_populates_tiles_and_zero_renderers() {
        let model = NativeHomeModel::from_bookmarks(&sample_bookmarks());
        assert_eq!(model.renderer_count(), 0);
        assert_eq!(model.pinned_tiles.len(), 3);
        assert_eq!(model.recent_tree.len(), 2);
        assert_eq!(model.filtered_bookmarks().len(), 3);
    }

    #[test]
    fn search_query_filters_case_insensitively() {
        let mut model = NativeHomeModel::from_bookmarks(&sample_bookmarks());
        model.set_search_query("RUST");
        let filtered = model.filtered_bookmarks();
        assert_eq!(filtered.len(), 2);
        assert!(filtered.iter().all(|b| b.folder == "Dev"));
    }
}
