//! Integration tests for `petal-storage` verifying `SQLite` PRAGMA ordering & runtime audit,
//! 500 ms async write batching, incremental `omnibox_fts` maintenance + 10,000-row prefix
//! latency, and local HTML/JSON bookmark export/import.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use petal_core::{BookmarkRecord, HistoryRecord, StorageBackend};
use petal_storage::{
    ASYNC_WRITE_BATCH_MS, SQLITE_CACHE_SIZE_KIB, SQLITE_HARD_HEAP_LIMIT_BYTES,
    SQLITE_MMAP_SIZE_BYTES, SQLITE_PAGE_SIZE, StorageHandle, StorageWriteOp,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[path = "../../petal-core/tests/support/soak.rs"]
mod soak;

#[test]
fn accelerated_endurance_with_real_wal() {
    let temp = TempDbGuard::new("soak");
    let mut wal_path = temp.db_path.as_os_str().to_os_string();
    wal_path.push("-wal");
    let store = StorageHandle::open_file(&temp.db_path).expect("open soak database");
    let mut wal_samples = Vec::new();
    let event_samples = soak::run(
        |cycle, url| {
            store
                .enqueue_write(StorageWriteOp::RecordVisit(HistoryRecord {
                    url: url.to_owned(),
                    title: "Soak visit".to_owned(),
                    visited_at_secs: i64::try_from(cycle).expect("cycle timestamp"),
                }))
                .expect("queue visit");
            if cycle % 4 == 0 {
                store.flush(true).expect("commit and index visits");
            }
        },
        |cycle| {
            let bytes = std::fs::metadata(&wal_path).expect("live WAL file").len();
            println!("cycle {cycle}: WAL={bytes} bytes");
            wal_samples.push(bytes);
            assert_eq!(store.pending_fts_count().expect("FTS backlog"), 0);
            let history = store.recent_history(1).expect("latest visit");
            assert_eq!(
                history[0].visited_at_secs,
                i64::try_from(cycle).expect("cycle timestamp")
            );
        },
    );
    assert!(
        wal_samples.iter().all(|&bytes| bytes <= 1024 * 1024),
        "steady WAL samples exceeded 1 MiB: {wal_samples:?}"
    );
    soak::assert_bounded_events(event_samples);
    store.shutdown().expect("close SQLite actor");
}

struct TempDbGuard {
    dir: PathBuf,
    db_path: PathBuf,
}

impl TempDbGuard {
    fn new(tag: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "petal_storage_test_{}_{}_{}",
            tag,
            std::process::id(),
            seq
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        let db_path = dir.join("petal_unified.db");
        Self { dir, db_path }
    }
}

impl Drop for TempDbGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn parse_sqlite_major_minor(version: &str) -> (u32, u32) {
    let mut parts = version.split('.');
    let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (major, minor)
}

#[test]
fn pragma_audit_on_fresh_wal_database() {
    let temp = TempDbGuard::new("pragma_audit");
    let store = StorageHandle::open_file(&temp.db_path).expect("open fresh WAL db");

    let audit = store.audit_pragmas().expect("query live PRAGMAs");
    println!(
        "[pragma-audit] sqlite_version={} page_size={} journal_mode={} synchronous={} cache_size={} temp_store={} locking_mode={} hard_heap_limit={} mmap_size={}",
        audit.sqlite_version,
        audit.page_size,
        audit.journal_mode,
        audit.synchronous,
        audit.cache_size,
        audit.temp_store,
        audit.locking_mode,
        audit.hard_heap_limit,
        audit.mmap_size
    );

    let (major, minor) = parse_sqlite_major_minor(&audit.sqlite_version);
    assert!(
        (major, minor) >= (3, 31),
        "bundled SQLite must be >= 3.31, got {}",
        audit.sqlite_version
    );
    assert_eq!(audit.page_size, SQLITE_PAGE_SIZE);
    assert_eq!(audit.journal_mode.to_ascii_lowercase(), "wal");
    assert_eq!(audit.synchronous, 1); // NORMAL
    assert_eq!(audit.cache_size, SQLITE_CACHE_SIZE_KIB);
    assert_eq!(audit.temp_store, 1); // FILE
    assert_eq!(audit.locking_mode.to_ascii_lowercase(), "exclusive");
    assert_eq!(audit.hard_heap_limit, SQLITE_HARD_HEAP_LIMIT_BYTES);
    assert_eq!(audit.mmap_size, SQLITE_MMAP_SIZE_BYTES);
    audit.validate(true).expect("strict PRAGMA audit passes");

    store.shutdown().expect("clean shutdown");
}

#[test]
fn async_500ms_write_batching_and_reopen_durability() {
    let temp = TempDbGuard::new("batching");
    let mut store = StorageHandle::open_file(&temp.db_path).expect("open db");

    store
        .upsert_bookmark(BookmarkRecord {
            id: 0,
            title: "Petal Architecture".to_owned(),
            url: "https://petal.dev/architecture".to_owned(),
            folder: "Engineering".to_owned(),
            created_at_secs: 1_700_000_100,
        })
        .expect("enqueue bookmark");
    store
        .record_visit(HistoryRecord {
            url: "https://petal.dev/docs/memory-budget".to_owned(),
            title: "Petal Memory Budgets".to_owned(),
            visited_at_secs: 1_700_000_200,
        })
        .expect("enqueue visit");

    // Wait just past the 500 ms async batch cadence so the timer-triggered WAL commit runs.
    std::thread::sleep(Duration::from_millis(ASYNC_WRITE_BATCH_MS + 120));

    // Flushing now should report 0 remaining uncommitted writes because the 500 ms timer committed them.
    let flush_after_timer = store.flush(true).expect("flush after timer");
    assert_eq!(
        flush_after_timer.committed_ops, 0,
        "expected 500 ms batch timer to have already committed pending ops"
    );
    store.shutdown().expect("shutdown before reopen");

    // Reopen fresh actor on the same file and verify durability + PRAGMAs persist.
    let reopened = StorageHandle::open_file(&temp.db_path).expect("reopen db");
    let bookmarks = reopened.list_bookmarks().expect("list bookmarks");
    assert_eq!(bookmarks.len(), 1);
    assert_eq!(bookmarks[0].url, "https://petal.dev/architecture");
    let history = reopened.recent_history(10).expect("recent history");
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].url, "https://petal.dev/docs/memory-budget");
    reopened.shutdown().expect("shutdown reopened");
}

