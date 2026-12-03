//! Single-threaded dedicated `SQLite` WAL storage actor (`StorageActor` / `StorageHandle`).
//!
//! Architecture & Allocator Discipline:
//! - One dedicated OS thread owns `rusqlite::Connection` exclusively, verified via
//!   `petal_core::ThreadAffinityGuard` so every `SQLite` statement and Rust buffer stays
//!   strictly on the actor thread (avoiding the 1.97x cross-thread memory retention penalty).
//! - Write operations arrive over a bounded channel (`STORAGE_CHANNEL_CAPACITY`) and coalesce
//!   into single WAL transactions every `500 ms` (`ASYNC_WRITE_BATCH_MS`), minimizing fsync
//!   and CPU wakeups.
//! - Synchronous reads route through the owning actor so `PRAGMA locking_mode = EXCLUSIVE;`
//!   holds cleanly with zero lock contention.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use petal_core::{
    BookmarkRecord, DownloadRecord, HistoryRecord, PasswordRecord, StorageBackend, StorageError,
    ThreadAffinityGuard,
};
use rusqlite::{Connection, OpenFlags, params};

use crate::ASYNC_WRITE_BATCH_MS;
use crate::export::{export_bookmarks_html, export_bookmarks_json, import_bookmarks_json};
use crate::fts::{OmniboxMatch, maintain_omnibox_fts_incremental, query_omnibox_prefix};
use crate::pragma::{
    PragmaAuditReport, apply_and_verify_pragmas, query_pragma_audit, sqlite_startup_error,
};
use crate::schema::initialize_schema;

/// Bounded capacity of the command channel feeding the dedicated storage actor thread.
pub const STORAGE_CHANNEL_CAPACITY: usize = 4096;

/// Maximum queued write ops before an early WAL commit occurs prior to the 500 ms timer.
pub const MAX_WRITE_BATCH_OPS: usize = 256;

/// Default maximum `omnibox_fts` pending rows applied per idle tick.
pub const DEFAULT_IDLE_FTS_BATCH: usize = 256;

/// Persisted `16x16` `RGBA8` site favicon cached offline in `SQLite`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaviconRecord {
    /// Canonical page URL associated with the favicon.
    pub url: String,
    /// Lowercase hostname for host-level fallback hydration.
    pub host: String,
    /// Strictly `16x16` `RGBA8` pixel buffer (`1024` bytes).
    pub rgba_16x16: Box<[u8; 1024]>,
    /// Unix epoch seconds of the most recent update.
    pub updated_at_secs: i64,
}

/// Persisted omnibox search query frequency record stored offline in `SQLite`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQueryRecord {
    /// Original search text entered by the user.
    pub query: String,
    /// Number of times this query was executed.
    pub use_count: u64,
    /// Unix epoch seconds of the most recent search.
    pub searched_at_secs: i64,
}

/// Persisted history entry including its aggregate visit count (History manager snapshot/undo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRow {
    /// Visited URL.
    pub url: String,
    /// Last recorded document title.
    pub title: String,
    /// Total recorded visits.
    pub visit_count: u32,
    /// Unix seconds of the most recent visit.
    pub visited_at_secs: i64,
}

/// Mutating operation batched into the 500 ms `SQLite` WAL commit cadence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageWriteOp {
    /// Insert or update a bookmark (also enqueues an `omnibox_fts` pending update).
    UpsertBookmark {
        /// Bookmark payload.
        record: BookmarkRecord,
        /// Space-separated bookmark tags indexed by `omnibox_fts`.
        tags: String,
    },
    /// Delete a bookmark by URL (also enqueues an `omnibox_fts` delete).
    DeleteBookmark {
        /// Target URL to delete.
        url: String,
    },
    /// Record a history visit (increments `visit_count` on duplicate URL and queues FTS update).
    RecordVisit(HistoryRecord),
    /// Delete a single browsing history entry by URL (also enqueues an `omnibox_fts` delete).
    DeleteHistoryUrl {
        /// Target URL to delete.
        url: String,
    },
    /// Clear all browsing history entries and any associated `omnibox_fts` history rows.
    ClearHistory,
    /// Delete many history entries by exact URL in one transaction.
    DeleteHistoryUrls {
        /// Target URLs to delete.
        urls: Vec<String>,
    },
    /// Delete history entries whose last visit falls in the inclusive `[start_secs, end_secs]` range.
    DeleteHistoryRange {
        /// Inclusive start timestamp in seconds.
        start_secs: i64,
        /// Inclusive end timestamp in seconds.
        end_secs: i64,
    },
    /// Delete every history entry whose site key (host without `www.` or port) equals `host`.
    DeleteHistoryHost {
        /// Normalized site key (see `petal_core::site_key_from_url`).
        host: String,
    },
    /// Re-insert previously deleted entries with their exact visit count and timestamp (undo).
    RestoreHistory(Vec<HistoryRow>),
    /// Record an executed search query (normal profile only) for offline omnibox predictions.
    RecordSearchQuery {
        /// Search query text.
        query: String,
        /// Unix timestamp in seconds.
        searched_at_secs: i64,
    },
    /// Insert or update a local download history record (normal profile only).
    UpsertDownload(DownloadRecord),
    /// Remove download history by exact destination path. Does not access the files.
    DeleteDownloads(Vec<String>),
    /// Insert or update an imported/saved password login record.
    UpsertPassword(PasswordRecord),
    /// Delete a saved password record by row ID.
    DeletePassword {
        /// Row ID to delete.
        id: i64,
    },
    /// Clear all saved password entries.
    ClearPasswords,
    /// Persist a serialized session payload locally under `slot_key`.
    SaveSession {
        /// Stable slot identifier (e.g., `"last_session"`).
        slot_key: String,
        /// Serialized JSON session string.
        payload_json: String,
        /// Unix timestamp in seconds.
        updated_at_secs: i64,
    },
    /// Set a key/value metadata entry.
    SetMetadata {
        /// Metadata key.
        key: String,
        /// Metadata value.
        value: String,
    },
    /// Persist or update a `16x16` `RGBA8` site favicon (`1024` bytes) for a normal-profile URL.
    UpsertFavicon {
        /// Canonical page URL.
        url: String,
        /// Lowercase hostname.
        host: String,
        /// Strictly `16x16` `RGBA8` pixel buffer (`1024` bytes).
        rgba_16x16: Box<[u8; 1024]>,
        /// Unix timestamp in seconds.
        updated_at_secs: i64,
    },
}

/// Statistics returned when pending WAL writes are committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FlushStats {
    /// Number of [`StorageWriteOp`] entries committed in this flush.
    pub committed_ops: usize,
    /// Number of `omnibox_fts` pending entries synchronized (if requested).
    pub fts_rows_indexed: usize,
}

enum StorageReadOp {
    AuditPragmas,
    TrimIdle,
    ListBookmarks,
    RecentHistory { limit: usize },
    HistorySnapshot { limit: usize },
    SearchHistory { query: String, limit: usize },
    SuggestSites { query: String, limit: usize },
    SuggestSearches { query: String, limit: usize },
    ListDownloads { limit: usize },
    ListPasswords,
    ListFavicons { limit: usize },
    SearchOmnibox { query: String, limit: usize },
    LoadSession { slot_key: String },
    GetMetadata { key: String },
    PendingFtsCount,
    ExportBookmarksHtml,
    ExportBookmarksJson,
}

enum StorageReadResult {
    Pragmas(PragmaAuditReport),
    Bookmarks(Vec<BookmarkRecord>),
    History(Vec<HistoryRecord>),
    HistoryRows(Vec<HistoryRow>),
    SearchQueries(Vec<SearchQueryRecord>),
    Downloads(Vec<DownloadRecord>),
    Passwords(Vec<PasswordRecord>),
    Favicons(Vec<FaviconRecord>),
    Omnibox(Vec<OmniboxMatch>),
    OptionalString(Option<String>),
    Count(usize),
    Text(String),
}

