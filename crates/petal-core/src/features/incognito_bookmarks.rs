//! Sections 5A.3 & 5A.4: Off-the-record `Incognito` sessions and local bookmarks management.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::features::{FeatureError, INCOGNITO_RAM_CACHE_MAX_BYTES};
use crate::{
    BloatFeature, BookmarkRecord, ProfileMode, StorageError, TabId, ensure_feature_allowed,
};

// ---------------------------------------------------------------------------
// Section 5A.3 — Off-the-record Incognito mode
// ---------------------------------------------------------------------------

/// Unique opaque identifier for an off-the-record `Incognito` session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IncognitoSessionId(pub u64);

impl IncognitoSessionId {
    /// Creates a new [`IncognitoSessionId`] from a raw numeric identifier.
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the underlying numeric session identifier.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Constitutional isolation and memory budget policy for `Incognito` sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IncognitoPolicy {
    /// Hard in-memory HTTP cache ceiling in bytes (never exceeds `16 MiB`).
    pub ram_cache_cap_bytes: usize,
    /// Whether all persistent disk writes are strictly blocked.
    pub block_disk_writes: bool,
    /// Whether all ephemeral session state is wiped immediately on close.
    pub wipe_on_close: bool,
}

impl IncognitoPolicy {
    /// Constructs an [`IncognitoPolicy`] enforcing the `16 MiB` RAM cache ceiling.
    pub fn new(ram_cache_cap_bytes: usize) -> Result<Self, FeatureError> {
        if ram_cache_cap_bytes > INCOGNITO_RAM_CACHE_MAX_BYTES {
            return Err(FeatureError::MemoryBudgetExceeded {
                requested_bytes: ram_cache_cap_bytes,
                limit_bytes: INCOGNITO_RAM_CACHE_MAX_BYTES,
            });
        }
        Ok(Self {
            ram_cache_cap_bytes,
            block_disk_writes: true,
            wipe_on_close: true,
        })
    }
}

impl Default for IncognitoPolicy {
    fn default() -> Self {
        Self {
            ram_cache_cap_bytes: INCOGNITO_RAM_CACHE_MAX_BYTES,
            block_disk_writes: true,
            wipe_on_close: true,
        }
    }
}

/// Summary of ephemeral resources wiped when an `Incognito` session closes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncognitoWipeReport {
    /// Identifier of the closed `Incognito` session.
    pub session_id: IncognitoSessionId,
    /// [`TabId`] handles that were attached to the session at close time.
    pub closed_tabs: Vec<TabId>,
    /// Number of ephemeral cookie entries purged from memory.
    pub cleared_cookie_entries: usize,
    /// Number of ephemeral storage entries purged from memory.
    pub cleared_storage_entries: usize,
    /// RAM cache bytes reclaimed on session close.
    pub reclaimed_ram_cache_bytes: usize,
}

/// Ephemeral in-memory state for a single off-the-record `Incognito` session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncognitoSession {
    id: IncognitoSessionId,
    tabs: Vec<TabId>,
    ram_cache_used_bytes: usize,
    ram_cache_cap_bytes: usize,
    cookies: BTreeMap<(String, String), String>,
    storage: BTreeMap<(String, String), String>,
}

impl IncognitoSession {
    /// Returns the [`IncognitoSessionId`] of this session.
    pub const fn id(&self) -> IncognitoSessionId {
        self.id
    }

    /// Returns the slice of [`TabId`] handles currently attached to this session.
    pub fn tabs(&self) -> &[TabId] {
        &self.tabs
    }

    /// Returns the current RAM cache consumption in bytes for this session.
    pub const fn ram_cache_used_bytes(&self) -> usize {
        self.ram_cache_used_bytes
    }

    /// Returns the enforced RAM cache ceiling in bytes for this session.
    pub const fn ram_cache_cap_bytes(&self) -> usize {
        self.ram_cache_cap_bytes
    }

    /// Returns the number of ephemeral cookies held in this session.
    pub fn cookie_count(&self) -> usize {
        self.cookies.len()
    }

    /// Returns the number of ephemeral origin-storage entries held in this session.
    pub fn storage_entry_count(&self) -> usize {
        self.storage.len()
    }
}

/// Controller managing isolated, memory-capped `Incognito` sessions with zero disk writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncognitoManager {
    policy: IncognitoPolicy,
    next_session_id: u64,
    sessions: BTreeMap<IncognitoSessionId, IncognitoSession>,
}

impl IncognitoManager {
    /// Creates a new [`IncognitoManager`] governed by `policy`.
    pub const fn new(policy: IncognitoPolicy) -> Self {
        Self {
            policy,
            next_session_id: 1,
            sessions: BTreeMap::new(),
        }
    }

    /// Returns the active [`IncognitoPolicy`].
    pub const fn policy(&self) -> &IncognitoPolicy {
        &self.policy
    }

