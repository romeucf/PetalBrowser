//! Sections 5A.7 & 5A.8: Local download manager, browsing history, and Clear Browsing Data.
//!
//! - **5A.7 (`DownloadManager`)**: Local download lifecycle (`Queued`, `InProgress`, `Paused`,
//!   `Completed`, `Cancelled`, `Failed`), path/filename sanitization, pause/resume/retry, and
//!   strict `Incognito` download purge.
//! - **5A.8 (`HistoryManager`)**: Local browsing history with zero `Incognito` recording,
//!   case-insensitive search, time-range deletion, and coordinated Clear Browsing Data.

use crate::features::FeatureError;
use crate::{HistoryRecord, ProfileMode};

/// Validates that a URL is non-empty and does not target forbidden internal `chrome://` schemes.
fn validate_external_url(url: &str) -> Result<String, FeatureError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(FeatureError::InvalidArgument(
            "URL must not be empty".to_owned(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("chrome://") || lower.starts_with("chrome-extension://") {
        return Err(FeatureError::InvalidArgument(format!(
            "forbidden internal URL scheme: {trimmed}"
        )));
    }
    Ok(trimmed.to_owned())
}

// ============================================================================
// Section 5A.7 — Local Download Manager
// ============================================================================

/// Unique opaque identifier for a managed download item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DownloadId(pub u64);

impl DownloadId {
    /// Creates a new [`DownloadId`] from a raw numeric value.
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the underlying numeric identifier.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Lifecycle state of a [`DownloadItem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadState {
    /// Download has been created and is waiting to receive bytes.
    Queued,
    /// Download is actively transferring bytes.
    InProgress,
    /// Download has been paused by the user or system.
    Paused,
    /// Download finished successfully.
    Completed,
    /// Download was cancelled before completion.
    Cancelled,
    /// Download terminated with an error description.
    Failed(String),
}

/// Metadata and progress state for a single local download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadItem {
    /// Unique identifier for this download.
    pub id: DownloadId,
    /// Profile isolation mode (`Normal` or `Incognito`).
    pub profile: ProfileMode,
    /// Source `URL` for the download.
    pub url: String,
    /// Sanitized destination filename.
    pub filename: String,
    /// Combined destination path within the target directory.
    pub target_path: String,
    /// Reported `MIME` type of the download payload.
    pub mime_type: String,
    /// Number of bytes received so far.
    pub bytes_received: u64,
    /// Expected total payload size in bytes, if known.
    pub total_bytes: Option<u64>,
    /// Current lifecycle state.
    pub state: DownloadState,
    /// Unix timestamp in seconds when the download started.
    pub started_at_secs: i64,
    /// Unix timestamp in seconds when the download completed, if finished.
    pub completed_at_secs: Option<i64>,
}

impl DownloadItem {
    /// Returns the integer completion percentage (`0..=100`) when `total_bytes` is known.
    pub fn progress_percent(&self) -> Option<u8> {
        let total = self.total_bytes?;
        if total == 0 {
            return Some(if matches!(self.state, DownloadState::Completed) {
                100
            } else {
                0
            });
        }
        let pct = (u128::from(self.bytes_received).saturating_mul(100)) / u128::from(total);
        let clamped = pct.min(100);
        u8::try_from(clamped).ok()
    }

    /// Returns `true` if the download is in an active (`Queued`, `InProgress`, or `Paused`) state.
    pub const fn is_active(&self) -> bool {
        matches!(
            self.state,
            DownloadState::Queued | DownloadState::InProgress | DownloadState::Paused
        )
    }
}

/// Sanitizes an untrusted download filename for safe local filesystem storage.
///
/// Strips directory prefixes, `..` traversal segments, control characters, and
/// `Windows`/`POSIX` forbidden path characters (`< > : " / \ | ? *`). Falls back
/// to `"download"` if the resulting name is empty or reserved.
pub fn sanitize_filename(raw: &str) -> String {
    let base = raw
        .trim()
        .rsplit(['/', '\\'])
        .find(|segment| !segment.is_empty())
        .unwrap_or("");

    let mut stripped = base.to_owned();
    while stripped.contains("..") {
        stripped = stripped.replace("..", "");
    }

    let filtered: String = stripped
        .chars()
        .filter(|&ch| {
            !ch.is_control() && !matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        })
        .collect();

    let cleaned = filtered.trim().trim_end_matches(['.', ' ']);
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "download".to_owned()
    } else {
        cleaned.to_owned()
    }
}

/// Manages local downloads across `Normal` and `Incognito` profiles.
#[derive(Debug, Clone)]
pub struct DownloadManager {
    next_id: u64,
    items: Vec<DownloadItem>,
}

impl Default for DownloadManager {
    fn default() -> Self {
        Self::new()
    }
}

impl DownloadManager {
    /// Creates an empty [`DownloadManager`].
    pub const fn new() -> Self {
        Self {
            next_id: 1,
            items: Vec::new(),
        }
    }

    /// Starts a new download in the `Queued` state and returns its [`DownloadId`].
    ///
    /// Rejects empty or `chrome://` `URL`s and sanitizes `suggested_filename`.
    #[allow(clippy::too_many_arguments)]
    pub fn start_download(
        &mut self,
        profile: ProfileMode,
        url: impl Into<String>,
        suggested_filename: impl Into<String>,
        target_dir: impl Into<String>,
        mime_type: impl Into<String>,
        total_bytes: Option<u64>,
        started_at_secs: i64,
    ) -> Result<DownloadId, FeatureError> {
        let valid_url = validate_external_url(&url.into())?;
        let filename = sanitize_filename(&suggested_filename.into());
        let dir_raw = target_dir.into();
        let dir = dir_raw.trim().trim_end_matches(['/', '\\']);
        let target_path = if dir.is_empty() {
            filename.clone()
        } else {
            format!("{dir}/{filename}")
        };

        let id = DownloadId::new(self.next_id);
        self.next_id = self.next_id.saturating_add(1);

        self.items.push(DownloadItem {
            id,
            profile,
            url: valid_url,
            filename,
            target_path,
            mime_type: mime_type.into(),
            bytes_received: 0,
            total_bytes,
            state: DownloadState::Queued,
            started_at_secs,
            completed_at_secs: None,
        });

        Ok(id)
    }

    /// Updates received byte progress for an active download.
    ///
    /// Transitions `Queued` to `InProgress`, rejects decreasing `bytes_received`,
    /// and auto-completes when `total_bytes` is `Some(t)` with `bytes_received >= t`.
    pub fn update_progress(
        &mut self,
        id: DownloadId,
        bytes_received: u64,
        total_bytes: Option<u64>,
        now_secs: i64,
    ) -> Result<(), FeatureError> {
        let item = self.get_mut_or_err(id)?;
        match item.state {
            DownloadState::Queued | DownloadState::InProgress => {}
            _ => {
                return Err(FeatureError::InvalidState(format!(
                    "cannot update progress for download {} in state {:?}",
                    id.get(),
                    item.state
                )));
            }
        }

        if bytes_received < item.bytes_received {
            return Err(FeatureError::InvalidArgument(format!(
                "bytes_received ({bytes_received}) cannot decrease below {}",
                item.bytes_received
            )));
        }

        item.state = DownloadState::InProgress;
        item.bytes_received = bytes_received;
        if let Some(total) = total_bytes {
            item.total_bytes = Some(total);
        }

        if let Some(total) = item.total_bytes
            && bytes_received >= total
        {
            item.state = DownloadState::Completed;
            item.completed_at_secs = Some(now_secs);
        }

        Ok(())
    }

    /// Marks an active (`Queued` or `InProgress`) download as `Completed`.
    pub fn complete(&mut self, id: DownloadId, completed_at_secs: i64) -> Result<(), FeatureError> {
        let item = self.get_mut_or_err(id)?;
        match item.state {
            DownloadState::Queued | DownloadState::InProgress => {
                item.state = DownloadState::Completed;
                item.completed_at_secs = Some(completed_at_secs);
                Ok(())
            }
            _ => Err(FeatureError::InvalidState(format!(
                "cannot complete download {} in state {:?}",
                id.get(),
                item.state
            ))),
        }
    }

    /// Pauses a `Queued` or `InProgress` download.
    pub fn pause(&mut self, id: DownloadId) -> Result<(), FeatureError> {
        let item = self.get_mut_or_err(id)?;
        match item.state {
            DownloadState::Queued | DownloadState::InProgress => {
                item.state = DownloadState::Paused;
                Ok(())
            }
            _ => Err(FeatureError::InvalidState(format!(
                "cannot pause download {} in state {:?}",
                id.get(),
                item.state
            ))),
        }
    }

    /// Resumes a `Paused` download back to `InProgress`.
    pub fn resume(&mut self, id: DownloadId) -> Result<(), FeatureError> {
        let item = self.get_mut_or_err(id)?;
        match item.state {
            DownloadState::Paused => {
                item.state = DownloadState::InProgress;
                Ok(())
            }
            _ => Err(FeatureError::InvalidState(format!(
                "cannot resume download {} in state {:?}",
                id.get(),
                item.state
            ))),
        }
    }

    /// Cancels an active (`Queued`, `InProgress`, or `Paused`) download.
    pub fn cancel(&mut self, id: DownloadId) -> Result<(), FeatureError> {
        let item = self.get_mut_or_err(id)?;
        if item.is_active() {
            item.state = DownloadState::Cancelled;
            Ok(())
        } else {
            Err(FeatureError::InvalidState(format!(
                "cannot cancel download {} in state {:?}",
                id.get(),
                item.state
            )))
        }
    }

    /// Marks an active (`Queued`, `InProgress`, or `Paused`) download as `Failed`.
    pub fn fail(&mut self, id: DownloadId, reason: impl Into<String>) -> Result<(), FeatureError> {
        let item = self.get_mut_or_err(id)?;
        if item.is_active() {
            item.state = DownloadState::Failed(reason.into());
            Ok(())
        } else {
            Err(FeatureError::InvalidState(format!(
                "cannot fail download {} in state {:?}",
                id.get(),
                item.state
            )))
        }
    }

    /// Retries a `Cancelled` or `Failed` download, resetting it to `Queued`.
    pub fn retry(&mut self, id: DownloadId, restarted_at_secs: i64) -> Result<(), FeatureError> {
        let item = self.get_mut_or_err(id)?;
        match item.state {
            DownloadState::Cancelled | DownloadState::Failed(_) => {
                item.state = DownloadState::Queued;
                item.bytes_received = 0;
                item.started_at_secs = restarted_at_secs;
                item.completed_at_secs = None;
                Ok(())
            }
            _ => Err(FeatureError::InvalidState(format!(
                "cannot retry download {} in state {:?}",
                id.get(),
                item.state
            ))),
        }
    }

    /// Removes and returns the download with the given [`DownloadId`].
    pub fn remove(&mut self, id: DownloadId) -> Result<DownloadItem, FeatureError> {
        let pos = self
            .items
            .iter()
            .position(|item| item.id == id)
            .ok_or_else(|| FeatureError::NotFound(format!("download {} not found", id.get())))?;
        Ok(self.items.remove(pos))
    }

    /// Removes all `Completed`, `Cancelled`, and `Failed` downloads and returns the count removed.
    pub fn clear_completed(&mut self) -> usize {
        let before = self.items.len();
        self.items.retain(DownloadItem::is_active);
        before - self.items.len()
    }

    /// Purges all downloads belonging to `ProfileMode::Incognito` and returns the count removed.
    pub fn purge_incognito_downloads(&mut self) -> usize {
        let before = self.items.len();
        self.items
            .retain(|item| item.profile != ProfileMode::Incognito);
        before - self.items.len()
    }

    /// Returns an immutable reference to the download with the given [`DownloadId`], if present.
    pub fn get(&self, id: DownloadId) -> Option<&DownloadItem> {
        self.items.iter().find(|item| item.id == id)
    }

    /// Returns a slice of all tracked downloads.
    pub fn list_all(&self) -> &[DownloadItem] {
        &self.items
    }

    /// Returns references to all currently active (`Queued`, `InProgress`, or `Paused`) downloads.
    pub fn active_downloads(&self) -> Vec<&DownloadItem> {
        self.items.iter().filter(|item| item.is_active()).collect()
    }

    fn get_mut_or_err(&mut self, id: DownloadId) -> Result<&mut DownloadItem, FeatureError> {
        self.items
            .iter_mut()
            .find(|item| item.id == id)
            .ok_or_else(|| FeatureError::NotFound(format!("download {} not found", id.get())))
    }

    fn clear_inactive_in_range(&mut self, range: TimeRange, now_secs: i64) -> usize {
        let before = self.items.len();
        self.items.retain(|item| {
            if item.is_active() {
                return true;
            }
            let ts = item.completed_at_secs.unwrap_or(item.started_at_secs);
            !range.contains(ts, now_secs)
        });
        before - self.items.len()
    }
}

// ============================================================================
// Section 5A.8 — Local Browsing History & Clear Browsing Data
// ============================================================================

/// A deduplicated local browsing history entry for a `Normal` profile visit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryItem {
    /// Visited `URL`.
    pub url: String,
    /// Document title recorded on the most recent visit.
    pub title: String,
    /// Total number of recorded visits to this `URL`.
    pub visit_count: u32,
    /// Unix timestamp in seconds of the most recent visit.
    pub visited_at_secs: i64,
}

/// Time window selector used for history deletion and Clear Browsing Data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeRange {
    /// Past 60 minutes (`3,600` seconds).
    LastHour,
    /// Past 24 hours (`86,400` seconds).
    Last24Hours,
    /// Past 7 days (`604,800` seconds).
    Last7Days,
    /// Past 30 days (`2,592,000` seconds).
    Last30Days,
    /// Entire recorded history without time bounds.
    AllTime,
    /// Inclusive custom Unix timestamp range `[start_secs, end_secs]`.
    Custom {
        /// Inclusive start timestamp in seconds.
        start_secs: i64,
        /// Inclusive end timestamp in seconds.
        end_secs: i64,
    },
}

impl TimeRange {
    /// Returns `true` if `timestamp_secs` falls within this [`TimeRange`] relative to `now_secs`.
    pub fn contains(&self, timestamp_secs: i64, now_secs: i64) -> bool {
        match *self {
            Self::LastHour => {
                timestamp_secs >= now_secs.saturating_sub(3_600) && timestamp_secs <= now_secs
            }
            Self::Last24Hours => {
                timestamp_secs >= now_secs.saturating_sub(86_400) && timestamp_secs <= now_secs
            }
            Self::Last7Days => {
                timestamp_secs >= now_secs.saturating_sub(604_800) && timestamp_secs <= now_secs
            }
            Self::Last30Days => {
                timestamp_secs >= now_secs.saturating_sub(2_592_000) && timestamp_secs <= now_secs
            }
            Self::AllTime => true,
            Self::Custom {
                start_secs,
                end_secs,
            } => timestamp_secs >= start_secs && timestamp_secs <= end_secs,
        }
    }
}

/// Categories of local browsing data targeted by a [`ClearDataRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct ClearDataScope {
    /// Clear matching entries from [`HistoryManager`].
    pub history: bool,
    /// Clear matching inactive downloads from [`DownloadManager`].
    pub downloads: bool,
    /// Signal that HTTP disk and in-memory caches should be cleared.
    pub cache: bool,
    /// Signal that cookies and site storage should be cleared.
    pub cookies_and_site_data: bool,
}