#[test]
fn omnibox_fts_10000_rows_incremental_maintenance_and_prefix_latency() {
    let temp = TempDbGuard::new("fts10k");
    let store = StorageHandle::open_file(&temp.db_path).expect("open db");

    let mut ops = Vec::with_capacity(10_000);
    for i in 0..8_000_u32 {
        let domain = match i % 5 {
            0 => "docs.rust-lang.org",
            1 => "chromium.googlesource.com",
            2 => "sqlite.org",
            3 => "petal.browser.local",
            _ => "news.ycombinator.com",
        };
        ops.push(StorageWriteOp::RecordVisit(HistoryRecord {
            url: format!("https://{domain}/articles/entry-{i}"),
            title: format!("Technical Reference Entry {i} on {domain}"),
            visited_at_secs: 1_700_000_000 + i64::from(i),
        }));
    }
    for i in 0..2_000_u32 {
        let tag = match i % 4 {
            0 => "rust systems mimalloc",
            1 => "chromium content skia-graphite",
            2 => "sqlite wal fts5 storage",
            _ => "browser privacy adblock",
        };
        ops.push(StorageWriteOp::UpsertBookmark {
            record: BookmarkRecord {
                id: 0,
                title: format!("Curated Petal Bookmark {i}"),
                url: format!("https://bookmarks.petal.local/item/{i}"),
                folder: "Research".to_owned(),
                created_at_secs: 1_700_100_000 + i64::from(i),
            },
            tags: tag.to_owned(),
        });
    }

    let insert_start = Instant::now();
    store
        .enqueue_write_batch(ops)
        .expect("enqueue 10,000 write ops");
    // Flush table writes without draining FTS so we can test incremental idle ticks explicitly.
    let _ = store.flush(false).expect("commit 10,000 base rows");
    let insert_elapsed = insert_start.elapsed();

    let pending_before = store.pending_fts_count().expect("pending count");
    assert_eq!(pending_before, 10_000);

    // Exercise incremental idle-tick FTS5 maintenance until queue reaches 0.
    let fts_start = Instant::now();
    let mut total_indexed = 0_usize;
    let mut tick_count = 0_usize;
    loop {
        let step = store.idle_fts_tick(1_000).expect("idle fts tick");
        if step == 0 {
            break;
        }
        total_indexed += step;
        tick_count += 1;
    }
    let fts_elapsed = fts_start.elapsed();
    assert_eq!(total_indexed, 10_000);
    assert_eq!(tick_count, 10);
    assert_eq!(store.pending_fts_count().expect("pending after ticks"), 0);

    // Measure prefix query latency across 10,000 indexed rows (URL, title, and bookmark tags).
    let queries = [
        ("mimall", 20),
        ("sqlite wal", 20),
        ("petal bookm", 20),
        ("rust-lang", 20),
        ("entry-999", 10),
    ];

    let mut max_ms = 0.0_f64;
    for (q, limit) in queries {
        let t0 = Instant::now();
        let results = store
            .search_omnibox(q, limit)
            .expect("omnibox prefix query");
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        if elapsed_ms > max_ms {
            max_ms = elapsed_ms;
        }
        println!(
            "[fts5-10k] query={q:?} hits={} latency_ms={elapsed_ms:.3}",
            results.len()
        );
        assert!(
            !results.is_empty(),
            "expected at least one FTS5 prefix match for query {q:?}"
        );
    }

    println!(
        "[fts5-10k-summary] rows=10000 base_commit_ms={:.2} incremental_fts_ms={:.2} ticks={} max_prefix_query_ms={:.3}",
        insert_elapsed.as_secs_f64() * 1000.0,
        fts_elapsed.as_secs_f64() * 1000.0,
        tick_count,
        max_ms
    );

    assert!(
        max_ms < 50.0,
        "omnibox_fts prefix query exceeded 50 ms ceiling: {max_ms:.3} ms"
    );

    store.shutdown().expect("shutdown 10k db");
}

