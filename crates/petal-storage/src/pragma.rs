//! Mandatory `SQLite` PRAGMA ordering, application, and runtime verification.
//!
//! Ordering invariants:
//! 1. `PRAGMA page_size = 4096;` executes FIRST on a fresh database before schema creation
//!    or WAL initialization so the file header locks in 4 KiB OS-aligned pages.
//! 2. `PRAGMA locking_mode = EXCLUSIVE;` and `PRAGMA journal_mode = WAL;` execute cleanly on
//!    bundled modern `SQLite` (>= 3.31) without `-shm` churn and with two-size 48 KB lookaside.
//! 3. `PRAGMA hard_heap_limit = 4194304;` is verified immediately via `PRAGMA hard_heap_limit;`.

use petal_core::StorageError;
use rusqlite::{Connection, ErrorCode, OptionalExtension};

pub(crate) fn sqlite_startup_error(context: &str, error: &rusqlite::Error) -> StorageError {
    match error.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => StorageError::DatabaseBusy,
        _ => StorageError::Io(format!("{context}: {error}")),
    }
}

/// Mandatory `SQLite` page size in bytes (4 KiB).
pub const SQLITE_PAGE_SIZE: u32 = 4096;

/// Mandatory negative KiB page cache cap (`-1024` = 1 MiB).
pub const SQLITE_CACHE_SIZE_KIB: i32 = -1024;

/// Mandatory hard `SQLite` heap ceiling in bytes (`4 MiB`).
pub const SQLITE_HARD_HEAP_LIMIT_BYTES: i64 = 4_194_304;

/// Mandatory `mmap_size` in bytes (`0` disables `mmap` RSS/PSS inflation).
pub const SQLITE_MMAP_SIZE_BYTES: i64 = 0;

/// Verified runtime snapshot of all mandatory `SQLite` PRAGMAs read back from the connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PragmaAuditReport {
    /// Bundled `SQLite` version string (must be >= 3.31).
    pub sqlite_version: String,
    /// Actual `PRAGMA page_size;` value.
    pub page_size: u32,
    /// Actual `PRAGMA journal_mode;` value (e.g., `"wal"`).
    pub journal_mode: String,
    /// Actual `PRAGMA synchronous;` numeric value (`1` = `NORMAL`).
    pub synchronous: i64,
    /// Actual `PRAGMA cache_size;` value (`-1024`).
    pub cache_size: i32,
    /// Actual `PRAGMA temp_store;` numeric value (`1` = `FILE`).
    pub temp_store: i64,
    /// Actual `PRAGMA locking_mode;` value (`"exclusive"`).
    pub locking_mode: String,
    /// Actual `PRAGMA hard_heap_limit;` value (`4194304`).
    pub hard_heap_limit: i64,
    /// Actual `PRAGMA mmap_size;` value (`0`).
    pub mmap_size: i64,
}

impl PragmaAuditReport {
    /// Validates every PRAGMA value against Petal's non-negotiable architectural constitution.
    pub fn validate(&self, expect_wal_on_disk: bool) -> Result<(), StorageError> {
        if self.page_size != SQLITE_PAGE_SIZE {
            return Err(StorageError::InvalidConfig(format!(
                "expected page_size={SQLITE_PAGE_SIZE}, got {}",
                self.page_size
            )));
        }
        if expect_wal_on_disk && !self.journal_mode.eq_ignore_ascii_case("wal") {
            return Err(StorageError::InvalidConfig(format!(
                "expected journal_mode=wal, got '{}'",
                self.journal_mode
            )));
        }
        // SQLite PRAGMA synchronous: 0=OFF, 1=NORMAL, 2=FULL, 3=EXTRA.
        if self.synchronous != 1 {
            return Err(StorageError::InvalidConfig(format!(
                "expected synchronous=NORMAL (1), got {}",
                self.synchronous
            )));
        }
        if self.cache_size != SQLITE_CACHE_SIZE_KIB {
            return Err(StorageError::InvalidConfig(format!(
                "expected cache_size={SQLITE_CACHE_SIZE_KIB}, got {}",
                self.cache_size
            )));
        }
        // SQLite PRAGMA temp_store: 0=DEFAULT, 1=FILE, 2=MEMORY.
        if self.temp_store != 1 {
            return Err(StorageError::InvalidConfig(format!(
                "expected temp_store=FILE (1), got {}",
                self.temp_store
            )));
        }
        if !self.locking_mode.eq_ignore_ascii_case("exclusive") {
            return Err(StorageError::InvalidConfig(format!(
                "expected locking_mode=exclusive, got '{}'",
                self.locking_mode
            )));
        }
        if self.hard_heap_limit != SQLITE_HARD_HEAP_LIMIT_BYTES {
            return Err(StorageError::InvalidConfig(format!(
                "expected hard_heap_limit={SQLITE_HARD_HEAP_LIMIT_BYTES}, got {}",
                self.hard_heap_limit
            )));
        }
        if self.mmap_size != SQLITE_MMAP_SIZE_BYTES {
            return Err(StorageError::InvalidConfig(format!(
                "expected mmap_size={SQLITE_MMAP_SIZE_BYTES}, got {}",
                self.mmap_size
            )));
        }
        Ok(())
    }
}