impl ClearDataScope {
    /// Returns a [`ClearDataScope`] with all categories enabled.
    pub const fn all() -> Self {
        Self {
            history: true,
            downloads: true,
            cache: true,
            cookies_and_site_data: true,
        }
    }
}

/// Request parameters for [`HistoryManager::clear_browsing_data`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClearDataRequest {
    /// Time window to apply when clearing history and downloads.
    pub range: TimeRange,
    /// Categories of browsing data to clear.
    pub scope: ClearDataScope,
}

/// Summary report returned by [`HistoryManager::clear_browsing_data`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClearDataReport {
    /// Number of history entries removed.
    pub removed_history_entries: usize,
    /// Number of inactive download entries removed.
    pub removed_downloads: usize,
    /// Whether cache clearing was requested.
    pub cleared_cache: bool,
    /// Whether cookies and site data clearing was requested.
    pub cleared_cookies: bool,
}

/// Manages local browsing history with zero `Incognito` persistence.
#[derive(Debug, Clone, Default)]
pub struct HistoryManager {
    entries: Vec<HistoryItem>,
}

impl HistoryManager {
    /// Creates an empty [`HistoryManager`].
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Records a page visit if `profile` is `ProfileMode::Normal`.
    ///
    /// Returns `Ok(false)` and records nothing when `profile == ProfileMode::Incognito`.
    /// Rejects empty or `chrome://` `URL`s. Deduplicates `Normal` visits by `URL`,
    /// incrementing `visit_count` and updating `title` and `visited_at_secs`.
    pub fn record_visit(
        &mut self,
        profile: ProfileMode,
        url: impl Into<String>,
        title: impl Into<String>,
        visited_at_secs: i64,
    ) -> Result<bool, FeatureError> {
        let valid_url = validate_external_url(&url.into())?;
        if profile == ProfileMode::Incognito {
            return Ok(false);
        }

        let title_str = title.into();
        if let Some(existing) = self.entries.iter_mut().find(|item| item.url == valid_url) {
            existing.visit_count = existing.visit_count.saturating_add(1);
            existing.title = title_str;
            existing.visited_at_secs = visited_at_secs;
        } else {
            self.entries.push(HistoryItem {
                url: valid_url,
                title: title_str,
                visit_count: 1,
                visited_at_secs,
            });
        }

        Ok(true)
    }