#[test]
fn local_html_json_export_import_and_sessions() {
    let temp = TempDbGuard::new("export_sessions");
    let store = StorageHandle::open_file(&temp.db_path).expect("open db");

    store
        .enqueue_write(StorageWriteOp::UpsertBookmark {
            record: BookmarkRecord {
                id: 0,
                title: "Rust & SQLite \"Fast\" Guide".to_owned(),
                url: "https://example.org/guide?a=1&b=2".to_owned(),
                folder: "Docs".to_owned(),
                created_at_secs: 1_700_000_500,
            },
            tags: "rust sqlite guide".to_owned(),
        })
        .expect("enqueue bookmark");
    store
        .enqueue_write(StorageWriteOp::SaveSession {
            slot_key: "last_session".to_owned(),
            payload_json: r#"{"tabs":["https://example.org/guide?a=1&b=2"]}"#.to_owned(),
            updated_at_secs: 1_700_000_501,
        })
        .expect("enqueue session");
    store
        .enqueue_write(StorageWriteOp::SetMetadata {
            key: "schema_owner".to_owned(),
            value: "petal-storage".to_owned(),
        })
        .expect("enqueue metadata");
    let _ = store.flush(true).expect("flush");

    let html = store.export_bookmarks_html().expect("export html");
    assert!(html.contains("NETSCAPE-Bookmark-file-1"));
    assert!(html.contains("https://example.org/guide?a=1&amp;b=2"));

    let json = store.export_bookmarks_json().expect("export json");
    let session = store
        .load_session("last_session")
        .expect("load session")
        .expect("session exists");
    assert!(session.contains("example.org"));
    assert_eq!(
        store.get_metadata("schema_owner").expect("metadata"),
        Some("petal-storage".to_owned())
    );

    // Import exported JSON into a fresh separate DB file (offline local portability, 0 cloud sync).
    let temp2 = TempDbGuard::new("import_target");
    let store2 = StorageHandle::open_file(&temp2.db_path).expect("open target db");
    let imported_count = store2.import_bookmarks_json(&json).expect("import json");
    assert_eq!(imported_count, 1);
    let imported = store2.list_bookmarks().expect("list imported");
    assert_eq!(imported[0].title, "Rust & SQLite \"Fast\" Guide");
    assert_eq!(imported[0].url, "https://example.org/guide?a=1&b=2");

    store.shutdown().expect("shutdown store 1");
    store2.shutdown().expect("shutdown store 2");
}

