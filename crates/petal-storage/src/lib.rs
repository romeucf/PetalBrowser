//! Unified `SQLite` WAL storage engine, dedicated same-thread storage actor, verified PRAGMAs,
//! FTS5 `omnibox_fts` prefix search, 500 ms async write batcher, HTTP Simple Cache + 8–16 MiB
//! `MemoryCache` configuration, and local HTML/JSON bookmark export/import.
//!
//! Cloud sync and user accounts are strictly forbidden (Section 5C).

#![forbid(unsafe_code)]

pub mod actor;
pub mod export;
pub mod fts;
pub mod passwords_import;
pub mod pragma;
pub mod schema;
pub mod site_permissions;

use petal_core::{
    BookmarkRecord, HTTP_MEMORY_CACHE_DEFAULT_BYTES, HTTP_MEMORY_CACHE_MAX_BYTES,
    HTTP_MEMORY_CACHE_MIN_BYTES, HistoryRecord, StorageBackend, StorageError, ThreadAffine,
};

pub use actor::{
    DEFAULT_IDLE_FTS_BATCH, FaviconRecord, FlushStats, HistoryRow, MAX_WRITE_BATCH_OPS,
    STORAGE_CHANNEL_CAPACITY, SearchQueryRecord, StorageActorConfig, StorageHandle, StorageWriteOp,
};
pub use export::{export_bookmarks_html, export_bookmarks_json, import_bookmarks_json};
pub use fts::{
    OmniboxMatch, build_fts5_prefix_query, maintain_omnibox_fts_incremental, query_omnibox_prefix,
};
pub use passwords_import::{
    ChromiumLocalStateInfo, FirefoxKey4Material, FirefoxLoginCiphertext, FirefoxPbeParams,
    FirefoxProfileEntry, RawChromiumLogin, RawFirefoxLogin, count_chromium_login_rows,
    count_firefox_logins_json, decode_base64, decode_csv_bytes, extract_chromium_local_state,
    parse_firefox_login_blob, parse_firefox_logins_json, parse_firefox_pbe_blob,
    parse_firefox_profiles_ini, parse_passwords_csv, read_chromium_login_rows,
    read_firefox_key4_material,
};
pub use pragma::{
    PragmaAuditReport, SQLITE_CACHE_SIZE_KIB, SQLITE_HARD_HEAP_LIMIT_BYTES, SQLITE_MMAP_SIZE_BYTES,
    SQLITE_PAGE_SIZE, apply_and_verify_pragmas, query_pragma_audit,
};
pub use schema::{UNIFIED_SCHEMA_DDL, initialize_schema};
pub use site_permissions::SqliteSitePermissionStore;

/// Mandatory `SQLite` WAL write-batching window in milliseconds.
pub const ASYNC_WRITE_BATCH_MS: u64 = 500;

/// Mandatory `SQLite` PRAGMA statements applied on every connection open (strict order:
/// `page_size = 4096` before schema creation and WAL/EXCLUSIVE transition).
pub const MANDATORY_SQLITE_PRAGMAS: &[&str] = &[
    "PRAGMA page_size = 4096;",
    "PRAGMA locking_mode = EXCLUSIVE;",
    "PRAGMA journal_mode = WAL;",
    "PRAGMA synchronous = NORMAL;",
    "PRAGMA cache_size = -1024;",
    "PRAGMA temp_store = FILE;",
    "PRAGMA hard_heap_limit = 4194304;",
    "PRAGMA mmap_size = 0;",
];

/// Unified `SQLite` schema DDL (bookmarks, history, sessions, metadata, and `omnibox_fts` FTS5).
pub const UNIFIED_SCHEMA_SQL: &str = UNIFIED_SCHEMA_DDL;

/// Validated configuration for the unified `SQLite` WAL store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqlitePragmaConfig {
    /// Page size in bytes (must be 4096).
    pub page_size: u32,
    /// Negative KiB cache cap (must be -1024 for 1 MiB).
    pub cache_size_kib: i32,
    /// Hard `SQLite` heap limit in bytes (must be 4,194,304 = 4 MiB).
    pub hard_heap_limit_bytes: u64,
    /// Memory-map size in bytes (must be 0 to avoid RSS/PSS inflation).
    pub mmap_size_bytes: u64,
    /// Async write batching interval in milliseconds (must be 500 ms).
    pub write_batch_ms: u64,
}

impl Default for SqlitePragmaConfig {
    fn default() -> Self {
        Self {
            page_size: 4096,
            cache_size_kib: -1024,
            hard_heap_limit_bytes: 4_194_304,
            mmap_size_bytes: 0,
            write_batch_ms: ASYNC_WRITE_BATCH_MS,
        }
    }
}

/// Configuration for Chromium disk HTTP Simple Cache + 8–16 MiB `MemoryCache`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpCacheConfig {
    /// Path to disk Simple Cache directory.
    pub simple_cache_path: String,
    /// In-memory `MemoryCache` ceiling in bytes (8–16 MiB).
    pub memory_cache_cap_bytes: usize,
}