/// Applies all mandatory Petal `SQLite` PRAGMAs in strict order before schema creation,
/// then queries and verifies every setting (including `PRAGMA hard_heap_limit;`).
pub fn apply_and_verify_pragmas(
    conn: &Connection,
    expect_wal_on_disk: bool,
) -> Result<PragmaAuditReport, StorageError> {
    // 1. page_size MUST run before any table creation or WAL switch on a fresh database.
    conn.execute_batch(
        "PRAGMA page_size = 4096;
         PRAGMA locking_mode = EXCLUSIVE;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA cache_size = -1024;
         PRAGMA temp_store = FILE;
         PRAGMA hard_heap_limit = 4194304;
         PRAGMA mmap_size = 0;
         PRAGMA foreign_keys = ON;",
    )
    .map_err(|err| sqlite_startup_error("failed applying mandatory SQLite PRAGMAs", &err))?;

    if expect_wal_on_disk {
        // Checkpoint between transactions at roughly 512 KiB of frames. After reuse,
        // trim oversized files left by a large transaction to a 1 MiB high-water mark.
        conn.execute_batch(
            "PRAGMA wal_autocheckpoint = 128;
             PRAGMA journal_size_limit = 1048576;",
        )
        .map_err(|err| sqlite_startup_error("failed configuring SQLite WAL reuse", &err))?;
    }

    let report = query_pragma_audit(conn)?;
    report.validate(expect_wal_on_disk)?;
    Ok(report)
}

/// Queries live PRAGMA values directly from the active `SQLite` connection.
pub fn query_pragma_audit(conn: &Connection) -> Result<PragmaAuditReport, StorageError> {
    let sqlite_version: String = conn
        .query_row("SELECT sqlite_version();", [], |row| row.get(0))
        .map_err(|err| StorageError::Io(format!("sqlite_version query failed: {err}")))?;
    let page_size: u32 = conn
        .query_row("PRAGMA page_size;", [], |row| row.get(0))
        .map_err(|err| StorageError::Io(format!("PRAGMA page_size query failed: {err}")))?;
    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
        .map_err(|err| StorageError::Io(format!("PRAGMA journal_mode query failed: {err}")))?;
    let synchronous: i64 = conn
        .query_row("PRAGMA synchronous;", [], |row| row.get(0))
        .map_err(|err| StorageError::Io(format!("PRAGMA synchronous query failed: {err}")))?;
    let cache_size: i32 = conn
        .query_row("PRAGMA cache_size;", [], |row| row.get(0))
        .map_err(|err| StorageError::Io(format!("PRAGMA cache_size query failed: {err}")))?;
    let temp_store: i64 = conn
        .query_row("PRAGMA temp_store;", [], |row| row.get(0))
        .map_err(|err| StorageError::Io(format!("PRAGMA temp_store query failed: {err}")))?;
    let locking_mode: String = conn
        .query_row("PRAGMA locking_mode;", [], |row| row.get(0))
        .map_err(|err| StorageError::Io(format!("PRAGMA locking_mode query failed: {err}")))?;
    let hard_heap_limit: i64 = conn
        .query_row("PRAGMA hard_heap_limit;", [], |row| row.get(0))
        .map_err(|err| StorageError::Io(format!("PRAGMA hard_heap_limit query failed: {err}")))?;
    let mmap_size_opt: Option<i64> = conn
        .query_row("PRAGMA mmap_size;", [], |row| row.get(0))
        .optional()
        .map_err(|err| StorageError::Io(format!("PRAGMA mmap_size query failed: {err}")))?;
    let mmap_size = match mmap_size_opt {
        Some(value) => value,
        // SQLite returns zero rows for `PRAGMA mmap_size;` on `:memory:` connections
        // because there is no backing file descriptor to map (effectively 0 bytes mapped).
        None if journal_mode.eq_ignore_ascii_case("memory") => 0,
        None => {
            return Err(StorageError::Io(
                "PRAGMA mmap_size query returned no rows on file-backed database".to_owned(),
            ));
        }
    };

    Ok(PragmaAuditReport {
        sqlite_version,
        page_size,
        journal_mode,
        synchronous,
        cache_size,
        temp_store,
        locking_mode,
        hard_heap_limit,
        mmap_size,
    })
}