#[test]
fn in_memory_storage_handle_applies_and_verifies_mandatory_pragmas() {
    let store = StorageHandle::open_in_memory().expect("open in-memory SQLite storage actor");
    let audit = store.audit_pragmas().expect("query in-memory PRAGMAs");

    assert_eq!(audit.page_size, SQLITE_PAGE_SIZE);
    assert_eq!(audit.synchronous, 1);
    assert_eq!(audit.cache_size, SQLITE_CACHE_SIZE_KIB);
    assert_eq!(audit.temp_store, 1);
    assert_eq!(audit.locking_mode.to_ascii_lowercase(), "exclusive");
    assert_eq!(audit.hard_heap_limit, SQLITE_HARD_HEAP_LIMIT_BYTES);
    assert_eq!(audit.mmap_size, SQLITE_MMAP_SIZE_BYTES);
    audit
        .validate(false)
        .expect("in-memory PRAGMA audit passes");

    store
        .enqueue_write(StorageWriteOp::SetMetadata {
            key: "mem_probe".to_owned(),
            value: "ok".to_owned(),
        })
        .expect("enqueue metadata");
    let flushed = store.flush(true).expect("flush in-memory writes");
    assert_eq!(flushed.committed_ops, 1);
    assert_eq!(
        store.get_metadata("mem_probe").expect("read metadata"),
        Some("ok".to_owned())
    );
    store.shutdown().expect("clean in-memory shutdown");
}

#[test]
fn search_history_filters_by_title_and_url_and_supports_delete_and_clear() {
    let store = StorageHandle::open_in_memory().expect("open in-memory SQLite storage actor");
    store
        .enqueue_write_batch(vec![
            StorageWriteOp::RecordVisit(HistoryRecord {
                url: "https://www.rust-lang.org/learn".to_owned(),
                title: "Learn Rust".to_owned(),
                visited_at_secs: 1_700_000_010,
            }),
            StorageWriteOp::RecordVisit(HistoryRecord {
                url: "https://www.youtube.com/watch?v=abc".to_owned(),
                title: "Rust Async Video".to_owned(),
                visited_at_secs: 1_700_000_020,
            }),
            StorageWriteOp::RecordVisit(HistoryRecord {
                url: "https://news.ycombinator.com/".to_owned(),
                title: "Hacker News".to_owned(),
                visited_at_secs: 1_700_000_030,
            }),
        ])
        .expect("enqueue visits");
    store.flush(true).expect("flush visits");

    let all = store.search_history("", 20).expect("search empty");
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].url, "https://news.ycombinator.com/");

    let rust = store.search_history("rust", 20).expect("search rust");
    assert_eq!(rust.len(), 2);
    assert_eq!(rust[0].title, "Rust Async Video");
    assert_eq!(rust[1].title, "Learn Rust");

    let multi = store
        .search_history("youtube rust", 20)
        .expect("search multi-term");
    assert_eq!(multi.len(), 1);
    assert_eq!(multi[0].url, "https://www.youtube.com/watch?v=abc");

    store
        .enqueue_write(StorageWriteOp::DeleteHistoryUrl {
            url: "https://www.rust-lang.org/learn".to_owned(),
        })
        .expect("delete single url");
    store.flush(true).expect("flush delete");
    assert_eq!(
        store
            .search_history("rust", 20)
            .expect("after delete")
            .len(),
        1
    );

    store
        .enqueue_write(StorageWriteOp::ClearHistory)
        .expect("clear history");
    store.flush(true).expect("flush clear");
    assert!(
        store
            .search_history("", 20)
            .expect("after clear")
            .is_empty()
    );

    store
        .enqueue_write_batch(vec![
            StorageWriteOp::RecordVisit(HistoryRecord {
                url: "https://en.wikipedia.org/wiki/YouTube".to_owned(),
                title: "YouTube - Wikipedia".to_owned(),
                visited_at_secs: 1_700_000_050,
            }),
            StorageWriteOp::RecordVisit(HistoryRecord {
                url: "https://www.youtube.com/".to_owned(),
                title: "YouTube".to_owned(),
                visited_at_secs: 1_700_000_060,
            }),
            StorageWriteOp::RecordSearchQuery {
                query: "yung bia ds luqi".to_owned(),
                searched_at_secs: 1_700_000_070,
            },
            StorageWriteOp::RecordSearchQuery {
                query: "yosuke has dyed hair".to_owned(),
                searched_at_secs: 1_700_000_065,
            },
        ])
        .expect("enqueue omnibox candidates");
    store.flush(true).expect("flush candidates");

    let sites = store.suggest_sites("y", 5).expect("suggest sites");
    assert_eq!(sites[0].url, "https://www.youtube.com/");

    let searches = store.suggest_searches("y", 5).expect("suggest searches");
    assert_eq!(searches.len(), 2);
    assert_eq!(searches[0].query, "yung bia ds luqi");

    store.shutdown().expect("clean shutdown");
}