    /// Opens a fresh off-the-record `Incognito` session and returns its [`IncognitoSessionId`].
    pub fn open_session(&mut self) -> IncognitoSessionId {
        let id = IncognitoSessionId::new(self.next_session_id);
        self.next_session_id = self.next_session_id.saturating_add(1);
        let session = IncognitoSession {
            id,
            tabs: Vec::new(),
            ram_cache_used_bytes: 0,
            ram_cache_cap_bytes: self.policy.ram_cache_cap_bytes,
            cookies: BTreeMap::new(),
            storage: BTreeMap::new(),
        };
        self.sessions.insert(id, session);
        id
    }

    /// Attaches a [`TabId`] to an active `Incognito` session.
    pub fn attach_tab(
        &mut self,
        session_id: IncognitoSessionId,
        tab_id: TabId,
    ) -> Result<(), FeatureError> {
        let session = self.session_mut(session_id)?;
        if !session.tabs.contains(&tab_id) {
            session.tabs.push(tab_id);
        }
        Ok(())
    }

    /// Detaches a [`TabId`] from an active `Incognito` session, returning whether it was present.
    pub fn detach_tab(
        &mut self,
        session_id: IncognitoSessionId,
        tab_id: TabId,
    ) -> Result<bool, FeatureError> {
        let session = self.session_mut(session_id)?;
        if let Some(pos) = session.tabs.iter().position(|id| *id == tab_id) {
            session.tabs.remove(pos);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Stores an ephemeral cookie in memory for `host` and `key` inside `session_id`.
    pub fn set_ephemeral_cookie(
        &mut self,
        session_id: IncognitoSessionId,
        host: impl Into<String>,
        key: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<(), FeatureError> {
        let host_norm = normalize_scope_key(&host.into(), "cookie host")?;
        let key_norm = normalize_item_key(&key.into(), "cookie key")?;
        let session = self.session_mut(session_id)?;
        session.cookies.insert((host_norm, key_norm), value.into());
        Ok(())
    }

    /// Reads an ephemeral cookie from `session_id` for `host` and `key`.
    pub fn get_ephemeral_cookie(
        &self,
        session_id: IncognitoSessionId,
        host: &str,
        key: &str,
    ) -> Result<Option<&str>, FeatureError> {
        let session = self.session_ref(session_id)?;
        let host_norm = host.trim().to_ascii_lowercase();
        let key_norm = key.trim().to_owned();
        Ok(session
            .cookies
            .get(&(host_norm, key_norm))
            .map(String::as_str))
    }

    /// Stores an ephemeral origin-storage entry in memory inside `session_id`.
    pub fn set_ephemeral_storage(
        &mut self,
        session_id: IncognitoSessionId,
        origin: impl Into<String>,
        key: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<(), FeatureError> {
        let origin_norm = normalize_scope_key(&origin.into(), "storage origin")?;
        let key_norm = normalize_item_key(&key.into(), "storage key")?;
        let session = self.session_mut(session_id)?;
        session
            .storage
            .insert((origin_norm, key_norm), value.into());
        Ok(())
    }

    /// Reads an ephemeral origin-storage entry from `session_id`.
    pub fn get_ephemeral_storage(
        &self,
        session_id: IncognitoSessionId,
        origin: &str,
        key: &str,
    ) -> Result<Option<&str>, FeatureError> {
        let session = self.session_ref(session_id)?;
        let origin_norm = origin.trim().to_ascii_lowercase();
        let key_norm = key.trim().to_owned();
        Ok(session
            .storage
            .get(&(origin_norm, key_norm))
            .map(String::as_str))
    }

    /// Allocates `bytes` from the session's `16 MiB` RAM cache budget.
    pub fn allocate_ram_cache_bytes(
        &mut self,
        session_id: IncognitoSessionId,
        bytes: usize,
    ) -> Result<usize, FeatureError> {
        let session = self.session_mut(session_id)?;
        let Some(new_total) = session.ram_cache_used_bytes.checked_add(bytes) else {
            return Err(FeatureError::MemoryBudgetExceeded {
                requested_bytes: usize::MAX,
                limit_bytes: session.ram_cache_cap_bytes,
            });
        };
        if new_total > session.ram_cache_cap_bytes {
            return Err(FeatureError::MemoryBudgetExceeded {
                requested_bytes: new_total,
                limit_bytes: session.ram_cache_cap_bytes,
            });
        }
        session.ram_cache_used_bytes = new_total;
        Ok(new_total)
    }

    /// Rejects any persistent disk write attempt when running in [`ProfileMode::Incognito`].
    pub fn assert_disk_write_blocked(profile: ProfileMode) -> Result<(), FeatureError> {
        match profile {
            ProfileMode::Incognito => Err(FeatureError::IncognitoIsolationViolation(
                "disk writes are strictly forbidden in Incognito mode".to_owned(),
            )),
            ProfileMode::Normal => Ok(()),
        }
    }

    /// Closes `session_id` and wipes all ephemeral tabs, cookies, storage, and RAM cache.
    pub fn close_session(
        &mut self,
        session_id: IncognitoSessionId,
    ) -> Result<IncognitoWipeReport, FeatureError> {
        let mut session = self.sessions.remove(&session_id).ok_or_else(|| {
            FeatureError::NotFound(format!("Incognito session {} not found", session_id.get()))
        })?;
        Ok(wipe_session(&mut session))
    }

    /// Closes and wipes every active `Incognito` session, returning all wipe reports.
    pub fn close_all_sessions(&mut self) -> Vec<IncognitoWipeReport> {
        let mut reports = Vec::with_capacity(self.sessions.len());
        let ids: Vec<IncognitoSessionId> = self.sessions.keys().copied().collect();
        for id in ids {
            if let Some(mut session) = self.sessions.remove(&id) {
                reports.push(wipe_session(&mut session));
            }
        }
        reports
    }

    /// Returns the number of currently active `Incognito` sessions.
    pub fn active_session_count(&self) -> usize {
        self.sessions.len()
    }

    /// Returns an immutable reference to an active `Incognito` session by ID.
    pub fn get_session(&self, session_id: IncognitoSessionId) -> Option<&IncognitoSession> {
        self.sessions.get(&session_id)
    }

    fn session_ref(
        &self,
        session_id: IncognitoSessionId,
    ) -> Result<&IncognitoSession, FeatureError> {
        self.sessions.get(&session_id).ok_or_else(|| {
            FeatureError::NotFound(format!("Incognito session {} not found", session_id.get()))
        })
    }

    fn session_mut(
        &mut self,
        session_id: IncognitoSessionId,
    ) -> Result<&mut IncognitoSession, FeatureError> {
        self.sessions.get_mut(&session_id).ok_or_else(|| {
            FeatureError::NotFound(format!("Incognito session {} not found", session_id.get()))
        })
    }
}

impl Default for IncognitoManager {
    fn default() -> Self {
        Self::new(IncognitoPolicy::default())
    }
}

fn wipe_session(session: &mut IncognitoSession) -> IncognitoWipeReport {
    let closed_tabs = std::mem::take(&mut session.tabs);
    let cleared_cookie_entries = session.cookies.len();
    session.cookies.clear();
    let cleared_storage_entries = session.storage.len();
    session.storage.clear();
    let reclaimed_ram_cache_bytes = session.ram_cache_used_bytes;
    session.ram_cache_used_bytes = 0;

    IncognitoWipeReport {
        session_id: session.id,
        closed_tabs,
        cleared_cookie_entries,
        cleared_storage_entries,
        reclaimed_ram_cache_bytes,
    }
}

fn normalize_scope_key(raw: &str, label: &str) -> Result<String, FeatureError> {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Err(FeatureError::InvalidArgument(format!(
            "{label} cannot be empty"
        )));
    }
    Ok(normalized)
}

fn normalize_item_key(raw: &str, label: &str) -> Result<String, FeatureError> {
    let normalized = raw.trim().to_owned();
    if normalized.is_empty() {
        return Err(FeatureError::InvalidArgument(format!(
            "{label} cannot be empty"
        )));
    }
    Ok(normalized)
}

// ---------------------------------------------------------------------------
// Section 5A.4 — Local Bookmarks (CRUD, Folders, Search, HTML/JSON Export/Import)
// ---------------------------------------------------------------------------

/// Unique opaque identifier for a local bookmark entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BookmarkId(pub u64);

impl BookmarkId {
    /// Creates a new [`BookmarkId`] from a raw numeric identifier.
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the underlying numeric bookmark identifier.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Folder grouping of [`BookmarkRecord`] items returned by [`BookmarkManager::folder_tree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookmarkFolderNode {
    /// Normalized folder path (empty string represents the root folder).
    pub folder: String,
    /// Bookmarks belonging directly to `folder`.
    pub items: Vec<BookmarkRecord>,
}

/// Normalizes a bookmark folder path by trimming whitespace, converting `\` to `/`,
/// collapsing repeated `/`, and stripping leading/trailing `/`.
pub fn normalize_folder_path(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    let mut parts = Vec::new();
    for segment in replaced.split('/') {
        let trimmed = segment.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed);
        }
    }
    parts.join("/")
}

/// In-memory local bookmark manager supporting CRUD, folder trees, search, and
/// `Netscape` HTML / `JSON` export and import.
///
/// Cloud synchronization is permanently rejected per Section 5C.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookmarkManager {
    records: Vec<BookmarkRecord>,
    next_id: i64,
}

impl BookmarkManager {
    /// Creates an empty [`BookmarkManager`] with monotonic IDs starting at `1`.
    pub const fn new() -> Self {
        Self {
            records: Vec::new(),
            next_id: 1,
        }
    }

    /// Adds a bookmark or updates the existing record if `url` is already present
    /// (matching the `SQLite` `url TEXT NOT NULL UNIQUE` constraint).
    ///
    /// Rejects empty URLs as well as `chrome://` and `chrome-extension://` schemes.
    pub fn add_bookmark(
        &mut self,
        title: impl Into<String>,
        url: impl Into<String>,
        folder: impl Into<String>,
        created_at_secs: i64,
    ) -> Result<BookmarkRecord, FeatureError> {
        let clean_url = validate_bookmark_url(&url.into())?;
        let clean_title = title.into().trim().to_owned();
        let clean_folder = normalize_folder_path(&folder.into());

        if let Some(existing) = self.records.iter_mut().find(|r| r.url == clean_url) {
            existing.title = clean_title;
            existing.folder = clean_folder;
            existing.created_at_secs = created_at_secs;
            return Ok(existing.clone());
        }

        let record = BookmarkRecord {
            id: self.next_id,
            title: clean_title,
            url: clean_url,
            folder: clean_folder,
            created_at_secs,
        };
        self.next_id = self.next_id.saturating_add(1);
        self.records.push(record.clone());
        Ok(record)
    }

    /// Updates an existing bookmark's `title`, `url`, and `folder` by `id`.
    pub fn update_bookmark(
        &mut self,
        id: i64,
        title: impl Into<String>,
        url: impl Into<String>,
        folder: impl Into<String>,
    ) -> Result<BookmarkRecord, FeatureError> {
        let clean_url = validate_bookmark_url(&url.into())?;
        if self
            .records
            .iter()
            .any(|r| r.id != id && r.url == clean_url)
        {
            return Err(FeatureError::InvalidArgument(format!(
                "bookmark URL already exists: {clean_url}"
            )));
        }

        let clean_title = title.into().trim().to_owned();
        let clean_folder = normalize_folder_path(&folder.into());

        let record = self
            .records
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| FeatureError::NotFound(format!("bookmark {id} not found")))?;
        record.title = clean_title;
        record.url = clean_url;
        record.folder = clean_folder;
        Ok(record.clone())
    }

    /// Removes and returns a bookmark by `id`.
    pub fn remove_bookmark(&mut self, id: i64) -> Result<BookmarkRecord, FeatureError> {
        let pos = self
            .records
            .iter()
            .position(|r| r.id == id)
            .ok_or_else(|| FeatureError::NotFound(format!("bookmark {id} not found")))?;
        Ok(self.records.remove(pos))
    }

    /// Moves an existing bookmark `id` into `folder`.
    pub fn move_to_folder(
        &mut self,
        id: i64,
        folder: impl Into<String>,
    ) -> Result<(), FeatureError> {
        let clean_folder = normalize_folder_path(&folder.into());
        let record = self
            .records
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| FeatureError::NotFound(format!("bookmark {id} not found")))?;
        record.folder = clean_folder;
        Ok(())
    }

    /// Returns a bookmark by `id`, if present.
    pub fn get(&self, id: i64) -> Option<&BookmarkRecord> {
        self.records.iter().find(|r| r.id == id)
    }

    /// Finds a bookmark by exact `url` (after trimming whitespace).
    pub fn find_by_url(&self, url: &str) -> Option<&BookmarkRecord> {
        let trimmed = url.trim();
        self.records.iter().find(|r| r.url == trimmed)
    }

    /// Returns `true` if `url` is currently bookmarked.
    pub fn is_bookmarked(&self, url: &str) -> bool {
        self.find_by_url(url).is_some()
    }

    /// Returns all stored bookmarks in insertion order.
    pub fn list_all(&self) -> &[BookmarkRecord] {
        &self.records
    }

    /// Returns all unique non-empty normalized folder paths in sorted order.
    pub fn list_folders(&self) -> Vec<String> {
        let mut folders = BTreeSet::new();
        for record in &self.records {
            if !record.folder.is_empty() {
                folders.insert(record.folder.clone());
            }
        }
        folders.into_iter().collect()
    }

    /// Returns all bookmarks belonging to `folder` (normalized before matching).
    pub fn bookmarks_in_folder(&self, folder: &str) -> Vec<&BookmarkRecord> {
        let target = normalize_folder_path(folder);
        self.records.iter().filter(|r| r.folder == target).collect()
    }

    /// Builds a sorted folder tree grouping all bookmarks by their normalized folder path.
    pub fn folder_tree(&self) -> Vec<BookmarkFolderNode> {
        let mut grouped: BTreeMap<String, Vec<BookmarkRecord>> = BTreeMap::new();
        for record in &self.records {
            grouped
                .entry(record.folder.clone())
                .or_default()
                .push(record.clone());
        }
        grouped
            .into_iter()
            .map(|(folder, items)| BookmarkFolderNode { folder, items })
            .collect()
    }

    /// Performs a case-insensitive substring search across `title`, `url`, and `folder`.
    pub fn search(&self, query: &str) -> Vec<&BookmarkRecord> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        self.records
            .iter()
            .filter(|r| {
                r.title.to_ascii_lowercase().contains(&needle)
                    || r.url.to_ascii_lowercase().contains(&needle)
                    || r.folder.to_ascii_lowercase().contains(&needle)
            })
            .collect()
    }

    /// Exports all bookmarks in standard `Netscape` Bookmark HTML format.
    pub fn export_netscape_html(&self) -> String {
        let mut out = String::from(
            "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
             <!-- This is an automatically generated file.\n\
                  It will be read and overwritten.\n\
                  DO NOT EDIT! -->\n\
             <META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n\
             <TITLE>Bookmarks</TITLE>\n\
             <H1>Bookmarks</H1>\n\
             <DL><p>\n",
        );

        for node in self.folder_tree() {
            if node.folder.is_empty() {
                for item in &node.items {
                    push_netscape_link(&mut out, item, "    ");
                }
            } else {
                let escaped_folder = html_escape(&node.folder);
                let _ = write!(out, "    <DT><H3>{escaped_folder}</H3>\n    <DL><p>\n");
                for item in &node.items {
                    push_netscape_link(&mut out, item, "        ");
                }
                out.push_str("    </DL><p>\n");
            }
        }

        out.push_str("</DL><p>\n");
        out
    }

    /// Imports bookmarks from a `Netscape` HTML document, returning the number of imported entries.
    pub fn import_netscape_html(&mut self, html: &str) -> Result<usize, FeatureError> {
        if html.trim().is_empty() {
            return Err(FeatureError::InvalidArgument(
                "Netscape HTML payload cannot be empty".to_owned(),
            ));
        }

        let mut folder_stack: Vec<String> = Vec::new();
        let mut pending_folder: Option<String> = None;
        let mut imported = 0usize;
        let mut cursor = 0usize;

        while let Some(rel_lt) = html[cursor..].find('<') {
            let tag_start = cursor + rel_lt;
            let Some(rel_gt) = html[tag_start..].find('>') else {
                break;
            };
            let tag_end = tag_start + rel_gt;
            let tag_inner = html[tag_start + 1..tag_end].trim();
            let upper = tag_inner.to_ascii_uppercase();

            if upper.starts_with("DL") {
                if let Some(name) = pending_folder.take() {
                    folder_stack.push(name);
                } else {
                    folder_stack.push(String::new());
                }
                cursor = tag_end + 1;
            } else if upper.starts_with("/DL") {
                let _ = folder_stack.pop();
                pending_folder = None;
                cursor = tag_end + 1;
            } else if upper.starts_with("H3") {
                let content_start = tag_end + 1;
                if let Some(close_rel) = find_ascii_ci(&html[content_start..], "</H3>") {
                    let raw_folder =
                        html_unescape(html[content_start..content_start + close_rel].trim());
                    pending_folder = Some(raw_folder);
                    cursor = content_start + close_rel + 5;
                } else {
                    cursor = tag_end + 1;
                }
            } else if upper == "A" || upper.starts_with("A ") || upper.starts_with("A\t") {
                let content_start = tag_end + 1;
                if let Some(close_rel) = find_ascii_ci(&html[content_start..], "</A>") {
                    let title =
                        html_unescape(html[content_start..content_start + close_rel].trim());
                    let href = extract_html_attr(tag_inner, "HREF").map(|v| html_unescape(&v));
                    let add_date = extract_html_attr(tag_inner, "ADD_DATE")
                        .and_then(|v| v.trim().parse::<i64>().ok())
                        .unwrap_or(0);

                    if let Some(url) = href {
                        let folder = folder_stack
                            .iter()
                            .filter(|s| !s.is_empty())
                            .cloned()
                            .collect::<Vec<_>>()
                            .join("/");
                        self.add_bookmark(title, url, folder, add_date)?;
                        imported = imported.saturating_add(1);
                    }
                    cursor = content_start + close_rel + 4;
                } else {
                    cursor = tag_end + 1;
                }
            } else {
                cursor = tag_end + 1;
            }
        }

        Ok(imported)
    }

    /// Exports all bookmarks as a `JSON` array of objects.
    pub fn export_json(&self) -> String {
        let mut out = String::from("[");
        for (idx, record) in self.records.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let title = json_escape(&record.title);
            let url = json_escape(&record.url);
            let folder = json_escape(&record.folder);
            let _ = write!(
                out,
                "{{\"id\":{},\"title\":\"{title}\",\"url\":\"{url}\",\"folder\":\"{folder}\",\"created_at_secs\":{}}}",
                record.id, record.created_at_secs
            );
        }
        out.push(']');
        out
    }