enum ActorMessage {
    Write(StorageWriteOp),
    WriteBatch(Vec<StorageWriteOp>),
    Flush {
        sync_fts: bool,
        reply: SyncSender<Result<FlushStats, StorageError>>,
    },
    IdleFtsTick {
        max_items: usize,
        reply: SyncSender<Result<usize, StorageError>>,
    },
    Read {
        op: StorageReadOp,
        reply: SyncSender<Result<StorageReadResult, StorageError>>,
    },
    ReadDownloads {
        limit: usize,
        done: Box<dyn FnOnce(Result<Vec<DownloadRecord>, StorageError>) + Send>,
    },
    Shutdown {
        reply: SyncSender<Result<FlushStats, StorageError>>,
    },
}

enum DbTarget {
    File(PathBuf),
    InMemory,
}

/// Configuration for launching a dedicated [`StorageHandle`] actor.
#[derive(Debug, Clone, Copy)]
pub struct StorageActorConfig {
    /// Async WAL write batching interval (defaults to mandatory `500 ms`).
    pub write_batch_interval: Duration,
    /// Maximum write ops buffered before flushing ahead of timer expiry.
    pub max_batch_ops: usize,
}

impl Default for StorageActorConfig {
    fn default() -> Self {
        Self {
            write_batch_interval: Duration::from_millis(ASYNC_WRITE_BATCH_MS),
            max_batch_ops: MAX_WRITE_BATCH_OPS,
        }
    }
}

/// Handle to the single-threaded dedicated `SQLite` WAL storage actor.
///
/// Dropping `StorageHandle` flushes all pending batched writes, checkpoints WAL cleanly,
/// closes the `SQLite` connection on the owning actor thread, and joins the worker thread.
pub struct StorageHandle {
    tx: Option<SyncSender<ActorMessage>>,
    worker: Option<JoinHandle<()>>,
    initial_pragmas: PragmaAuditReport,
}

impl std::fmt::Debug for StorageHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StorageHandle")
            .field("active", &self.tx.is_some())
            .field("initial_pragmas", &self.initial_pragmas)
            .finish_non_exhaustive()
    }
}

impl StorageHandle {
    /// Schedules a download history snapshot on the storage actor without waiting for `SQLite`.
    pub fn request_downloads(
        &self,
        limit: usize,
        done: impl FnOnce(Result<Vec<DownloadRecord>, StorageError>) + Send + 'static,
    ) -> Result<(), StorageError> {
        self.sender()?
            .try_send(ActorMessage::ReadDownloads {
                limit,
                done: Box::new(done),
            })
            .map_err(|err| {
                StorageError::Io(format!("could not queue download history read: {err}"))
            })
    }

    /// Tries to queue an atomic write batch without waiting for the storage actor.
    pub fn try_enqueue_write_batch(&self, ops: Vec<StorageWriteOp>) -> Result<(), StorageError> {
        if ops.is_empty() {
            return Ok(());
        }
        self.sender()?
            .try_send(ActorMessage::WriteBatch(ops))
            .map_err(|err| StorageError::Io(format!("could not queue storage writes: {err}")))
    }
    /// Opens (or creates) a unified file-backed `SQLite` WAL database at `path` using the
    /// mandatory `500 ms` write-batching cadence and verified PRAGMAs.
    pub fn open_file(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        Self::open_file_with_config(path, StorageActorConfig::default())
    }

