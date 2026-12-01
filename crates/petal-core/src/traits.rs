//! Cross-crate trait boundaries so Layer 1 crates (`petal-storage`, `petal-adblock`,
//! `petal-chrome`, `petal-engine`) stay completely disjoint from one another.

use std::fmt;

/// Bookmark entry persisted in unified `SQLite` storage and exportable to HTML/JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookmarkRecord {
    /// Stable database row ID (0 for unsaved records).
    pub id: i64,
    /// Human-readable title.
    pub title: String,
    /// Target URL.
    pub url: String,
    /// Optional folder path (e.g., `"Reading/Rust"`).
    pub folder: String,
    /// Unix timestamp in seconds when the bookmark was created.
    pub created_at_secs: i64,
}

/// History visit entry persisted in unified `SQLite` storage (indexed by FTS5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRecord {
    /// Target URL.
    pub url: String,
    /// Document title captured during visit.
    pub title: String,
    /// Unix timestamp in seconds of the visit.
    pub visited_at_secs: i64,
}

/// Download history entry persisted in unified `SQLite` storage (normal profile only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadRecord {
    /// Stable database row ID (0 for unsaved records).
    pub id: i64,
    /// Source URL of the download.
    pub url: String,
    /// Sanitized filename displayed in UI.
    pub filename: String,
    /// Local target path on disk.
    pub target_path: String,
    /// Reported MIME type.
    pub mime_type: String,
    /// Bytes received so far.
    pub bytes_received: u64,
    /// Total expected bytes, if known.
    pub total_bytes: Option<u64>,
    /// Lifecycle status label (`"in_progress"`, `"completed"`, `"cancelled"`, `"failed"`, `"paused"`).
    pub state: String,
    /// Unix timestamp in seconds when the download started.
    pub started_at_secs: i64,
    /// Unix timestamp in seconds when the download completed, if finished.
    pub completed_at_secs: Option<i64>,
}

/// Saved login credential persisted locally in unified `SQLite` storage (never cloud-synced).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordRecord {
    /// Stable database row ID (0 for unsaved records).
    pub id: i64,
    /// Origin or sign-in URL (e.g., `"https://github.com"`).
    pub origin_url: String,
    /// Account username or email address.
    pub username: String,
    /// Decrypted login password stored locally.
    pub password: String,
    /// Source browser or import method label (e.g., `"Google Chrome"`, `"CSV Import"`).
    pub source_browser: String,
    /// Unix timestamp in seconds when the credential was imported or saved.
    pub created_at_secs: i64,
}

/// Errors produced by a [`StorageBackend`] implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageError {
    /// Another connection is preventing access to the database.
    DatabaseBusy,
    /// Invalid database configuration or PRAGMA mismatch.
    InvalidConfig(String),
    /// Serialization or export/import format error.
    FormatError(String),
    /// Underlying I/O or `SQLite` failure.
    Io(String),
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DatabaseBusy => f.write_str("storage database is locked"),
            Self::InvalidConfig(msg) => write!(f, "storage config error: {msg}"),
            Self::FormatError(msg) => write!(f, "storage format error: {msg}"),
            Self::Io(msg) => write!(f, "storage I/O error: {msg}"),
        }
    }
}

impl std::error::Error for StorageError {}

/// Storage abstraction implemented by `petal-storage`.
pub trait StorageBackend {
    /// Enqueues a bookmark write (batched on the 500 ms async write cadence).
    fn upsert_bookmark(&mut self, record: BookmarkRecord) -> Result<(), StorageError>;

    /// Lists all bookmarks currently visible to native Home/Bookmarks surfaces.
    fn list_bookmarks(&self) -> Result<Vec<BookmarkRecord>, StorageError>;

    /// Enqueues a history visit record for FTS5 indexing.
    fn record_visit(&mut self, record: HistoryRecord) -> Result<(), StorageError>;

    /// Flushes any pending batched writes to durable WAL storage.
    fn flush_pending(&mut self) -> Result<usize, StorageError>;
}

/// Request metadata passed to `petal-adblock` from `ContentBrowserClient::CreateURLLoaderThrottles`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterRequest<'a> {
    /// Target request URL.
    pub url: &'a str,
    /// Initiating document URL (empty for top-level navigations).
    pub source_url: &'a str,
    /// Resource type classification (e.g., `"script"`, `"image"`, `"xhr"`).
    pub resource_type: &'a str,
}

/// Decision returned by a [`FilterEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterAction {
    /// Permit the request to proceed normally.
    Allow,
    /// Cancel/block the request at the URL loader throttle boundary.
    Block,
}

/// Content-filtering abstraction implemented by `petal-adblock` (`adblock-rust` 0.13.x).
pub trait FilterEngine {
    /// Evaluates a single network request against the precompiled `FlatBuffers` filter set.
    fn evaluate(&self, request: &FilterRequest<'_>) -> FilterAction;

    /// Returns the memory-mapped filter binary footprint in bytes.
    fn mapped_bytes(&self) -> usize;
}

/// Native CPU-rendered chrome surface rendered without any Blink renderer process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromeSurface {
    /// Top navigation/tab strip (`1920x72`, ~540 KiB backing store).
    TopStrip,
    /// Native Home surface (0 Blink renderers).
    Home,
    /// Native Bookmarks surface (0 Blink renderers).
    Bookmarks,
}

/// OS-native CPU-rendered chrome view contract implemented by `petal-chrome`.
pub trait ChromeView {
    /// Returns the active rendering backend label (e.g., `"win32-gdi-d2d"`, `"appkit"`).
    fn backend_name(&self) -> &'static str;

    /// Returns whether this chrome view owns zero redundant GPU/`WebView` contexts.
    fn uses_cpu_rendering_only(&self) -> bool;

    /// Requests a lightweight repaint of a native chrome surface.
    fn invalidate_surface(&mut self, surface: ChromeSurface);

    /// Returns the allocated framebuffer size in bytes for the top chrome strip.
    fn strip_framebuffer_bytes(&self) -> usize;
}