#[test]
fn passwords_import_deduplicates_persists_deletes_and_clears() {
    use petal_core::PasswordRecord;

    let temp = TempDbGuard::new("passwords");
    let store = StorageHandle::open_file(&temp.db_path).expect("open passwords db");

    let count = store
        .import_passwords(vec![
            PasswordRecord {
                id: 0,
                origin_url: "https://github.com".to_owned(),
                username: "octocat".to_owned(),
                password: "old-password".to_owned(),
                source_browser: "Google Chrome".to_owned(),
                created_at_secs: 1_700_000_001,
            },
            PasswordRecord {
                id: 0,
                origin_url: "https://github.com".to_owned(),
                username: "octocat".to_owned(),
                password: "new-password".to_owned(),
                source_browser: "Microsoft Edge".to_owned(),
                created_at_secs: 1_700_000_002,
            },
            PasswordRecord {
                id: 0,
                origin_url: "https://news.ycombinator.com".to_owned(),
                username: "pg".to_owned(),
                password: "ycombinator".to_owned(),
                source_browser: "CSV Import".to_owned(),
                created_at_secs: 1_700_000_003,
            },
        ])
        .expect("import passwords");
    assert_eq!(count, 3);
    store.shutdown().expect("shutdown passwords db");

    let reopened = StorageHandle::open_file(&temp.db_path).expect("reopen passwords db");
    let list = reopened.list_passwords().expect("list passwords");
    assert_eq!(list.len(), 2);
    let github = list
        .iter()
        .find(|p| p.origin_url == "https://github.com")
        .expect("github entry");
    assert_eq!(github.password, "new-password");
    assert_eq!(github.source_browser, "Microsoft Edge");

    reopened
        .enqueue_write(StorageWriteOp::DeletePassword { id: github.id })
        .expect("delete password");
    reopened.flush(false).expect("flush delete");
    assert_eq!(reopened.list_passwords().expect("after delete").len(), 1);

    reopened
        .enqueue_write(StorageWriteOp::ClearPasswords)
        .expect("clear passwords");
    reopened.flush(false).expect("flush clear");
    assert!(reopened.list_passwords().expect("after clear").is_empty());

    reopened.shutdown().expect("clean shutdown");
}

// ---- History manager seams: bulk/range/host delete, restore, snapshot -------------------------