    /// Opens a file-backed `SQLite` WAL database with custom batching config (useful in tests).
    pub fn open_file_with_config(
        path: impl AsRef<Path>,
        config: StorageActorConfig,
    ) -> Result<Self, StorageError> {
        let path_buf = path.as_ref().to_path_buf();
        if let Some(parent) = path_buf.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|err| StorageError::Io(format!("create db parent dir failed: {err}")))?;
        }
        Self::spawn(DbTarget::File(path_buf), config)
    }

    /// Opens an in-memory `SQLite` database on the dedicated storage actor thread for fast tests.
    pub fn open_in_memory() -> Result<Self, StorageError> {
        Self::spawn(DbTarget::InMemory, StorageActorConfig::default())
    }

    fn spawn(target: DbTarget, config: StorageActorConfig) -> Result<Self, StorageError> {
        let (tx, rx) = mpsc::sync_channel::<ActorMessage>(STORAGE_CHANNEL_CAPACITY);
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<PragmaAuditReport, StorageError>>(1);

        let worker = thread::Builder::new()
            .name("petal-storage-actor".to_owned())
            .spawn(move || {
                run_actor_loop(&target, config, &rx, &init_tx);
            })
            .map_err(|err| StorageError::Io(format!("failed spawning storage actor: {err}")))?;

        let initial_pragmas = init_rx.recv().map_err(|err| {
            StorageError::Io(format!("storage actor failed during init: {err}"))
        })??;

        Ok(Self {
            tx: Some(tx),
            worker: Some(worker),
            initial_pragmas,
        })
    }

    /// Returns the PRAGMA audit report captured immediately when the actor opened `SQLite`.
    pub const fn initial_pragma_audit(&self) -> &PragmaAuditReport {
        &self.initial_pragmas
    }

    /// Enqueues a single write operation onto the bounded channel for 500 ms batched commit.
    pub fn enqueue_write(&self, op: StorageWriteOp) -> Result<(), StorageError> {
        self.sender()?
            .send(ActorMessage::Write(op))
            .map_err(|err| StorageError::Io(format!("storage actor disconnected: {err}")))
    }

    /// Enqueues a bulk vector of write operations atomically for batched commit.
    pub fn enqueue_write_batch(&self, ops: Vec<StorageWriteOp>) -> Result<(), StorageError> {
        if ops.is_empty() {
            return Ok(());
        }
        self.sender()?
            .send(ActorMessage::WriteBatch(ops))
            .map_err(|err| StorageError::Io(format!("storage actor disconnected: {err}")))
    }

    /// Forces immediate WAL commit of all queued writes (and optionally drains `omnibox_fts`).
    pub fn flush(&self, sync_fts: bool) -> Result<FlushStats, StorageError> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.sender()?
            .send(ActorMessage::Flush {
                sync_fts,
                reply: reply_tx,
            })
            .map_err(|err| StorageError::Io(format!("storage actor disconnected: {err}")))?;
        reply_rx
            .recv()
            .map_err(|err| StorageError::Io(format!("storage flush reply failed: {err}")))?
    }

    /// Runs one bounded incremental `omnibox_fts` maintenance step (intended for idle ticks).
    pub fn idle_fts_tick(&self, max_items: usize) -> Result<usize, StorageError> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.sender()?
            .send(ActorMessage::IdleFtsTick {
                max_items,
                reply: reply_tx,
            })
            .map_err(|err| StorageError::Io(format!("storage actor disconnected: {err}")))?;
        reply_rx
            .recv()
            .map_err(|err| StorageError::Io(format!("storage idle_fts_tick reply failed: {err}")))?
    }

    /// Queries live `SQLite` PRAGMA settings directly from the actor's connection.
    pub fn audit_pragmas(&self) -> Result<PragmaAuditReport, StorageError> {
        match self.read(StorageReadOp::AuditPragmas)? {
            StorageReadResult::Pragmas(report) => Ok(report),
            _ => Err(StorageError::Io("unexpected pragma audit reply".to_owned())),
        }
    }

    /// Returns all persisted bookmarks ordered by creation time.
    pub fn list_bookmarks(&self) -> Result<Vec<BookmarkRecord>, StorageError> {
        match self.read(StorageReadOp::ListBookmarks)? {
            StorageReadResult::Bookmarks(list) => Ok(list),
            _ => Err(StorageError::Io("unexpected bookmarks reply".to_owned())),
        }
    }

    /// Returns recent history records ordered newest first.
    pub fn recent_history(&self, limit: usize) -> Result<Vec<HistoryRecord>, StorageError> {
        match self.read(StorageReadOp::RecentHistory { limit })? {
            StorageReadResult::History(list) => Ok(list),
            _ => Err(StorageError::Io("unexpected history reply".to_owned())),
        }
    }

    /// Returns up to `limit` history rows (with visit counts), newest first.
    pub fn history_snapshot(&self, limit: usize) -> Result<Vec<HistoryRow>, StorageError> {
        match self.read(StorageReadOp::HistorySnapshot { limit })? {
            StorageReadResult::HistoryRows(list) => Ok(list),
            _ => Err(StorageError::Io(
                "unexpected history snapshot reply".to_owned(),
            )),
        }
    }

    /// Searches persisted history records matching all whitespace-separated terms in URL or title,
    /// ordered newest first.
    pub fn search_history(
        &self,
        query: impl Into<String>,
        limit: usize,
    ) -> Result<Vec<HistoryRecord>, StorageError> {
        match self.read(StorageReadOp::SearchHistory {
            query: query.into(),
            limit,
        })? {
            StorageReadResult::History(list) => Ok(list),
            _ => Err(StorageError::Io(
                "unexpected history search reply".to_owned(),
            )),
        }
    }

    /// Returns visited sites matching `query`, prioritizing host-prefix matches and visit count.
    pub fn suggest_sites(
        &self,
        query: impl Into<String>,
        limit: usize,
    ) -> Result<Vec<HistoryRecord>, StorageError> {
        match self.read(StorageReadOp::SuggestSites {
            query: query.into(),
            limit,
        })? {
            StorageReadResult::History(list) => Ok(list),
            _ => Err(StorageError::Io("unexpected site suggest reply".to_owned())),
        }
    }

    /// Returns past search queries matching `query`, prioritizing prefix matches and frequency.
    pub fn suggest_searches(
        &self,
        query: impl Into<String>,
        limit: usize,
    ) -> Result<Vec<SearchQueryRecord>, StorageError> {
        match self.read(StorageReadOp::SuggestSearches {
            query: query.into(),
            limit,
        })? {
            StorageReadResult::SearchQueries(list) => Ok(list),
            _ => Err(StorageError::Io(
                "unexpected search suggest reply".to_owned(),
            )),
        }
    }

    /// Returns recent download records ordered newest first.
    pub fn list_downloads(&self, limit: usize) -> Result<Vec<DownloadRecord>, StorageError> {
        match self.read(StorageReadOp::ListDownloads { limit })? {
            StorageReadResult::Downloads(list) => Ok(list),
            _ => Err(StorageError::Io("unexpected downloads reply".to_owned())),
        }
    }

    /// Returns all saved/imported password records ordered newest first.
    pub fn list_passwords(&self) -> Result<Vec<PasswordRecord>, StorageError> {
        match self.read(StorageReadOp::ListPasswords)? {
            StorageReadResult::Passwords(list) => Ok(list),
            _ => Err(StorageError::Io("unexpected passwords reply".to_owned())),
        }
    }

    /// Returns persisted `16x16` `RGBA8` favicons ordered most recently updated first.
    pub fn list_favicons(&self, limit: usize) -> Result<Vec<FaviconRecord>, StorageError> {
        match self.read(StorageReadOp::ListFavicons { limit })? {
            StorageReadResult::Favicons(list) => Ok(list),
            _ => Err(StorageError::Io("unexpected favicons reply".to_owned())),
        }
    }

    /// Imports password records atomically and flushes them to WAL storage.
    pub fn import_passwords(&self, records: Vec<PasswordRecord>) -> Result<usize, StorageError> {
        let count = records.len();
        let ops = records
            .into_iter()
            .map(StorageWriteOp::UpsertPassword)
            .collect();
        self.enqueue_write_batch(ops)?;
        let _ = self.flush(false)?;
        Ok(count)
    }

    /// Executes an offline FTS5 prefix search across `omnibox_fts` (URL, title, bookmark tags).
    pub fn search_omnibox(
        &self,
        query: impl Into<String>,
        limit: usize,
    ) -> Result<Vec<OmniboxMatch>, StorageError> {
        match self.read(StorageReadOp::SearchOmnibox {
            query: query.into(),
            limit,
        })? {
            StorageReadResult::Omnibox(results) => Ok(results),
            _ => Err(StorageError::Io("unexpected omnibox reply".to_owned())),
        }
    }

    /// Returns how many rows remain queued in `omnibox_fts_pending` awaiting idle ticks.
    pub fn pending_fts_count(&self) -> Result<usize, StorageError> {
        match self.read(StorageReadOp::PendingFtsCount)? {
            StorageReadResult::Count(count) => Ok(count),
            _ => Err(StorageError::Io("unexpected count reply".to_owned())),
        }
    }

    /// Loads a serialized local session payload by slot key.
    pub fn load_session(
        &self,
        slot_key: impl Into<String>,
    ) -> Result<Option<String>, StorageError> {
        match self.read(StorageReadOp::LoadSession {
            slot_key: slot_key.into(),
        })? {
            StorageReadResult::OptionalString(val) => Ok(val),
            _ => Err(StorageError::Io("unexpected session reply".to_owned())),
        }
    }

    /// Reads a metadata value by key.
    pub fn get_metadata(&self, key: impl Into<String>) -> Result<Option<String>, StorageError> {
        match self.read(StorageReadOp::GetMetadata { key: key.into() })? {
            StorageReadResult::OptionalString(val) => Ok(val),
            _ => Err(StorageError::Io("unexpected metadata reply".to_owned())),
        }
    }

    /// Exports all bookmarks to local Netscape HTML (zero cloud sync).
    pub fn export_bookmarks_html(&self) -> Result<String, StorageError> {
        match self.read(StorageReadOp::ExportBookmarksHtml)? {
            StorageReadResult::Text(html) => Ok(html),
            _ => Err(StorageError::Io("unexpected HTML export reply".to_owned())),
        }
    }

    /// Exports all bookmarks to local JSON (zero cloud sync).
    pub fn export_bookmarks_json(&self) -> Result<String, StorageError> {
        match self.read(StorageReadOp::ExportBookmarksJson)? {
            StorageReadResult::Text(json) => Ok(json),
            _ => Err(StorageError::Io("unexpected JSON export reply".to_owned())),
        }
    }

    /// Imports bookmarks from a local JSON export string and flushes them to WAL storage.
    pub fn import_bookmarks_json(&self, json: &str) -> Result<usize, StorageError> {
        let records = import_bookmarks_json(json)?;
        let count = records.len();
        let ops = records
            .into_iter()
            .map(|record| StorageWriteOp::UpsertBookmark {
                tags: record.folder.clone(),
                record,
            })
            .collect();
        self.enqueue_write_batch(ops)?;
        let _ = self.flush(true)?;
        Ok(count)
    }

    /// Cleanly flushes pending writes, checkpoints WAL, closes `SQLite`, and joins the actor thread.
    pub fn shutdown(mut self) -> Result<FlushStats, StorageError> {
        self.shutdown_inner()
    }

    fn shutdown_inner(&mut self) -> Result<FlushStats, StorageError> {
        let mut stats = FlushStats::default();
        if let Some(tx) = self.tx.take() {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            if tx.send(ActorMessage::Shutdown { reply: reply_tx }).is_ok()
                && let Ok(res) = reply_rx.recv()
            {
                stats = res?;
            }
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        Ok(stats)
    }

    fn sender(&self) -> Result<&SyncSender<ActorMessage>, StorageError> {
        self.tx
            .as_ref()
            .ok_or_else(|| StorageError::Io("storage actor already shut down".to_owned()))
    }

    /// Flush pending writes and release idle cache pages on the `SQLite` owner thread.
    pub fn trim_idle(&self) -> Result<(), StorageError> {
        self.read(StorageReadOp::TrimIdle).map(|_| ())
    }

    fn read(&self, op: StorageReadOp) -> Result<StorageReadResult, StorageError> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.sender()?
            .send(ActorMessage::Read {
                op,
                reply: reply_tx,
            })
            .map_err(|err| StorageError::Io(format!("storage actor disconnected: {err}")))?;
        reply_rx
            .recv()
            .map_err(|err| StorageError::Io(format!("storage read reply failed: {err}")))?
    }
}

