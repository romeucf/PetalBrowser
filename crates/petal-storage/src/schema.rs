//! Unified `SQLite` WAL schema DDL including `omnibox_fts` FTS5 virtual table and
//! incremental maintenance staging queue.

use petal_core::StorageError;
use rusqlite::Connection;

/// Unified `SQLite` schema DDL applied after mandatory PRAGMAs on connection open.
pub const UNIFIED_SCHEMA_DDL: &str = r"
CREATE TABLE IF NOT EXISTS bookmarks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    title TEXT NOT NULL,
    url TEXT NOT NULL UNIQUE,
    folder TEXT NOT NULL DEFAULT '',
    tags TEXT NOT NULL DEFAULT '',
    created_at_secs INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_bookmarks_folder ON bookmarks(folder);

CREATE TABLE IF NOT EXISTS history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    url TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    visit_count INTEGER NOT NULL DEFAULT 1,
    visited_at_secs INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_history_visited_at ON history(visited_at_secs DESC);

CREATE TABLE IF NOT EXISTS search_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    query TEXT NOT NULL UNIQUE,
    use_count INTEGER NOT NULL DEFAULT 1,
    searched_at_secs INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_search_history_at ON search_history(searched_at_secs DESC);

CREATE TABLE IF NOT EXISTS sessions (
    slot_key TEXT PRIMARY KEY,
    payload_json TEXT NOT NULL,
    updated_at_secs INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS metadata (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS site_permissions (
    origin TEXT NOT NULL,
    permission TEXT NOT NULL,
    decision TEXT NOT NULL,
    updated_at_secs INTEGER NOT NULL,
    PRIMARY KEY (origin, permission)
);

CREATE TABLE IF NOT EXISTS downloads (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    url TEXT NOT NULL,
    filename TEXT NOT NULL,
    target_path TEXT NOT NULL UNIQUE,
    mime_type TEXT NOT NULL DEFAULT '',
    bytes_received INTEGER NOT NULL DEFAULT 0,
    total_bytes INTEGER,
    state TEXT NOT NULL,
    started_at_secs INTEGER NOT NULL,
    completed_at_secs INTEGER
);

CREATE INDEX IF NOT EXISTS idx_downloads_started_at ON downloads(started_at_secs DESC, id DESC);

CREATE TABLE IF NOT EXISTS passwords (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    origin_url TEXT NOT NULL,
    username TEXT NOT NULL,
    password TEXT NOT NULL,
    source_browser TEXT NOT NULL DEFAULT '',
    created_at_secs INTEGER NOT NULL,
    UNIQUE(origin_url, username)
);

CREATE INDEX IF NOT EXISTS idx_passwords_origin ON passwords(origin_url);

CREATE TABLE IF NOT EXISTS favicons (
    url TEXT PRIMARY KEY,
    host TEXT NOT NULL DEFAULT '',
    rgba_16x16 BLOB NOT NULL,
    updated_at_secs INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_favicons_host ON favicons(host);

-- Staging queue enabling incremental omnibox_fts updates during idle ticks so
-- active browsing writes remain O(1) inside the 500 ms WAL transaction batch.
CREATE TABLE IF NOT EXISTS omnibox_fts_pending (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    source_kind TEXT NOT NULL,
    source_id INTEGER NOT NULL,
    url TEXT NOT NULL,
    title TEXT NOT NULL,
    tags TEXT NOT NULL,
    deleted INTEGER NOT NULL DEFAULT 0
);

CREATE VIRTUAL TABLE IF NOT EXISTS omnibox_fts USING fts5(
    url,
    title,
    tags,
    source_kind UNINDEXED,
    source_id UNINDEXED,
    tokenize = 'unicode61 remove_diacritics 2'
);
";

/// Initializes the unified database schema inside a single transaction.
pub fn initialize_schema(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(UNIFIED_SCHEMA_DDL).map_err(|err| {
        crate::pragma::sqlite_startup_error("failed initializing unified schema", &err)
    })
}
