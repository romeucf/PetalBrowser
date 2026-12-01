//! Native zero-renderer Home and Bookmarks view models (`0` Blink renderers).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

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
    /// Human-readable status label (`"Completed"`, `"In progress"`, `"Cancelled"`, etc.).
    pub status_label: String,
    /// Whether the download completed and can be opened directly.
    pub is_completed: bool,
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
}

/// View model for Petal's native CPU-rendered Home, Bookmarks, History, and Downloads surfaces.
///
/// Renders with strictly `0` Blink renderer processes and `0` network requests.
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
    /// Recent and persisted downloads ordered newest first.
    pub downloads: Vec<DownloadViewItem>,
    /// Recent or search-filtered browsing history items ordered newest first.
    pub history: Vec<HistoryViewItem>,
}

impl NativeHomeModel {
    /// Creates an empty [`NativeHomeModel`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a [`NativeHomeModel`] from persisted [`BookmarkRecord`] entries.
    pub fn from_bookmarks(bookmarks: &[BookmarkRecord]) -> Self {
        let pinned_tiles = bookmarks
            .iter()
            .take(MAX_PINNED_TILES)
            .enumerate()
            .map(|(idx, record)| BookmarkTile {
                id: record.id,
                title: record.title.clone(),
                url: record.url.clone(),
                accent_rgb: TILE_ACCENTS_RGB[idx % TILE_ACCENTS_RGB.len()],
                favicon_rgba_16x16: None,
            })
            .collect();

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
            downloads: Vec::new(),
            history: Vec::new(),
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