impl Drop for StorageHandle {
    fn drop(&mut self) {
        let _ = self.shutdown_inner();
    }
}

impl StorageBackend for StorageHandle {
    fn upsert_bookmark(&mut self, record: BookmarkRecord) -> Result<(), StorageError> {
        let tags = record.folder.clone();
        self.enqueue_write(StorageWriteOp::UpsertBookmark { record, tags })
    }

    fn list_bookmarks(&self) -> Result<Vec<BookmarkRecord>, StorageError> {
        Self::list_bookmarks(self)
    }

    fn record_visit(&mut self, record: HistoryRecord) -> Result<(), StorageError> {
        self.enqueue_write(StorageWriteOp::RecordVisit(record))
    }

    fn flush_pending(&mut self) -> Result<usize, StorageError> {
        let stats = self.flush(true)?;
        Ok(stats.committed_ops)
    }
}

fn open_connection(target: &DbTarget) -> Result<(Connection, PragmaAuditReport), StorageError> {
    let (conn, expect_wal_on_disk) = match target {
        DbTarget::File(path) => {
            let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let conn = Connection::open_with_flags(path, flags)
                .map_err(|err| sqlite_startup_error("SQLite open failed", &err))?;
            (conn, true)
        }
        DbTarget::InMemory => {
            let conn = Connection::open_in_memory()
                .map_err(|err| StorageError::Io(format!("SQLite in-memory open failed: {err}")))?;
            (conn, false)
        }
    };

    let pragmas = apply_and_verify_pragmas(&conn, expect_wal_on_disk)?;
    initialize_schema(&conn)?;
    Ok((conn, pragmas))
}

fn drain_all_fts(conn: &mut Connection) -> Result<usize, StorageError> {
    let mut total = 0_usize;
    loop {
        let applied = maintain_omnibox_fts_incremental(conn, 2048)?;
        total += applied;
        if applied == 0 {
            break;
        }
    }
    Ok(total)
}

fn next_actor_message(
    rx: &mpsc::Receiver<ActorMessage>,
    conn: &mut Connection,
    pending_writes: &mut Vec<StorageWriteOp>,
    batch_deadline: &mut Option<Instant>,
    max_retained_capacity: usize,
) -> Option<ActorMessage> {
    loop {
        let Some(deadline) = *batch_deadline else {
            return rx.recv().ok();
        };
        let now = Instant::now();
        if now >= deadline {
            let _ = commit_write_batch(conn, pending_writes, max_retained_capacity);
            *batch_deadline = None;
            continue;
        }
        match rx.recv_timeout(deadline.saturating_duration_since(now)) {
            Ok(msg) => return Some(msg),
            Err(RecvTimeoutError::Timeout) => {
                let _ = commit_write_batch(conn, pending_writes, max_retained_capacity);
                *batch_deadline = None;
            }
            Err(RecvTimeoutError::Disconnected) => return None,
        }
    }
}

fn run_actor_loop(
    target: &DbTarget,
    config: StorageActorConfig,
    rx: &mpsc::Receiver<ActorMessage>,
    init_tx: &SyncSender<Result<PragmaAuditReport, StorageError>>,
) {
    // Bind SQLite connection and all actor buffers strictly to this single OS thread.
    let affinity = ThreadAffinityGuard::current();
    let (mut conn, pragmas) = match open_connection(target) {
        Ok(pair) => pair,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return;
        }
    };
    let _ = init_tx.send(Ok(pragmas));

    let max_retained_capacity = config.max_batch_ops.max(1);
    let mut pending_writes: Vec<StorageWriteOp> = Vec::with_capacity(max_retained_capacity);
    let mut batch_deadline: Option<Instant> = None;

    while let Some(msg) = next_actor_message(
        rx,
        &mut conn,
        &mut pending_writes,
        &mut batch_deadline,
        max_retained_capacity,
    ) {
        affinity.assert_same_thread();

        match msg {
            ActorMessage::Write(op) => {
                if batch_deadline.is_none() {
                    batch_deadline = Some(Instant::now() + config.write_batch_interval);
                }
                pending_writes.push(op);
                if pending_writes.len() >= config.max_batch_ops {
                    let _ =
                        commit_write_batch(&mut conn, &mut pending_writes, max_retained_capacity);
                    batch_deadline = None;
                }
            }
            ActorMessage::WriteBatch(ops) => {
                if batch_deadline.is_none() {
                    batch_deadline = Some(Instant::now() + config.write_batch_interval);
                }
                pending_writes.extend(ops);
                if pending_writes.len() >= config.max_batch_ops {
                    let _ =
                        commit_write_batch(&mut conn, &mut pending_writes, max_retained_capacity);
                    batch_deadline = None;
                }
            }
            ActorMessage::Flush { sync_fts, reply } => {
                let res = commit_write_batch(&mut conn, &mut pending_writes, max_retained_capacity)
                    .and_then(|committed| {
                        batch_deadline = None;
                        let indexed = if sync_fts {
                            drain_all_fts(&mut conn)?
                        } else {
                            0
                        };
                        Ok(FlushStats {
                            committed_ops: committed,
                            fts_rows_indexed: indexed,
                        })
                    });
                let _ = reply.send(res);
            }
            ActorMessage::IdleFtsTick { max_items, reply } => {
                let _ = reply.send(maintain_omnibox_fts_incremental(&mut conn, max_items));
            }
            ActorMessage::Read { op, reply } => {
                let res = commit_write_batch(&mut conn, &mut pending_writes, max_retained_capacity)
                    .and_then(|_| {
                        batch_deadline = None;
                        handle_read(&conn, op)
                    });
                let _ = reply.send(res);
            }
            ActorMessage::Shutdown { reply } => {
                let res = commit_write_batch(&mut conn, &mut pending_writes, max_retained_capacity)
                    .and_then(|committed| {
                        let indexed = drain_all_fts(&mut conn)?;
                        let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
                        Ok(FlushStats {
                            committed_ops: committed,
                            fts_rows_indexed: indexed,
                        })
                    });
                let _ = reply.send(res);
                return;
            }
            ActorMessage::ReadDownloads { limit, done } => {
                let result =
                    commit_write_batch(&mut conn, &mut pending_writes, max_retained_capacity)
                        .and_then(|_| {
                            batch_deadline = None;
                            query_recent_downloads(&conn, limit)
                        });
                done(result);
            }
        }
    }

    let _ = commit_write_batch(&mut conn, &mut pending_writes, max_retained_capacity);
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
}

fn commit_write_batch(
    conn: &mut Connection,
    pending: &mut Vec<StorageWriteOp>,
    max_retained_capacity: usize,
) -> Result<usize, StorageError> {
    if pending.is_empty() {
        return Ok(0);
    }

    let count = pending.len();
    let tx = conn
        .transaction()
        .map_err(|err| StorageError::Io(format!("WAL batch begin transaction failed: {err}")))?;

    let mut apply_err: Option<StorageError> = None;
    for op in pending.drain(..) {
        if let Err(err) = apply_write_op(&tx, op) {
            apply_err = Some(err);
            break;
        }
    }

    // Reclaim oversized buffers from bulk imports while preserving the steady-state
    // `max_retained_capacity` working buffer across 500 ms WAL commits.
    if pending.capacity() > max_retained_capacity {
        pending.shrink_to(max_retained_capacity);
    }

    if let Some(err) = apply_err {
        return Err(err);
    }

    tx.commit()
        .map_err(|err| StorageError::Io(format!("WAL batch commit failed: {err}")))?;
    Ok(count)
}