    /// Imports bookmarks from a `JSON` array of objects, returning the number of imported entries.
    pub fn import_json(&mut self, json: &str) -> Result<usize, FeatureError> {
        let mut parser = JsonParser::new(json);
        let items = parser.parse_bookmark_array()?;
        let mut imported = 0usize;
        for item in items {
            self.add_bookmark(item.title, item.url, item.folder, item.created_at_secs)?;
            imported = imported.saturating_add(1);
        }
        Ok(imported)
    }

    /// Permanently rejects cloud bookmark synchronization per Section 5C.
    pub fn request_cloud_sync(&self) -> Result<(), FeatureError> {
        ensure_feature_allowed(BloatFeature::CloudSyncOrAccounts)?;
        Ok(())
    }
}

impl Default for BookmarkManager {
    fn default() -> Self {
        Self::new()
    }
}

fn validate_bookmark_url(raw: &str) -> Result<String, FeatureError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FeatureError::InvalidArgument(
            "bookmark URL cannot be empty".to_owned(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("chrome://") || lower.starts_with("chrome-extension://") {
        return Err(FeatureError::InvalidArgument(format!(
            "forbidden bookmark URL scheme: {trimmed}"
        )));
    }
    Ok(trimmed.to_owned())
}

fn push_netscape_link(out: &mut String, item: &BookmarkRecord, indent: &str) {
    let url = html_escape(&item.url);
    let title = html_escape(&item.title);
    let _ = writeln!(
        out,
        "{indent}<DT><A HREF=\"{url}\" ADD_DATE=\"{}\">{title}</A>",
        item.created_at_secs
    );
}

fn html_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn html_unescape(raw: &str) -> String {
    raw.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn find_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    let h_bytes = haystack.as_bytes();
    let n_bytes = needle.as_bytes();
    if n_bytes.is_empty() || h_bytes.len() < n_bytes.len() {
        return None;
    }
    h_bytes
        .windows(n_bytes.len())
        .position(|w| w.eq_ignore_ascii_case(n_bytes))
}

fn extract_html_attr(tag_inner: &str, attr_name: &str) -> Option<String> {
    let bytes = tag_inner.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len() && bytes[i] != b'=' && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let name = &tag_inner[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let slice = &tag_inner[val_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                slice
            } else {
                let val_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                &tag_inner[val_start..i]
            };
            if name.eq_ignore_ascii_case(attr_name) {
                return Some(val.to_owned());
            }
        }
    }
    None
}