    /// Performs a case-insensitive search over `title` and `url`, ordered most-recent first.
    pub fn search(&self, query: &str, limit: usize) -> Vec<&HistoryItem> {
        if limit == 0 {
            return Vec::new();
        }
        let needle = query.trim().to_ascii_lowercase();
        let mut matches: Vec<&HistoryItem> = self
            .entries
            .iter()
            .filter(|item| {
                needle.is_empty()
                    || item.title.to_ascii_lowercase().contains(&needle)
                    || item.url.to_ascii_lowercase().contains(&needle)
            })
            .collect();
        matches.sort_by_key(|item| std::cmp::Reverse(item.visited_at_secs));
        matches.truncate(limit);
        matches
    }

    /// Returns up to `limit` history entries ordered most-recent first.
    pub fn recent(&self, limit: usize) -> Vec<&HistoryItem> {
        if limit == 0 {
            return Vec::new();
        }
        let mut items: Vec<&HistoryItem> = self.entries.iter().collect();
        items.sort_by_key(|item| std::cmp::Reverse(item.visited_at_secs));
        items.truncate(limit);
        items
    }

    /// Deletes the history entry matching `url`, returning `true` if one was removed.
    pub fn delete_url(&mut self, url: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|item| item.url != url);
        self.entries.len() != before
    }

    /// Deletes all history entries whose `visited_at_secs` falls within `range` relative to `now_secs`.
    pub fn delete_range(&mut self, range: TimeRange, now_secs: i64) -> usize {
        let before = self.entries.len();
        self.entries
            .retain(|item| !range.contains(item.visited_at_secs, now_secs));
        before - self.entries.len()
    }

    /// Clears all history entries and returns the count removed.
    pub fn clear_all(&mut self) -> usize {
        let count = self.entries.len();
        self.entries.clear();
        count
    }

    /// Returns the number of deduplicated history entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no history entries are stored.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Exports all stored history entries as [`HistoryRecord`] values for `petal-storage`.
    pub fn to_history_records(&self) -> Vec<HistoryRecord> {
        self.entries
            .iter()
            .map(|item| HistoryRecord {
                url: item.url.clone(),
                title: item.title.clone(),
                visited_at_secs: item.visited_at_secs,
            })
            .collect()
    }

    /// Clears browsing data according to `request`, optionally pruning inactive downloads.
    pub fn clear_browsing_data(
        &mut self,
        request: ClearDataRequest,
        now_secs: i64,
        downloads: Option<&mut DownloadManager>,
    ) -> ClearDataReport {
        let removed_history_entries = if request.scope.history {
            self.delete_range(request.range, now_secs)
        } else {
            0
        };

        let removed_downloads = if request.scope.downloads {
            downloads.map_or(0, |manager| {
                manager.clear_inactive_in_range(request.range, now_secs)
            })
        } else {
            0
        };

        ClearDataReport {
            removed_history_entries,
            removed_downloads,
            cleared_cache: request.scope.cache,
            cleared_cookies: request.scope.cookies_and_site_data,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_filename_strips_traversal_and_forbidden_chars() {
        assert_eq!(sanitize_filename("report.pdf"), "report.pdf");
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(
            sanitize_filename("C:\\Users\\alice\\Downloads\\my<file>:1?.zip"),
            "myfile1.zip"
        );
        assert_eq!(sanitize_filename("hello\x00\nworld.txt"), "helloworld.txt");
        assert_eq!(sanitize_filename("foo..bar.txt"), "foobar.txt");
        assert_eq!(sanitize_filename(".."), "download");
        assert_eq!(sanitize_filename("."), "download");
        assert_eq!(sanitize_filename("   "), "download");
        assert_eq!(sanitize_filename("<>:\"/\\|?*"), "download");
        assert_eq!(sanitize_filename("trailing..."), "trailing");
    }

    #[test]
    fn download_lifecycle_progress_and_auto_complete() {
        let mut mgr = DownloadManager::new();
        let id = mgr
            .start_download(
                ProfileMode::Normal,
                "https://example.com/archive.tar.gz",
                "../archive.tar.gz",
                "/tmp/downloads/",
                "application/gzip",
                Some(1_000),
                100,
            )
            .expect("valid download");

        let item = mgr.get(id).expect("download exists");
        assert_eq!(item.filename, "archive.tar.gz");
        assert_eq!(item.target_path, "/tmp/downloads/archive.tar.gz");
        assert_eq!(item.state, DownloadState::Queued);
        assert_eq!(item.progress_percent(), Some(0));
        assert!(item.is_active());

        mgr.update_progress(id, 500, None, 110)
            .expect("progress update");
        let item = mgr.get(id).expect("download exists");
        assert_eq!(item.state, DownloadState::InProgress);
        assert_eq!(item.progress_percent(), Some(50));

        // Reject decreasing bytes_received.
        let err = mgr
            .update_progress(id, 400, None, 115)
            .expect_err("decreasing bytes must fail");
        assert!(matches!(err, FeatureError::InvalidArgument(_)));

        // Auto-complete when bytes_received >= total_bytes.
        mgr.update_progress(id, 1_000, None, 120)
            .expect("auto complete");
        let item = mgr.get(id).expect("download exists");
        assert_eq!(item.state, DownloadState::Completed);
        assert_eq!(item.completed_at_secs, Some(120));
        assert_eq!(item.progress_percent(), Some(100));
        assert!(!item.is_active());
    }

    #[test]
    fn download_progress_percent_handles_large_u64_without_overflow() {
        let mut mgr = DownloadManager::new();
        let large_total = u64::MAX - 1;
        let half = large_total / 2;
        let id = mgr
            .start_download(
                ProfileMode::Normal,
                "https://example.com/huge.iso",
                "huge.iso",
                "/downloads",
                "application/octet-stream",
                Some(large_total),
                1,
            )
            .expect("valid");
        mgr.update_progress(id, half, None, 2).expect("progress");
        let item = mgr.get(id).expect("exists");
        assert_eq!(item.progress_percent(), Some(50));
    }

    #[test]
    fn download_pause_resume_cancel_fail_retry_and_remove() {
        let mut mgr = DownloadManager::new();
        let id = mgr
            .start_download(
                ProfileMode::Normal,
                "https://example.com/file.bin",
                "file.bin",
                "",
                "application/octet-stream",
                None,
                10,
            )
            .expect("start");

        assert!(mgr.resume(id).is_err());
        mgr.pause(id).expect("pause queued");
        assert_eq!(mgr.get(id).expect("exists").state, DownloadState::Paused);
        assert!(mgr.get(id).expect("exists").is_active());

        mgr.resume(id).expect("resume paused");
        assert_eq!(
            mgr.get(id).expect("exists").state,
            DownloadState::InProgress
        );

        mgr.fail(id, "network reset").expect("fail");
        assert_eq!(
            mgr.get(id).expect("exists").state,
            DownloadState::Failed("network reset".to_owned())
        );
        assert!(!mgr.get(id).expect("exists").is_active());

        mgr.retry(id, 50).expect("retry failed");
        let item = mgr.get(id).expect("exists");
        assert_eq!(item.state, DownloadState::Queued);
        assert_eq!(item.bytes_received, 0);
        assert_eq!(item.started_at_secs, 50);

        mgr.cancel(id).expect("cancel");
        assert_eq!(mgr.get(id).expect("exists").state, DownloadState::Cancelled);
        mgr.retry(id, 60).expect("retry cancelled");
        mgr.complete(id, 70).expect("complete");
        assert!(mgr.retry(id, 80).is_err());

        let removed = mgr.remove(id).expect("remove");
        assert_eq!(removed.id, id);
        assert!(mgr.list_all().is_empty());
    }

    #[test]
    fn download_rejects_empty_and_chrome_urls() {
        let mut mgr = DownloadManager::new();
        assert!(matches!(
            mgr.start_download(
                ProfileMode::Normal,
                "   ",
                "a.txt",
                "",
                "text/plain",
                None,
                0
            ),
            Err(FeatureError::InvalidArgument(_))
        ));
        assert!(matches!(
            mgr.start_download(
                ProfileMode::Normal,
                "chrome://settings",
                "a.txt",
                "",
                "text/plain",
                None,
                0
            ),
            Err(FeatureError::InvalidArgument(_))
        ));
    }

    #[test]
    fn download_clear_completed_and_purge_incognito() {
        let mut mgr = DownloadManager::new();
        let d1 = mgr
            .start_download(
                ProfileMode::Normal,
                "https://example.com/1",
                "1.bin",
                "",
                "application/octet-stream",
                Some(10),
                1,
            )
            .expect("d1");
        let d2 = mgr
            .start_download(
                ProfileMode::Incognito,
                "https://example.com/2",
                "2.bin",
                "",
                "application/octet-stream",
                Some(10),
                2,
            )
            .expect("d2");
        let d3 = mgr
            .start_download(
                ProfileMode::Normal,
                "https://example.com/3",
                "3.bin",
                "",
                "application/octet-stream",
                Some(10),
                3,
            )
            .expect("d3");

        mgr.complete(d1, 5).expect("complete d1");
        assert_eq!(mgr.active_downloads().len(), 2);

        assert_eq!(mgr.purge_incognito_downloads(), 1);
        assert!(mgr.get(d2).is_none());

        assert_eq!(mgr.clear_completed(), 1);
        assert!(mgr.get(d1).is_none());
        assert!(mgr.get(d3).is_some());
    }

    #[test]
    fn history_ignores_incognito_and_deduplicates_normal_visits() {
        let mut hist = HistoryManager::new();
        let inc = hist
            .record_visit(
                ProfileMode::Incognito,
                "https://secret.example.com",
                "Secret",
                100,
            )
            .expect("incognito returns Ok(false)");
        assert!(!inc);
        assert!(hist.is_empty());

        assert!(
            hist.record_visit(ProfileMode::Normal, "https://rust-lang.org", "Rust", 200)
                .expect("normal visit")
        );
        assert!(
            hist.record_visit(
                ProfileMode::Normal,
                "https://rust-lang.org",
                "Rust Programming Language",
                300
            )
            .expect("duplicate visit")
        );
        assert_eq!(hist.len(), 1);
        let recent = hist.recent(10);
        assert_eq!(recent[0].visit_count, 2);
        assert_eq!(recent[0].title, "Rust Programming Language");
        assert_eq!(recent[0].visited_at_secs, 300);

        let records = hist.to_history_records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].url, "https://rust-lang.org");
    }

    #[test]
    fn history_rejects_empty_and_chrome_urls() {
        let mut hist = HistoryManager::new();
        assert!(matches!(
            hist.record_visit(ProfileMode::Normal, "", "Empty", 10),
            Err(FeatureError::InvalidArgument(_))
        ));
        assert!(matches!(
            hist.record_visit(ProfileMode::Normal, "CHROME://flags", "Flags", 10),
            Err(FeatureError::InvalidArgument(_))
        ));
    }

    #[test]
    fn history_search_recent_and_deletions() {
        let mut hist = HistoryManager::new();
        hist.record_visit(ProfileMode::Normal, "https://a.example", "Alpha Page", 100)
            .expect("a");
        hist.record_visit(ProfileMode::Normal, "https://b.example", "Beta Docs", 300)
            .expect("b");
        hist.record_visit(ProfileMode::Normal, "https://c.example", "Gamma alpha", 200)
            .expect("c");

        let found = hist.search("ALPHA", 10);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].url, "https://c.example");
        assert_eq!(found[1].url, "https://a.example");

        assert!(hist.delete_url("https://c.example"));
        assert!(!hist.delete_url("https://missing.example"));
        assert_eq!(hist.len(), 2);

        assert_eq!(hist.clear_all(), 2);
        assert!(hist.is_empty());
    }

    #[test]
    fn time_range_and_clear_browsing_data() {
        let now = 10_000_000;
        assert!(TimeRange::LastHour.contains(now - 3_600, now));
        assert!(!TimeRange::LastHour.contains(now - 3_601, now));
        assert!(TimeRange::Last24Hours.contains(now - 86_400, now));
        assert!(TimeRange::Last7Days.contains(now - 604_800, now));
        assert!(TimeRange::Last30Days.contains(now - 2_592_000, now));
        assert!(TimeRange::AllTime.contains(0, now));
        assert!(
            TimeRange::Custom {
                start_secs: 100,
                end_secs: 200
            }
            .contains(150, now)
        );

        let mut hist = HistoryManager::new();
        hist.record_visit(
            ProfileMode::Normal,
            "https://old.example",
            "Old",
            now - 10_000,
        )
        .expect("old");
        hist.record_visit(
            ProfileMode::Normal,
            "https://recent.example",
            "Recent",
            now - 600,
        )
        .expect("recent");

        let mut dl = DownloadManager::new();
        let d_recent = dl
            .start_download(
                ProfileMode::Normal,
                "https://recent.example/a.zip",
                "a.zip",
                "",
                "application/zip",
                Some(10),
                now - 500,
            )
            .expect("d_recent");
        dl.complete(d_recent, now - 400).expect("complete");

        let d_active = dl
            .start_download(
                ProfileMode::Normal,
                "https://recent.example/b.zip",
                "b.zip",
                "",
                "application/zip",
                Some(100),
                now - 300,
            )
            .expect("d_active");

        let report = hist.clear_browsing_data(
            ClearDataRequest {
                range: TimeRange::LastHour,
                scope: ClearDataScope::all(),
            },
            now,
            Some(&mut dl),
        );

        assert_eq!(report.removed_history_entries, 1);
        assert_eq!(report.removed_downloads, 1);
        assert!(report.cleared_cache);
        assert!(report.cleared_cookies);
        assert_eq!(hist.len(), 1);
        assert!(dl.get(d_recent).is_none());
        assert!(dl.get(d_active).is_some());
    }
}