fn queue_fts_pending(
    tx: &rusqlite::Transaction<'_>,
    source_kind: &str,
    source_id: i64,
    url: &str,
    title: &str,
    tags: &str,
    deleted: i64,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO omnibox_fts_pending (source_kind, source_id, url, title, tags, deleted)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6);",
        params![source_kind, source_id, url, title, tags, deleted],
    )
    .map_err(|err| StorageError::Io(format!("queue {source_kind} FTS failed: {err}")))?;
    Ok(())
}

fn apply_write_op(tx: &rusqlite::Transaction<'_>, op: StorageWriteOp) -> Result<(), StorageError> {
    match op {
        StorageWriteOp::UpsertBookmark { record, tags } => {
            tx.execute(
                "INSERT INTO bookmarks (title, url, folder, tags, created_at_secs)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(url) DO UPDATE SET
                    title = excluded.title,
                    folder = excluded.folder,
                    tags = excluded.tags;",
                params![
                    record.title,
                    record.url,
                    record.folder,
                    tags,
                    record.created_at_secs
                ],
            )
            .map_err(|err| StorageError::Io(format!("upsert bookmark failed: {err}")))?;
            let row_id: i64 = tx
                .query_row(
                    "SELECT id FROM bookmarks WHERE url = ?1;",
                    params![record.url],
                    |row| row.get(0),
                )
                .map_err(|err| StorageError::Io(format!("select bookmark id failed: {err}")))?;
            queue_fts_pending(tx, "bookmark", row_id, &record.url, &record.title, &tags, 0)?;
        }
        StorageWriteOp::DeleteBookmark { url } => {
            let maybe_id: Option<i64> = tx
                .query_row(
                    "SELECT id FROM bookmarks WHERE url = ?1;",
                    params![url],
                    |row| row.get(0),
                )
                .ok();
            if let Some(row_id) = maybe_id {
                tx.execute("DELETE FROM bookmarks WHERE id = ?1;", params![row_id])
                    .map_err(|err| StorageError::Io(format!("delete bookmark failed: {err}")))?;
                queue_fts_pending(tx, "bookmark", row_id, &url, "", "", 1)?;
            }
        }
        StorageWriteOp::RecordVisit(record) => {
            tx.execute(
                "INSERT INTO history (url, title, visit_count, visited_at_secs)
                 VALUES (?1, ?2, 1, ?3)
                 ON CONFLICT(url) DO UPDATE SET
                    title = excluded.title,
                    visit_count = history.visit_count + 1,
                    visited_at_secs = excluded.visited_at_secs;",
                params![record.url, record.title, record.visited_at_secs],
            )
            .map_err(|err| StorageError::Io(format!("record history visit failed: {err}")))?;
            let row_id: i64 = tx
                .query_row(
                    "SELECT id FROM history WHERE url = ?1;",
                    params![record.url],
                    |row| row.get(0),
                )
                .map_err(|err| StorageError::Io(format!("select history id failed: {err}")))?;
            queue_fts_pending(tx, "history", row_id, &record.url, &record.title, "", 0)?;
        }
        StorageWriteOp::DeleteHistoryUrl { url } => delete_history_url(tx, &url)?,
        StorageWriteOp::ClearHistory => clear_history(tx)?,
        StorageWriteOp::DeleteHistoryUrls { urls } => {
            for url in &urls {
                delete_history_url(tx, url)?;
            }
        }
        StorageWriteOp::DeleteHistoryRange {
            start_secs,
            end_secs,
        } => delete_history_range(tx, start_secs, end_secs)?,
        StorageWriteOp::DeleteHistoryHost { host } => delete_history_host(tx, &host)?,
        StorageWriteOp::RestoreHistory(rows) => restore_history(tx, &rows)?,
        StorageWriteOp::RecordSearchQuery {
            query,
            searched_at_secs,
        } => record_search_query(tx, &query, searched_at_secs)?,
        StorageWriteOp::SaveSession {
            slot_key,
            payload_json,
            updated_at_secs,
        } => save_session(tx, &slot_key, &payload_json, updated_at_secs)?,
        StorageWriteOp::SetMetadata { key, value } => set_metadata(tx, &key, &value)?,
        StorageWriteOp::UpsertDownload(record) => upsert_download(tx, &record)?,
        StorageWriteOp::DeleteDownloads(paths) => delete_downloads(tx, &paths)?,
        StorageWriteOp::UpsertPassword(record) => upsert_password(tx, &record)?,
        StorageWriteOp::DeletePassword { id } => delete_password_by_id(tx, id)?,
        StorageWriteOp::ClearPasswords => clear_all_passwords(tx)?,
        StorageWriteOp::UpsertFavicon {
            url,
            host,
            rgba_16x16,
            updated_at_secs,
        } => upsert_favicon(tx, &url, &host, &rgba_16x16, updated_at_secs)?,
    }
    Ok(())
}

fn save_session(
    tx: &rusqlite::Transaction<'_>,
    slot_key: &str,
    payload_json: &str,
    updated_at_secs: i64,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO sessions (slot_key, payload_json, updated_at_secs)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(slot_key) DO UPDATE SET
            payload_json = excluded.payload_json,
            updated_at_secs = excluded.updated_at_secs;",
        params![slot_key, payload_json, updated_at_secs],
    )
    .map_err(|err| StorageError::Io(format!("save session failed: {err}")))?;
    Ok(())
}

fn set_metadata(
    tx: &rusqlite::Transaction<'_>,
    key: &str,
    value: &str,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO metadata (key, value)
         VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value;",
        params![key, value],
    )
    .map_err(|err| StorageError::Io(format!("set metadata failed: {err}")))?;
    Ok(())
}

fn upsert_favicon(
    tx: &rusqlite::Transaction<'_>,
    url: &str,
    host: &str,
    rgba_16x16: &[u8; 1024],
    updated_at_secs: i64,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO favicons (url, host, rgba_16x16, updated_at_secs)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(url) DO UPDATE SET
            host = excluded.host,
            rgba_16x16 = excluded.rgba_16x16,
            updated_at_secs = excluded.updated_at_secs;",
        params![url, host, rgba_16x16.as_slice(), updated_at_secs],
    )
    .map_err(|err| StorageError::Io(format!("upsert favicon failed: {err}")))?;
    Ok(())
}

fn delete_password_by_id(tx: &rusqlite::Transaction<'_>, id: i64) -> Result<(), StorageError> {
    tx.execute("DELETE FROM passwords WHERE id = ?1;", params![id])
        .map_err(|err| StorageError::Io(format!("delete password failed: {err}")))?;
    Ok(())
}

fn clear_all_passwords(tx: &rusqlite::Transaction<'_>) -> Result<(), StorageError> {
    tx.execute("DELETE FROM passwords;", [])
        .map_err(|err| StorageError::Io(format!("clear passwords failed: {err}")))?;
    Ok(())
}

fn delete_history_url(tx: &rusqlite::Transaction<'_>, url: &str) -> Result<(), StorageError> {
    let maybe_id: Option<i64> = tx
        .query_row(
            "SELECT id FROM history WHERE url = ?1;",
            params![url],
            |row| row.get(0),
        )
        .ok();
    if let Some(row_id) = maybe_id {
        tx.execute("DELETE FROM history WHERE id = ?1;", params![row_id])
            .map_err(|err| StorageError::Io(format!("delete history failed: {err}")))?;
        queue_fts_pending(tx, "history", row_id, url, "", "", 1)?;
    }
    Ok(())
}

fn delete_history_ids(
    tx: &rusqlite::Transaction<'_>,
    doomed: &[(i64, String)],
) -> Result<(), StorageError> {
    for (row_id, url) in doomed {
        tx.execute("DELETE FROM history WHERE id = ?1;", params![row_id])
            .map_err(|err| StorageError::Io(format!("delete history failed: {err}")))?;
        queue_fts_pending(tx, "history", *row_id, url, "", "", 1)?;
    }
    Ok(())
}