fn seeded_history_store() -> StorageHandle {
    let store = StorageHandle::open_in_memory().expect("in-memory store");
    let rows = [
        ("https://www.example.com/a", "A", 1_000_i64),
        ("https://example.com/b?x=1&y=2", "B", 2_000),
        ("https://other.dev/c", "C", 3_000),
        ("https://sub.example.com/d", "D", 4_000),
    ];
    for (url, title, at) in rows {
        store
            .enqueue_write(StorageWriteOp::RecordVisit(HistoryRecord {
                url: url.to_owned(),
                title: title.to_owned(),
                visited_at_secs: at,
            }))
            .expect("queue visit");
    }
    // A second visit to B bumps the visit count to 2.
    store
        .enqueue_write(StorageWriteOp::RecordVisit(HistoryRecord {
            url: "https://example.com/b?x=1&y=2".to_owned(),
            title: "B".to_owned(),
            visited_at_secs: 2_500,
        }))
        .expect("queue visit");
    store.flush(true).expect("flush");
    store
}

#[test]
fn history_snapshot_exposes_visit_counts_newest_first() {
    let store = seeded_history_store();
    let rows = store.history_snapshot(100).expect("snapshot");
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].url, "https://sub.example.com/d");
    let b = rows.iter().find(|r| r.title == "B").expect("row B");
    assert_eq!(b.visit_count, 2);
    assert_eq!(b.visited_at_secs, 2_500);
}

#[test]
fn bulk_delete_by_urls_removes_only_requested_entries() {
    let store = seeded_history_store();
    store
        .enqueue_write(StorageWriteOp::DeleteHistoryUrls {
            urls: vec![
                "https://www.example.com/a".to_owned(),
                "https://other.dev/c".to_owned(),
                "https://missing.invalid/".to_owned(),
            ],
        })
        .expect("queue delete");
    store.flush(true).expect("flush");
    let titles: Vec<String> = store
        .history_snapshot(100)
        .expect("snapshot")
        .into_iter()
        .map(|r| r.title)
        .collect();
    assert_eq!(titles, vec!["D".to_owned(), "B".to_owned()]);
}

#[test]
fn range_delete_is_inclusive_and_keeps_outside_entries() {
    let store = seeded_history_store();
    store
        .enqueue_write(StorageWriteOp::DeleteHistoryRange {
            start_secs: 2_500,
            end_secs: 3_000,
        })
        .expect("queue range delete");
    store.flush(true).expect("flush");
    let titles: Vec<String> = store
        .history_snapshot(100)
        .expect("snapshot")
        .into_iter()
        .map(|r| r.title)
        .collect();
    assert_eq!(titles, vec!["D".to_owned(), "A".to_owned()]);
}

#[test]
fn forget_site_matches_exact_host_ignoring_www_but_not_subdomains() {
    let store = seeded_history_store();
    store
        .enqueue_write(StorageWriteOp::DeleteHistoryHost {
            host: "example.com".to_owned(),
        })
        .expect("queue host delete");
    store.flush(true).expect("flush");
    let titles: Vec<String> = store
        .history_snapshot(100)
        .expect("snapshot")
        .into_iter()
        .map(|r| r.title)
        .collect();
    assert_eq!(titles, vec!["D".to_owned(), "C".to_owned()]);
}

#[test]
fn restore_history_reinstates_exact_visit_count_and_timestamp() {
    let store = seeded_history_store();
    let before = store.history_snapshot(100).expect("before");
    let doomed: Vec<_> = before
        .iter()
        .filter(|r| r.title == "B" || r.title == "C")
        .cloned()
        .collect();
    store
        .enqueue_write(StorageWriteOp::DeleteHistoryUrls {
            urls: doomed.iter().map(|r| r.url.clone()).collect(),
        })
        .expect("delete");
    store
        .enqueue_write(StorageWriteOp::RestoreHistory(doomed))
        .expect("restore");
    store.flush(true).expect("flush");
    let after = store.history_snapshot(100).expect("after");
    assert_eq!(after, before);
}