impl HttpCacheConfig {
    /// Validates and builds an [`HttpCacheConfig`].
    pub fn new(
        simple_cache_path: impl Into<String>,
        memory_cache_cap_bytes: usize,
    ) -> Result<Self, StorageError> {
        if !(HTTP_MEMORY_CACHE_MIN_BYTES..=HTTP_MEMORY_CACHE_MAX_BYTES)
            .contains(&memory_cache_cap_bytes)
        {
            return Err(StorageError::InvalidConfig(format!(
                "memory_cache_cap_bytes ({memory_cache_cap_bytes}) must be within 8–16 MiB"
            )));
        }
        Ok(Self {
            simple_cache_path: simple_cache_path.into(),
            memory_cache_cap_bytes,
        })
    }

    /// Creates a config with the default 8 MiB `MemoryCache` cap.
    pub fn with_default_cap(simple_cache_path: impl Into<String>) -> Self {
        Self {
            simple_cache_path: simple_cache_path.into(),
            memory_cache_cap_bytes: HTTP_MEMORY_CACHE_DEFAULT_BYTES,
        }
    }
}

/// Thread-affine in-memory bootstrap storage implementing [`StorageBackend`] with write batching.
#[derive(Debug)]
pub struct StubStorageBackend {
    pragma_config: SqlitePragmaConfig,
    bookmarks: ThreadAffine<Vec<BookmarkRecord>>,
    pending_history: ThreadAffine<Vec<HistoryRecord>>,
    committed_history: ThreadAffine<Vec<HistoryRecord>>,
}

impl Default for StubStorageBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl StubStorageBackend {
    /// Constructs a new empty thread-affine bootstrap storage backend.
    pub fn new() -> Self {
        Self {
            pragma_config: SqlitePragmaConfig::default(),
            bookmarks: ThreadAffine::new(Vec::new()),
            pending_history: ThreadAffine::new(Vec::new()),
            committed_history: ThreadAffine::new(Vec::new()),
        }
    }

    /// Returns the mandatory `SQLite` PRAGMA configuration attached to this store.
    pub const fn pragma_config(&self) -> SqlitePragmaConfig {
        self.pragma_config
    }

    /// Exports bookmarks to a Netscape-compatible local HTML string (no cloud sync).
    pub fn export_bookmarks_html(&self) -> String {
        export_bookmarks_html(&self.bookmarks)
    }

    /// Exports bookmarks to a self-contained local JSON array (no cloud sync).
    pub fn export_bookmarks_json(&self) -> String {
        export_bookmarks_json(&self.bookmarks)
    }
}

impl StorageBackend for StubStorageBackend {
    fn upsert_bookmark(&mut self, record: BookmarkRecord) -> Result<(), StorageError> {
        if let Some(existing) = self.bookmarks.iter_mut().find(|b| b.url == record.url) {
            *existing = record;
        } else {
            self.bookmarks.push(record);
        }
        Ok(())
    }

    fn list_bookmarks(&self) -> Result<Vec<BookmarkRecord>, StorageError> {
        Ok(self.bookmarks.to_vec())
    }

    fn record_visit(&mut self, record: HistoryRecord) -> Result<(), StorageError> {
        self.pending_history.push(record);
        Ok(())
    }

    fn flush_pending(&mut self) -> Result<usize, StorageError> {
        let count = self.pending_history.len();
        self.committed_history
            .extend(self.pending_history.drain(..));
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mandatory_pragmas_match_constitution() {
        let cfg = SqlitePragmaConfig::default();
        assert_eq!(cfg.page_size, 4096);
        assert_eq!(cfg.cache_size_kib, -1024);
        assert_eq!(cfg.hard_heap_limit_bytes, 4_194_304);
        assert_eq!(cfg.mmap_size_bytes, 0);
        assert_eq!(cfg.write_batch_ms, 500);
        assert_eq!(MANDATORY_SQLITE_PRAGMAS.len(), 8);
        assert_eq!(MANDATORY_SQLITE_PRAGMAS[0], "PRAGMA page_size = 4096;");
    }

    #[test]
    fn bookmarks_export_and_import_roundtrip() {
        let mut store = StubStorageBackend::new();
        store
            .upsert_bookmark(BookmarkRecord {
                id: 1,
                title: "Petal".to_owned(),
                url: "https://example.org".to_owned(),
                folder: "Browser".to_owned(),
                created_at_secs: 1_700_000_000,
            })
            .expect("upsert succeeds");
        let html = store.export_bookmarks_html();
        let json = store.export_bookmarks_json();
        assert!(html.contains("https://example.org"));
        assert!(json.contains("\"title\":\"Petal\""));

        let imported = import_bookmarks_json(&json).expect("json import succeeds");
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].url, "https://example.org");
        assert_eq!(imported[0].folder, "Browser");
    }
}