fn select_history_ids(
    tx: &rusqlite::Transaction<'_>,
    sql: &str,
    args: &[&dyn rusqlite::ToSql],
) -> Result<Vec<(i64, String)>, StorageError> {
    let mut stmt = tx
        .prepare(sql)
        .map_err(|err| StorageError::Io(format!("history select prepare failed: {err}")))?;
    let rows = stmt
        .query_map(args, |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(|err| StorageError::Io(format!("history select failed: {err}")))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|err| StorageError::Io(format!("history select row failed: {err}")))
}

fn delete_history_range(
    tx: &rusqlite::Transaction<'_>,
    start_secs: i64,
    end_secs: i64,
) -> Result<(), StorageError> {
    let doomed = select_history_ids(
        tx,
        "SELECT id, url FROM history WHERE visited_at_secs >= ?1 AND visited_at_secs <= ?2;",
        &[&start_secs, &end_secs],
    )?;
    delete_history_ids(tx, &doomed)
}

fn delete_history_host(tx: &rusqlite::Transaction<'_>, host: &str) -> Result<(), StorageError> {
    let doomed: Vec<(i64, String)> = select_history_ids(tx, "SELECT id, url FROM history;", &[])?
        .into_iter()
        .filter(|(_, url)| petal_core::site_key_from_url(url) == host)
        .collect();
    delete_history_ids(tx, &doomed)
}

fn restore_history(
    tx: &rusqlite::Transaction<'_>,
    rows: &[HistoryRow],
) -> Result<(), StorageError> {
    for row in rows {
        tx.execute(
            "INSERT INTO history (url, title, visit_count, visited_at_secs)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(url) DO UPDATE SET
                title = excluded.title,
                visit_count = excluded.visit_count,
                visited_at_secs = excluded.visited_at_secs;",
            params![row.url, row.title, row.visit_count, row.visited_at_secs],
        )
        .map_err(|err| StorageError::Io(format!("restore history failed: {err}")))?;
        let row_id: i64 = tx
            .query_row(
                "SELECT id FROM history WHERE url = ?1;",
                params![row.url],
                |r| r.get(0),
            )
            .map_err(|err| StorageError::Io(format!("select history id failed: {err}")))?;
        queue_fts_pending(tx, "history", row_id, &row.url, &row.title, "", 0)?;
    }
    Ok(())
}

fn history_snapshot(conn: &Connection, limit: usize) -> Result<Vec<HistoryRow>, StorageError> {
    let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(20_000);
    let mut stmt = conn
        .prepare_cached(
            "SELECT url, title, visit_count, visited_at_secs
             FROM history
             ORDER BY visited_at_secs DESC, id DESC
             LIMIT ?1;",
        )
        .map_err(|err| StorageError::Io(format!("history snapshot prepare failed: {err}")))?;
    let rows = stmt
        .query_map(params![limit_i64], |row| {
            Ok(HistoryRow {
                url: row.get(0)?,
                title: row.get(1)?,
                visit_count: row.get(2)?,
                visited_at_secs: row.get(3)?,
            })
        })
        .map_err(|err| StorageError::Io(format!("history snapshot query failed: {err}")))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|err| StorageError::Io(format!("history snapshot row failed: {err}")))
}

fn clear_history(tx: &rusqlite::Transaction<'_>) -> Result<(), StorageError> {
    tx.execute("DELETE FROM history;", [])
        .map_err(|err| StorageError::Io(format!("clear history failed: {err}")))?;
    tx.execute("DELETE FROM search_history;", [])
        .map_err(|err| StorageError::Io(format!("clear search history failed: {err}")))?;
    tx.execute(
        "DELETE FROM omnibox_fts_pending WHERE source_kind = 'history';",
        [],
    )
    .map_err(|err| StorageError::Io(format!("clear history FTS pending failed: {err}")))?;
    tx.execute("DELETE FROM omnibox_fts WHERE source_kind = 'history';", [])
        .map_err(|err| StorageError::Io(format!("clear history FTS failed: {err}")))?;
    Ok(())
}

fn record_search_query(
    tx: &rusqlite::Transaction<'_>,
    query: &str,
    searched_at_secs: i64,
) -> Result<(), StorageError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO search_history (query, use_count, searched_at_secs)
         VALUES (?1, 1, ?2)
         ON CONFLICT(query) DO UPDATE SET
            use_count = search_history.use_count + 1,
            searched_at_secs = excluded.searched_at_secs;",
        params![trimmed, searched_at_secs],
    )
    .map_err(|err| StorageError::Io(format!("record search query failed: {err}")))?;
    Ok(())
}

fn upsert_download(
    tx: &rusqlite::Transaction<'_>,
    record: &DownloadRecord,
) -> Result<(), StorageError> {
    let bytes_received = i64::try_from(record.bytes_received).unwrap_or(i64::MAX);
    let total_bytes = record
        .total_bytes
        .map(|total| i64::try_from(total).unwrap_or(i64::MAX));
    tx.execute(
        "INSERT INTO downloads (
            url, filename, target_path, mime_type,
            bytes_received, total_bytes, state,
            started_at_secs, completed_at_secs
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(target_path) DO UPDATE SET
            url = excluded.url,
            filename = excluded.filename,
            mime_type = excluded.mime_type,
            bytes_received = excluded.bytes_received,
            total_bytes = excluded.total_bytes,
            state = excluded.state,
            completed_at_secs = excluded.completed_at_secs;",
        params![
            record.url,
            record.filename,
            record.target_path,
            record.mime_type,
            bytes_received,
            total_bytes,
            record.state,
            record.started_at_secs,
            record.completed_at_secs,
        ],
    )
    .map_err(|err| StorageError::Io(format!("upsert download failed: {err}")))?;
    Ok(())
}

fn delete_downloads(tx: &rusqlite::Transaction<'_>, paths: &[String]) -> Result<(), StorageError> {
    let mut stmt = tx
        .prepare_cached("DELETE FROM downloads WHERE target_path = ?1")
        .map_err(|err| StorageError::Io(format!("prepare download removal: {err}")))?;
    for path in paths {
        stmt.execute([path])
            .map_err(|err| StorageError::Io(format!("remove download: {err}")))?;
    }
    Ok(())
}

fn upsert_password(
    tx: &rusqlite::Transaction<'_>,
    record: &PasswordRecord,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO passwords (origin_url, username, password, source_browser, created_at_secs)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(origin_url, username) DO UPDATE SET
            password = excluded.password,
            source_browser = excluded.source_browser,
            created_at_secs = excluded.created_at_secs;",
        params![
            record.origin_url,
            record.username,
            record.password,
            record.source_browser,
            record.created_at_secs,
        ],
    )
    .map_err(|err| StorageError::Io(format!("upsert password failed: {err}")))?;
    Ok(())
}

