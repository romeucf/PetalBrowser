//! FTS5 `omnibox_fts` indexing, incremental idle-tick maintenance, and fast prefix queries
//! with zero network traffic.

use petal_core::StorageError;
use rusqlite::{Connection, params};

/// Result item returned by [`query_omnibox_prefix`].
#[derive(Debug, Clone, PartialEq)]
pub struct OmniboxMatch {
    /// Source table kind (`"bookmark"` or `"history"`).
    pub source_kind: String,
    /// Stable row ID in the originating table.
    pub source_id: i64,
    /// Matched URL.
    pub url: String,
    /// Matched document/bookmark title.
    pub title: String,
    /// Matched bookmark tags (empty for history entries).
    pub tags: String,
    /// `SQLite` FTS5 BM25 relevance score (lower / more negative is a stronger match).
    pub bm25_score: f64,
}

/// Builds a safe FTS5 prefix query expression (e.g., `"rust browser"` -> `"rust"* "browser"*`).
///
/// Strips quotes and non-alphanumeric FTS5 operators so arbitrary user input in the address bar
/// can never trigger FTS5 syntax errors.
pub fn build_fts5_prefix_query(raw_input: &str) -> Option<String> {
    let mut terms: Vec<String> = Vec::new();
    for raw_token in raw_input.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-') {
        let trimmed = raw_token.trim_matches('-');
        if trimmed.is_empty() {
            continue;
        }
        let escaped = trimmed.replace('"', "");
        if !escaped.is_empty() {
            terms.push(format!("\"{escaped}\"*"));
        }
    }
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" "))
    }
}

/// Deterministic unique FTS5 `rowid` for `(source_kind, source_id)` so `DELETE WHERE rowid = ?1`
/// executes in `O(log N)` instead of scanning `UNINDEXED` FTS5 columns.
fn fts_rowid_for(source_kind: &str, source_id: i64) -> i64 {
    let tag = i64::from(source_kind != "bookmark");
    source_id.saturating_mul(2).saturating_add(tag)
}

/// Applies up to `max_items` pending `omnibox_fts` updates inside a single transaction.
///
/// Called incrementally during idle ticks (or drained completely before latency-sensitive tests)
/// to keep active browsing write transactions minimal.
pub fn maintain_omnibox_fts_incremental(
    conn: &mut Connection,
    max_items: usize,
) -> Result<usize, StorageError> {
    if max_items == 0 {
        return Ok(0);
    }

    let limit = i64::try_from(max_items).unwrap_or(i64::MAX);
    let tx = conn
        .transaction()
        .map_err(|err| StorageError::Io(format!("FTS5 maintenance begin tx failed: {err}")))?;

    let rows: Vec<(i64, String, i64, String, String, String, i64)> = {
        let mut stmt = tx
            .prepare_cached(
                "SELECT seq, source_kind, source_id, url, title, tags, deleted
                 FROM omnibox_fts_pending
                 ORDER BY seq ASC
                 LIMIT ?1;",
            )
            .map_err(|err| {
                StorageError::Io(format!("FTS5 pending select prepare failed: {err}"))
            })?;

        let mapped = stmt
            .query_map(params![limit], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })
            .map_err(|err| StorageError::Io(format!("FTS5 pending query failed: {err}")))?;

        let mut collected = Vec::new();
        for item in mapped {
            collected.push(
                item.map_err(|err| StorageError::Io(format!("FTS5 pending row decode: {err}")))?,
            );
        }
        collected
    };

    if rows.is_empty() {
        tx.commit()
            .map_err(|err| StorageError::Io(format!("FTS5 empty commit failed: {err}")))?;
        return Ok(0);
    }

    let mut last_seq = 0_i64;
    {
        let mut delete_stmt = tx
            .prepare_cached("DELETE FROM omnibox_fts WHERE rowid = ?1;")
            .map_err(|err| StorageError::Io(format!("FTS5 delete prepare failed: {err}")))?;
        let mut insert_stmt = tx
            .prepare_cached(
                "INSERT INTO omnibox_fts (rowid, url, title, tags, source_kind, source_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6);",
            )
            .map_err(|err| StorageError::Io(format!("FTS5 insert prepare failed: {err}")))?;

        for (seq, source_kind, source_id, url, title, tags, deleted) in &rows {
            last_seq = *seq;
            let rowid = fts_rowid_for(source_kind, *source_id);
            delete_stmt
                .execute(params![rowid])
                .map_err(|err| StorageError::Io(format!("FTS5 delete failed: {err}")))?;
            if *deleted == 0 {
                insert_stmt
                    .execute(params![rowid, url, title, tags, source_kind, source_id])
                    .map_err(|err| StorageError::Io(format!("FTS5 insert failed: {err}")))?;
            }
        }
    }

    tx.execute(
        "DELETE FROM omnibox_fts_pending WHERE seq <= ?1;",
        params![last_seq],
    )
    .map_err(|err| StorageError::Io(format!("FTS5 pending prune failed: {err}")))?;

    tx.commit()
        .map_err(|err| StorageError::Io(format!("FTS5 maintenance commit failed: {err}")))?;

    Ok(rows.len())
}

/// Runs a prefix query against `omnibox_fts` ordered by `bm25(omnibox_fts, 1.5, 2.0, 1.2)`.
pub fn query_omnibox_prefix(
    conn: &Connection,
    raw_query: &str,
    limit: usize,
) -> Result<Vec<OmniboxMatch>, StorageError> {
    let Some(fts_query) = build_fts5_prefix_query(raw_query) else {
        return Ok(Vec::new());
    };
    let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(50);

    let mut stmt = conn
        .prepare_cached(
            "SELECT source_kind, source_id, url, title, tags,
                    bm25(omnibox_fts, 1.5, 2.0, 1.2) AS score
             FROM omnibox_fts
             WHERE omnibox_fts MATCH ?1
             ORDER BY score ASC
             LIMIT ?2;",
        )
        .map_err(|err| StorageError::Io(format!("omnibox_fts query prepare failed: {err}")))?;

    let rows = stmt
        .query_map(params![fts_query, limit_i64], |row| {
            Ok(OmniboxMatch {
                source_kind: row.get(0)?,
                source_id: row.get(1)?,
                url: row.get(2)?,
                title: row.get(3)?,
                tags: row.get(4)?,
                bm25_score: row.get(5)?,
            })
        })
        .map_err(|err| StorageError::Io(format!("omnibox_fts query execution failed: {err}")))?;

    let mut matches = Vec::new();
    for item in rows {
        matches
            .push(item.map_err(|err| StorageError::Io(format!("omnibox_fts row decode: {err}")))?);
    }
    Ok(matches)
}