fn json_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

struct ParsedBookmarkItem {
    title: String,
    url: String,
    folder: String,
    created_at_secs: i64,
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    const fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn format_err(msg: impl Into<String>) -> FeatureError {
        FeatureError::Storage(StorageError::FormatError(msg.into()))
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), FeatureError> {
        self.skip_ws();
        match self.bytes.get(self.pos).copied() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            Some(other) => Err(Self::format_err(format!(
                "expected '{}' at byte {}, found '{}'",
                expected as char, self.pos, other as char
            ))),
            None => Err(Self::format_err(format!(
                "unexpected end of JSON while expecting '{}'",
                expected as char
            ))),
        }
    }

    fn parse_bookmark_array(&mut self) -> Result<Vec<ParsedBookmarkItem>, FeatureError> {
        self.expect_byte(b'[')?;
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.skip_ws();
            if self.pos != self.bytes.len() {
                return Err(Self::format_err("trailing characters after JSON array"));
            }
            return Ok(items);
        }

        loop {
            items.push(self.parse_bookmark_object()?);
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => {
                    return Err(Self::format_err(format!(
                        "expected ',' or ']' at byte {}",
                        self.pos
                    )));
                }
            }
        }

        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(Self::format_err("trailing characters after JSON array"));
        }
        Ok(items)
    }

    fn parse_bookmark_object(&mut self) -> Result<ParsedBookmarkItem, FeatureError> {
        self.expect_byte(b'{')?;
        let mut title = String::new();
        let mut url: Option<String> = None;
        let mut folder = String::new();
        let mut created_at_secs = 0i64;

        if self.peek() == Some(b'}') {
            return Err(Self::format_err("bookmark JSON object missing 'url'"));
        }

        loop {
            let key = self.parse_string()?;
            self.expect_byte(b':')?;
            match key.as_str() {
                "title" => title = self.parse_string()?,
                "url" => url = Some(self.parse_string()?),
                "folder" => folder = self.parse_string()?,
                "created_at_secs" => created_at_secs = self.parse_i64()?,
                _ => self.skip_value()?,
            }
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => {
                    return Err(Self::format_err(format!(
                        "expected ',' or '}}' at byte {}",
                        self.pos
                    )));
                }
            }
        }

        let Some(url) = url else {
            return Err(Self::format_err("bookmark JSON object missing 'url'"));
        };
        Ok(ParsedBookmarkItem {
            title,
            url,
            folder,
            created_at_secs,
        })
    }

    fn parse_string(&mut self) -> Result<String, FeatureError> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self
                    .bytes
                    .get(self.pos)
                    .ok_or_else(|| Self::format_err("unterminated escape sequence"))?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000c}'),
                    b'u' => {
                        let hex_end = self.pos + 4;
                        let hex_bytes = self
                            .bytes
                            .get(self.pos..hex_end)
                            .ok_or_else(|| Self::format_err("incomplete \\uXXXX escape"))?;
                        let hex_str = std::str::from_utf8(hex_bytes)
                            .map_err(|_| Self::format_err("invalid UTF-8 in \\uXXXX escape"))?;
                        let code = u32::from_str_radix(hex_str, 16)
                            .map_err(|_| Self::format_err("invalid hex in \\uXXXX escape"))?;
                        let ch = char::from_u32(code)
                            .ok_or_else(|| Self::format_err("invalid Unicode scalar"))?;
                        out.push(ch);
                        self.pos = hex_end;
                    }
                    other => {
                        return Err(Self::format_err(format!(
                            "unsupported JSON escape '\\{}'",
                            other as char
                        )));
                    }
                }
            } else {
                let rest = std::str::from_utf8(&self.bytes[self.pos..])
                    .map_err(|_| Self::format_err("invalid UTF-8 in JSON string"))?;
                let ch = rest
                    .chars()
                    .next()
                    .ok_or_else(|| Self::format_err("unexpected end of JSON string"))?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err(Self::format_err("unterminated JSON string"))
    }

    fn parse_i64(&mut self) -> Result<i64, FeatureError> {
        self.skip_ws();
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return Err(Self::format_err(format!(
                "expected integer at byte {start}"
            )));
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| Self::format_err("invalid UTF-8 in integer"))?;
        slice
            .parse::<i64>()
            .map_err(|_| Self::format_err(format!("invalid i64 literal '{slice}'")))
    }

    fn skip_value(&mut self) -> Result<(), FeatureError> {
        match self.peek() {
            Some(b'"') => {
                let _ = self.parse_string()?;
                Ok(())
            }
            Some(b'{') => {
                self.pos += 1;
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    let _ = self.parse_string()?;
                    self.expect_byte(b':')?;
                    self.skip_value()?;
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err(Self::format_err("malformed nested JSON object")),
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_value()?;
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err(Self::format_err("malformed nested JSON array")),
                    }
                }
            }
            Some(b't') if self.bytes[self.pos..].starts_with(b"true") => {
                self.pos += 4;
                Ok(())
            }
            Some(b'f') if self.bytes[self.pos..].starts_with(b"false") => {
                self.pos += 5;
                Ok(())
            }
            Some(b'n') if self.bytes[self.pos..].starts_with(b"null") => {
                self.pos += 4;
                Ok(())
            }
            Some(b'-' | b'0'..=b'9') => {
                let _ = self.parse_i64()?;
                Ok(())
            }
            _ => Err(Self::format_err(format!(
                "unexpected token at byte {}",
                self.pos
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incognito_policy_enforces_16mib_ceiling() {
        let ok = IncognitoPolicy::new(INCOGNITO_RAM_CACHE_MAX_BYTES).unwrap();
        assert_eq!(ok.ram_cache_cap_bytes, 16 * 1024 * 1024);
        assert!(ok.block_disk_writes);
        assert!(ok.wipe_on_close);

        let err = IncognitoPolicy::new(INCOGNITO_RAM_CACHE_MAX_BYTES + 1).unwrap_err();
        assert_eq!(
            err,
            FeatureError::MemoryBudgetExceeded {
                requested_bytes: INCOGNITO_RAM_CACHE_MAX_BYTES + 1,
                limit_bytes: INCOGNITO_RAM_CACHE_MAX_BYTES,
            }
        );
    }

    #[test]
    fn incognito_session_lifecycle_and_full_wipe_on_close() {
        let mut mgr = IncognitoManager::default();
        let s1 = mgr.open_session();
        assert_eq!(mgr.active_session_count(), 1);

        let t1 = TabId::new(10);
        let t2 = TabId::new(11);
        mgr.attach_tab(s1, t1).unwrap();
        mgr.attach_tab(s1, t1).unwrap();
        mgr.attach_tab(s1, t2).unwrap();
        assert!(mgr.detach_tab(s1, t2).unwrap());
        assert!(!mgr.detach_tab(s1, t2).unwrap());

        mgr.set_ephemeral_cookie(s1, "Example.COM", "sid", "secret")
            .unwrap();
        assert_eq!(
            mgr.get_ephemeral_cookie(s1, "example.com", "sid").unwrap(),
            Some("secret")
        );

        mgr.set_ephemeral_storage(s1, "https://Example.COM", "token", "abc")
            .unwrap();
        assert_eq!(
            mgr.get_ephemeral_storage(s1, "https://example.com", "token")
                .unwrap(),
            Some("abc")
        );

        assert_eq!(mgr.allocate_ram_cache_bytes(s1, 1024).unwrap(), 1024);
        let session = mgr.get_session(s1).unwrap();
        assert_eq!(session.tabs(), &[t1]);
        assert_eq!(session.cookie_count(), 1);
        assert_eq!(session.storage_entry_count(), 1);
        assert_eq!(session.ram_cache_used_bytes(), 1024);

        let report = mgr.close_session(s1).unwrap();
        assert_eq!(report.session_id, s1);
        assert_eq!(report.closed_tabs, vec![t1]);
        assert_eq!(report.cleared_cookie_entries, 1);
        assert_eq!(report.cleared_storage_entries, 1);
        assert_eq!(report.reclaimed_ram_cache_bytes, 1024);
        assert_eq!(mgr.active_session_count(), 0);
        assert!(mgr.get_session(s1).is_none());
    }

    #[test]
    fn incognito_ram_cache_overflow_and_disk_write_block() {
        let policy = IncognitoPolicy::new(4096).unwrap();
        let mut mgr = IncognitoManager::new(policy);
        let s1 = mgr.open_session();

        assert_eq!(mgr.allocate_ram_cache_bytes(s1, 3000).unwrap(), 3000);
        let err = mgr.allocate_ram_cache_bytes(s1, 1097).unwrap_err();
        assert_eq!(
            err,
            FeatureError::MemoryBudgetExceeded {
                requested_bytes: 4097,
                limit_bytes: 4096,
            }
        );

        assert!(IncognitoManager::assert_disk_write_blocked(ProfileMode::Normal).is_ok());
        assert!(matches!(
            IncognitoManager::assert_disk_write_blocked(ProfileMode::Incognito),
            Err(FeatureError::IncognitoIsolationViolation(_))
        ));

        let s2 = mgr.open_session();
        let reports = mgr.close_all_sessions();
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].session_id, s1);
        assert_eq!(reports[1].session_id, s2);
        assert_eq!(mgr.active_session_count(), 0);
    }

    #[test]
    fn normalize_folder_path_strips_and_collapses_slashes() {
        assert_eq!(
            normalize_folder_path("  /Reading\\Rust//Core/  "),
            "Reading/Rust/Core"
        );
        assert_eq!(normalize_folder_path("///"), "");
        assert_eq!(normalize_folder_path("Work"), "Work");
    }

    #[test]
    fn bookmarks_crud_folders_and_search() {
        let mut bm = BookmarkManager::new();
        let a = bm
            .add_bookmark("Rust Lang", "https://www.rust-lang.org", "/Dev/Rust/", 100)
            .unwrap();
        let b = bm
            .add_bookmark("Petal Docs", "https://petal.invalid/docs", "Reading", 200)
            .unwrap();
        assert_eq!(a.id, 1);
        assert_eq!(b.id, 2);
        assert!(bm.is_bookmarked("https://www.rust-lang.org"));

        // Upsert by URL preserves ID
        let updated = bm
            .add_bookmark("Rust Home", "https://www.rust-lang.org", "Dev", 300)
            .unwrap();
        assert_eq!(updated.id, 1);
        assert_eq!(bm.list_all().len(), 2);

        assert_eq!(bm.list_folders(), vec!["Dev", "Reading"]);
        assert_eq!(bm.bookmarks_in_folder("dev").len(), 0);
        assert_eq!(bm.bookmarks_in_folder("/Dev/").len(), 1);

        bm.move_to_folder(2, "Dev\\Docs").unwrap();
        assert_eq!(bm.get(2).unwrap().folder, "Dev/Docs");

        let renamed = bm
            .update_bookmark(2, "Petal Guide", "https://petal.invalid/guide", "Guides")
            .unwrap();
        assert_eq!(renamed.title, "Petal Guide");
        assert_eq!(bm.search("guide").len(), 1);
        assert_eq!(bm.search("").len(), 0);

        let tree = bm.folder_tree();
        assert_eq!(tree.len(), 2);
        assert_eq!(tree[0].folder, "Dev");
        assert_eq!(tree[1].folder, "Guides");

        let removed = bm.remove_bookmark(1).unwrap();
        assert_eq!(removed.id, 1);
        assert_eq!(bm.list_all().len(), 1);
    }

    #[test]
    fn bookmarks_reject_forbidden_schemes_and_cloud_sync() {
        let mut bm = BookmarkManager::new();
        assert!(matches!(
            bm.add_bookmark("Empty", "   ", "", 0),
            Err(FeatureError::InvalidArgument(_))
        ));
        assert!(matches!(
            bm.add_bookmark("Settings", "chrome://settings", "", 0),
            Err(FeatureError::InvalidArgument(_))
        ));
        assert!(matches!(
            bm.add_bookmark("Ext", "chrome-extension://abcdef/popup.html", "", 0),
            Err(FeatureError::InvalidArgument(_))
        ));

        let err = bm.request_cloud_sync().unwrap_err();
        assert_eq!(
            err,
            FeatureError::Policy(crate::PolicyError {
                forbidden_feature: BloatFeature::CloudSyncOrAccounts,
            })
        );
    }

    #[test]
    fn bookmarks_netscape_html_and_json_round_trip() {
        let mut src = BookmarkManager::new();
        src.add_bookmark("Root & Home", "https://example.com/?a=1&b=2", "", 111)
            .unwrap();
        src.add_bookmark(
            "Rust \"Book\"",
            "https://doc.rust-lang.org/book/",
            "Dev/Rust",
            222,
        )
        .unwrap();

        let html = src.export_netscape_html();
        let mut dst_html = BookmarkManager::new();
        let count_html = dst_html.import_netscape_html(&html).unwrap();
        assert_eq!(count_html, 2);
        assert_eq!(
            dst_html
                .find_by_url("https://example.com/?a=1&b=2")
                .unwrap()
                .title,
            "Root & Home"
        );
        assert_eq!(
            dst_html
                .find_by_url("https://doc.rust-lang.org/book/")
                .unwrap()
                .folder,
            "Dev/Rust"
        );

        let json = src.export_json();
        let mut dst_json = BookmarkManager::new();
        let count_json = dst_json.import_json(&json).unwrap();
        assert_eq!(count_json, 2);
        assert_eq!(
            dst_json
                .find_by_url("https://doc.rust-lang.org/book/")
                .unwrap()
                .title,
            "Rust \"Book\""
        );
        assert_eq!(
            dst_json
                .find_by_url("https://example.com/?a=1&b=2")
                .unwrap()
                .created_at_secs,
            111
        );

        assert!(matches!(
            dst_json.import_json("{not valid json"),
            Err(FeatureError::Storage(StorageError::FormatError(_)))
        ));
    }
}