fn handle_read(conn: &Connection, op: StorageReadOp) -> Result<StorageReadResult, StorageError> {
    match op {
        StorageReadOp::TrimIdle => {
            conn.flush_prepared_statement_cache();
            conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE); PRAGMA shrink_memory;")
                .map_err(|e| StorageError::Io(e.to_string()))?;
            Ok(StorageReadResult::Count(0))
        }
        StorageReadOp::AuditPragmas => Ok(StorageReadResult::Pragmas(query_pragma_audit(conn)?)),
        StorageReadOp::ListBookmarks => {
            let list = query_all_bookmarks(conn)?;
            Ok(StorageReadResult::Bookmarks(list))
        }
        StorageReadOp::RecentHistory { limit } => {
            Ok(StorageReadResult::History(query_history(conn, "", limit)?))
        }
        StorageReadOp::HistorySnapshot { limit } => Ok(StorageReadResult::HistoryRows(
            history_snapshot(conn, limit)?,
        )),
        StorageReadOp::SearchHistory { query, limit } => Ok(StorageReadResult::History(
            query_history(conn, &query, limit)?,
        )),
        StorageReadOp::SuggestSites { query, limit } => Ok(StorageReadResult::History(
            suggest_sites(conn, &query, limit)?,
        )),
        StorageReadOp::SuggestSearches { query, limit } => Ok(StorageReadResult::SearchQueries(
            suggest_searches(conn, &query, limit)?,
        )),
        StorageReadOp::ListDownloads { limit } => {
            let out = query_recent_downloads(conn, limit)?;
            Ok(StorageReadResult::Downloads(out))
        }
        StorageReadOp::ListPasswords => {
            let out = query_all_passwords(conn)?;
            Ok(StorageReadResult::Passwords(out))
        }
        StorageReadOp::ListFavicons { limit } => {
            let out = query_recent_favicons(conn, limit)?;
            Ok(StorageReadResult::Favicons(out))
        }
        StorageReadOp::SearchOmnibox { query, limit } => {
            let matches = query_omnibox_prefix(conn, &query, limit)?;
            Ok(StorageReadResult::Omnibox(matches))
        }
        StorageReadOp::LoadSession { slot_key } => {
            let val: Option<String> = conn
                .query_row(
                    "SELECT payload_json FROM sessions WHERE slot_key = ?1;",
                    params![slot_key],
                    |row| row.get(0),
                )
                .ok();
            Ok(StorageReadResult::OptionalString(val))
        }
        StorageReadOp::GetMetadata { key } => {
            let val: Option<String> = conn
                .query_row(
                    "SELECT value FROM metadata WHERE key = ?1;",
                    params![key],
                    |row| row.get(0),
                )
                .ok();
            Ok(StorageReadResult::OptionalString(val))
        }
        StorageReadOp::PendingFtsCount => {
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM omnibox_fts_pending;", [], |row| {
                    row.get(0)
                })
                .map_err(|err| StorageError::Io(format!("pending FTS count failed: {err}")))?;
            Ok(StorageReadResult::Count(
                usize::try_from(count).unwrap_or(0),
            ))
        }
        StorageReadOp::ExportBookmarksHtml => {
            let list = query_all_bookmarks(conn)?;
            Ok(StorageReadResult::Text(export_bookmarks_html(&list)))
        }
        StorageReadOp::ExportBookmarksJson => {
            let list = query_all_bookmarks(conn)?;
            Ok(StorageReadResult::Text(export_bookmarks_json(&list)))
        }
    }
}

fn escape_like_prefix(term: &str) -> String {
    let mut pattern = String::with_capacity(term.len() + 2);
    for ch in term.to_ascii_lowercase().chars() {
        if matches!(ch, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    pattern
}

fn suggest_sites(
    conn: &Connection,
    raw_query: &str,
    limit: usize,
) -> Result<Vec<HistoryRecord>, StorageError> {
    let trimmed = raw_query.trim();
    if trimmed.is_empty() {
        return query_history(conn, "", limit);
    }
    let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(10);
    let prefix = escape_like_prefix(trimmed);
    let contains = format!("%{prefix}");
    let mut stmt = conn
        .prepare_cached(
            "SELECT url, title, visited_at_secs
             FROM history
             WHERE lower(url) LIKE ?2 ESCAPE '\\'
                OR lower(title) LIKE ?2 ESCAPE '\\'
             ORDER BY
                (replace(replace(replace(lower(url), 'https://', ''), 'http://', ''), 'www.', '') LIKE ?1 ESCAPE '\\') DESC,
                (lower(title) LIKE ?1 ESCAPE '\\') DESC,
                visit_count DESC,
                length(url) ASC,
                visited_at_secs DESC
             LIMIT ?3;",
        )
        .map_err(|err| StorageError::Io(format!("suggest sites prepare failed: {err}")))?;
    collect_history_rows(&mut stmt, params![prefix, contains, limit_i64])
}

fn suggest_searches(
    conn: &Connection,
    raw_query: &str,
    limit: usize,
) -> Result<Vec<SearchQueryRecord>, StorageError> {
    let trimmed = raw_query.trim();
    let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(10);
    let prefix = escape_like_prefix(trimmed);
    let contains = format!("%{prefix}");
    let mut stmt = conn
        .prepare_cached(
            "SELECT query, use_count, searched_at_secs
             FROM search_history
             WHERE lower(query) LIKE ?2 ESCAPE '\\'
             ORDER BY
                (lower(query) LIKE ?1 ESCAPE '\\') DESC,
                use_count DESC,
                searched_at_secs DESC
             LIMIT ?3;",
        )
        .map_err(|err| StorageError::Io(format!("suggest searches prepare failed: {err}")))?;
    let rows = stmt
        .query_map(params![prefix, contains, limit_i64], |row| {
            let count: i64 = row.get(1)?;
            Ok(SearchQueryRecord {
                query: row.get(0)?,
                use_count: u64::try_from(count.max(0)).unwrap_or(1),
                searched_at_secs: row.get(2)?,
            })
        })
        .map_err(|err| StorageError::Io(format!("suggest searches query failed: {err}")))?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item.map_err(|err| StorageError::Io(format!("search query row decode: {err}")))?);
    }
    Ok(out)
}

fn escape_like_pattern(term: &str) -> String {
    let mut pattern = String::with_capacity(term.len() + 4);
    pattern.push('%');
    for ch in term.to_ascii_lowercase().chars() {
        if matches!(ch, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    pattern
}

fn collect_history_rows(
    stmt: &mut rusqlite::Statement<'_>,
    params: impl rusqlite::Params,
) -> Result<Vec<HistoryRecord>, StorageError> {
    let rows = stmt
        .query_map(params, |row| {
            Ok(HistoryRecord {
                url: row.get(0)?,
                title: row.get(1)?,
                visited_at_secs: row.get(2)?,
            })
        })
        .map_err(|err| StorageError::Io(format!("history query failed: {err}")))?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item.map_err(|err| StorageError::Io(format!("history row decode: {err}")))?);
    }
    Ok(out)
}

fn query_history(
    conn: &Connection,
    raw_query: &str,
    limit: usize,
) -> Result<Vec<HistoryRecord>, StorageError> {
    let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(200);
    let terms: Vec<String> = raw_query
        .split_whitespace()
        .take(8)
        .map(escape_like_pattern)
        .collect();
    if terms.is_empty() {
        let mut stmt = conn
            .prepare_cached(
                "SELECT url, title, visited_at_secs
                 FROM history
                 ORDER BY visited_at_secs DESC, id DESC
                 LIMIT ?1;",
            )
            .map_err(|err| StorageError::Io(format!("recent history prepare failed: {err}")))?;
        return collect_history_rows(&mut stmt, params![limit_i64]);
    }

    let mut sql = String::from(
        "SELECT url, title, visited_at_secs
         FROM history
         WHERE ",
    );
    for idx in 0..terms.len() {
        if idx > 0 {
            sql.push_str(" AND ");
        }
        let param_idx = idx + 1;
        let _ = std::fmt::Write::write_fmt(
            &mut sql,
            format_args!(
                "(lower(url) LIKE ?{param_idx} ESCAPE '\\' OR lower(title) LIKE ?{param_idx} ESCAPE '\\')"
            ),
        );
    }
    let limit_param = terms.len() + 1;
    let _ = std::fmt::Write::write_fmt(
        &mut sql,
        format_args!(" ORDER BY visited_at_secs DESC, id DESC LIMIT ?{limit_param};"),
    );

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| StorageError::Io(format!("search history prepare failed: {err}")))?;
    let mut values: Vec<rusqlite::types::Value> = terms
        .into_iter()
        .map(rusqlite::types::Value::Text)
        .collect();
    values.push(rusqlite::types::Value::Integer(limit_i64));
    collect_history_rows(&mut stmt, rusqlite::params_from_iter(values))
}

fn query_recent_downloads(
    conn: &Connection,
    limit: usize,
) -> Result<Vec<DownloadRecord>, StorageError> {
    let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(200);
    let mut stmt = conn
        .prepare_cached(
            "SELECT id, url, filename, target_path, mime_type,
                    bytes_received, total_bytes, state,
                    started_at_secs, completed_at_secs
             FROM downloads
             ORDER BY started_at_secs DESC, id DESC
             LIMIT ?1;",
        )
        .map_err(|err| StorageError::Io(format!("list downloads prepare failed: {err}")))?;
    let rows = stmt
        .query_map(params![limit_i64], |row| {
            let bytes_received: i64 = row.get(5)?;
            let total_bytes: Option<i64> = row.get(6)?;
            Ok(DownloadRecord {
                id: row.get(0)?,
                url: row.get(1)?,
                filename: row.get(2)?,
                target_path: row.get(3)?,
                mime_type: row.get(4)?,
                bytes_received: u64::try_from(bytes_received.max(0)).unwrap_or(0),
                total_bytes: total_bytes
                    .and_then(|v| (v >= 0).then(|| u64::try_from(v).unwrap_or(0))),
                state: row.get(7)?,
                started_at_secs: row.get(8)?,
                completed_at_secs: row.get(9)?,
            })
        })
        .map_err(|err| StorageError::Io(format!("list downloads query failed: {err}")))?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item.map_err(|err| StorageError::Io(format!("download row decode: {err}")))?);
    }
    Ok(out)
}

fn query_all_passwords(conn: &Connection) -> Result<Vec<PasswordRecord>, StorageError> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT id, origin_url, username, password, source_browser, created_at_secs
             FROM passwords
             ORDER BY created_at_secs DESC, id DESC;",
        )
        .map_err(|err| StorageError::Io(format!("list passwords prepare failed: {err}")))?;
    let rows = stmt
        .query_map([], |row| {
            Ok(PasswordRecord {
                id: row.get(0)?,
                origin_url: row.get(1)?,
                username: row.get(2)?,
                password: row.get(3)?,
                source_browser: row.get(4)?,
                created_at_secs: row.get(5)?,
            })
        })
        .map_err(|err| StorageError::Io(format!("list passwords query failed: {err}")))?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item.map_err(|err| StorageError::Io(format!("password row decode: {err}")))?);
    }
    Ok(out)
}

fn query_all_bookmarks(conn: &Connection) -> Result<Vec<BookmarkRecord>, StorageError> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT id, title, url, folder, created_at_secs
             FROM bookmarks
             ORDER BY created_at_secs ASC, id ASC;",
        )
        .map_err(|err| StorageError::Io(format!("list bookmarks prepare failed: {err}")))?;
    let rows = stmt
        .query_map([], |row| {
            Ok(BookmarkRecord {
                id: row.get(0)?,
                title: row.get(1)?,
                url: row.get(2)?,
                folder: row.get(3)?,
                created_at_secs: row.get(4)?,
            })
        })
        .map_err(|err| StorageError::Io(format!("list bookmarks query failed: {err}")))?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item.map_err(|err| StorageError::Io(format!("bookmark row decode: {err}")))?);
    }
    Ok(out)
}

fn query_recent_favicons(
    conn: &Connection,
    limit: usize,
) -> Result<Vec<FaviconRecord>, StorageError> {
    let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(512);
    let mut stmt = conn
        .prepare_cached(
            "SELECT url, host, rgba_16x16, updated_at_secs
             FROM favicons
             ORDER BY updated_at_secs DESC
             LIMIT ?1;",
        )
        .map_err(|err| StorageError::Io(format!("list favicons prepare failed: {err}")))?;
    let rows = stmt
        .query_map(params![limit_i64], |row| {
            let url: String = row.get(0)?;
            let host: String = row.get(1)?;
            let blob: Vec<u8> = row.get(2)?;
            let updated_at_secs: i64 = row.get(3)?;
            Ok((url, host, blob, updated_at_secs))
        })
        .map_err(|err| StorageError::Io(format!("list favicons query failed: {err}")))?;
    let mut out = Vec::new();
    for item in rows {
        let (url, host, blob, updated_at_secs) =
            item.map_err(|err| StorageError::Io(format!("favicon row decode: {err}")))?;
        if let Ok(arr) = <[u8; 1024]>::try_from(blob.as_slice()) {
            out.push(FaviconRecord {
                url,
                host,
                rgba_16x16: Box::new(arr),
                updated_at_secs,
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_write_batch_retains_preallocated_buffer_capacity() {
        let dir = std::env::temp_dir().join(format!(
            "petal_storage_actor_cap_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        let db_path = dir.join("batch_cap.db");

        {
            let (mut conn, pragmas) =
                open_connection(&DbTarget::File(db_path)).expect("file WAL sqlite open");
            assert_eq!(pragmas.hard_heap_limit, 4_194_304);
            assert_eq!(pragmas.mmap_size, 0);

            let mut pending: Vec<StorageWriteOp> = Vec::with_capacity(MAX_WRITE_BATCH_OPS);
            let initial_cap = pending.capacity();
            assert!(initial_cap >= MAX_WRITE_BATCH_OPS);

            for i in 0..3u32 {
                pending.push(StorageWriteOp::SetMetadata {
                    key: format!("petal.test.key.{i}"),
                    value: format!("v{i}"),
                });
                let committed = commit_write_batch(&mut conn, &mut pending, MAX_WRITE_BATCH_OPS)
                    .expect("batch commit");
                assert_eq!(committed, 1);
                assert!(pending.is_empty());
                assert_eq!(
                    pending.capacity(),
                    initial_cap,
                    "WAL write batch buffer must retain its preallocated capacity across steady commits"
                );
            }

            // Simulate a large bulk WriteBatch spike (e.g., bookmark/history import) and verify
            // commit_write_batch shrinks the oversized backing buffer back down to MAX_WRITE_BATCH_OPS.
            let bulk_count = MAX_WRITE_BATCH_OPS * 16;
            pending.extend((0..bulk_count).map(|i| StorageWriteOp::SetMetadata {
                key: format!("petal.bulk.key.{i}"),
                value: format!("bulk-{i}"),
            }));
            let spike_cap = pending.capacity();
            assert!(spike_cap >= bulk_count);

            let committed_bulk = commit_write_batch(&mut conn, &mut pending, MAX_WRITE_BATCH_OPS)
                .expect("bulk batch commit");
            assert_eq!(committed_bulk, bulk_count);
            assert!(pending.is_empty());
            assert!(
                pending.capacity() <= MAX_WRITE_BATCH_OPS,
                "post-spike capacity {} must shrink back to <= {} to prevent Browser USS high-water-mark retention (was {})",
                pending.capacity(),
                MAX_WRITE_BATCH_OPS,
                spike_cap,
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn favicons_roundtrip_persists_across_reopen() {
        let dir = std::env::temp_dir().join(format!(
            "petal_storage_favicons_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_path = dir.join("favicons.db");
        let icon = Box::new([0xAB_u8; 1024]);

        {
            let store = StorageHandle::open_file(&db_path).expect("open store");
            store
                .enqueue_write(StorageWriteOp::UpsertFavicon {
                    url: "https://gemini.google.com/".to_owned(),
                    host: "gemini.google.com".to_owned(),
                    rgba_16x16: icon.clone(),
                    updated_at_secs: 1_700_000_000,
                })
                .expect("enqueue favicon");
            store.flush(false).expect("flush favicon");
        }

        {
            let reopened = StorageHandle::open_file(&db_path).expect("reopen store");
            let list = reopened.list_favicons(64).expect("list favicons");
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].url, "https://gemini.google.com/");
            assert_eq!(list[0].host, "gemini.google.com");
            assert_eq!(list[0].rgba_16x16, icon);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
