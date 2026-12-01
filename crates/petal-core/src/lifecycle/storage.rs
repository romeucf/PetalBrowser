//! Profile-isolated discard persistence router separating `Normal` (`SQLite` WAL) from
//! `Incognito` (`:memory:` lightweight URL/title stub, zero form data, zero disk writes).
//!
//! `petal-core` stays Layer 0 (zero `SQLite` crate dependency) by exposing [`NormalDiscardStore`]
//! and a deterministic `JSON` codec (`to_session_json` / `from_session_json`) ready for
//! `petal-storage`'s `sessions` table in Prompt 3.2.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::engine::{HistoryEntry, NavigationTarget, ProfileMode, SerializedHistory, TabId};
use crate::thread_affinity::ThreadAffine;
use crate::traits::StorageError;

/// Prefix used for `petal-storage` `sessions.slot_key` entries storing discarded `Normal` tabs.
pub const DISCARDED_TAB_SLOT_PREFIX: &str = "discarded_tab:";

/// Returns the canonical `SQLite` `sessions.slot_key` for a discarded `Normal`-profile tab.
pub fn discarded_tab_slot_key(tab_id: TabId) -> String {
    format!("{DISCARDED_TAB_SLOT_PREFIX}{}", tab_id.get())
}

/// Full serialized state persisted to unified `SQLite` WAL when a `Normal`-profile tab is discarded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscardedTabSnapshot {
    /// Discarded tab identifier.
    pub tab_id: TabId,
    /// Active document URL at discard time.
    pub url: String,
    /// Active document title at discard time.
    pub title: String,
    /// Complete back/forward navigation stack.
    pub history: SerializedHistory,
    /// Vertical scroll position in pixels.
    pub scroll_y_px: u32,
    /// Serialized form input key/value pairs preserved across `Normal` discard/restore.
    pub form_data: Vec<(String, String)>,
    /// Monotonic discard timestamp in milliseconds.
    pub discarded_at_ms: u64,
}

impl DiscardedTabSnapshot {
    /// Serializes this snapshot into deterministic compact `JSON` for `petal-storage` `sessions`.
    pub fn to_session_json(&self) -> String {
        let mut out = String::with_capacity(256);
        let _ = write!(
            out,
            "{{\"tab_id\":{},\"url\":\"{}\",\"title\":\"{}\",\"scroll_y_px\":{},\"discarded_at_ms\":{},\"current_index\":{},\"entries\":[",
            self.tab_id.get(),
            json_escape(&self.url),
            json_escape(&self.title),
            self.scroll_y_px,
            self.discarded_at_ms,
            self.history.current_index
        );

        for (idx, entry) in self.history.entries.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let (kind, url_str) = match &entry.target {
                NavigationTarget::NativeHome => ("native_home", ""),
                NavigationTarget::NativeBookmarks => ("native_bookmarks", ""),
                NavigationTarget::NativeDownloads => ("native_downloads", ""),
                NavigationTarget::NativeHistory => ("native_history", ""),
                NavigationTarget::NativeImportPasswords => ("native_import_passwords", ""),
                NavigationTarget::Url(u) => ("url", u.as_str()),
            };
            let _ = write!(
                out,
                "{{\"kind\":\"{kind}\",\"url\":\"{}\",\"title\":\"{}\",\"scroll_y_px\":{}}}",
                json_escape(url_str),
                json_escape(&entry.title),
                entry.scroll_y_px
            );
        }

        out.push_str("],\"form_data\":[");
        for (idx, (key, value)) in self.form_data.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let _ = write!(out, "[\"{}\",\"{}\"]", json_escape(key), json_escape(value));
        }
        out.push_str("]}");
        out
    }

    /// Parses a [`DiscardedTabSnapshot`] from compact `JSON` produced by [`Self::to_session_json`].
    pub fn from_session_json(raw: &str) -> Result<Self, StorageError> {
        let mut parser = JsonCursor::new(raw);
        let snap = parser.parse_snapshot()?;
        parser.skip_ws();
        if !parser.is_eof() {
            return Err(StorageError::FormatError(
                "trailing bytes after discarded tab JSON".to_owned(),
            ));
        }
        Ok(snap)
    }
}

/// Lightweight `:memory:` stub retained when an `Incognito` tab is discarded.
///
/// By construction this type holds **only** URL, title, tab ID, and discard timestamp:
/// it contains **zero form data**, **zero full history**, and is **never** written to `SQLite`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncognitoDiscardedTabStub {
    /// Discarded `Incognito` tab identifier.
    pub tab_id: TabId,
    /// Lightweight URL needed to reload the page if the user reactivates the tab.
    pub url: String,
    /// Lightweight tab-strip title shown while the `Incognito` tab is discarded.
    pub title: String,
    /// Monotonic discard timestamp in milliseconds.
    pub discarded_at_ms: u64,
}

impl IncognitoDiscardedTabStub {
    /// Builds a minimal single-entry [`SerializedHistory`] containing only URL and title
    /// (zero scroll offset, zero back/forward trail, zero form data).
    pub fn to_lightweight_history(&self) -> SerializedHistory {
        let target = if self.url == "petal://home" {
            NavigationTarget::NativeHome
        } else if self.url == "petal://bookmarks" {
            NavigationTarget::NativeBookmarks
        } else if self.url == "petal://downloads" {
            NavigationTarget::NativeDownloads
        } else if self.url == "petal://history" {
            NavigationTarget::NativeHistory
        } else if self.url == "petal://import" {
            NavigationTarget::NativeImportPasswords
        } else {
            NavigationTarget::Url(self.url.clone())
        };
        SerializedHistory {
            entries: vec![HistoryEntry {
                target,
                title: self.title.clone(),
                scroll_y_px: 0,
            }],
            current_index: 0,
        }
    }
}

/// Payload loaded during a `Discarded -> Active` restore transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoredDiscardPayload {
    /// Full `Normal`-profile snapshot loaded from `SQLite` WAL persistence.
    Normal(DiscardedTabSnapshot),
    /// Minimal `:memory:` `Incognito` stub containing only URL and title (zero form data).
    Incognito(IncognitoDiscardedTabStub),
}

/// Trait abstracting durable `Normal`-profile discard serialization (implemented by `petal-storage`
/// `SQLite` WAL in Prompt 3.2 and by [`InMemoryNormalDiscardStore`] in `petal-core` tests).
pub trait NormalDiscardStore {
    /// Persists a discarded `Normal`-profile tab snapshot.
    fn save_discarded_tab(&mut self, snapshot: DiscardedTabSnapshot) -> Result<(), StorageError>;

    /// Loads a previously persisted `Normal`-profile tab snapshot without removing it.
    fn load_discarded_tab(
        &self,
        tab_id: TabId,
    ) -> Result<Option<DiscardedTabSnapshot>, StorageError>;

    /// Removes a persisted `Normal`-profile tab snapshot after restore or close.
    fn remove_discarded_tab(&mut self, tab_id: TabId) -> Result<bool, StorageError>;

    /// Returns the number of currently stored discarded `Normal`-profile tab snapshots.
    fn discarded_count(&self) -> Result<usize, StorageError>;
}

/// Deterministic, thread-affine test/bootstrap [`NormalDiscardStore`] simulating `SQLite` disk I/O.
///
/// Stores real `JSON` payloads via [`DiscardedTabSnapshot::to_session_json`] so serialization
/// round-trips are exercised on every discard and restore, and tracks exact disk operation counts
/// plus optional fault injection for transactional rollback testing.
#[derive(Debug)]
pub struct InMemoryNormalDiscardStore {
    rows: ThreadAffine<BTreeMap<String, String>>,
    disk_write_count: u64,
    disk_read_count: u64,
    disk_delete_count: u64,
    fail_next_save: bool,
    fail_next_load: bool,
}

impl InMemoryNormalDiscardStore {
    /// Creates an empty thread-affine mock `SQLite` discard store.
    pub fn new() -> Self {
        Self {
            rows: ThreadAffine::new(BTreeMap::new()),
            disk_write_count: 0,
            disk_read_count: 0,
            disk_delete_count: 0,
            fail_next_save: false,
            fail_next_load: false,
        }
    }

    /// Returns the total number of simulated `SQLite` disk write operations executed.
    pub const fn disk_write_count(&self) -> u64 {
        self.disk_write_count
    }

    /// Returns the total number of simulated `SQLite` disk read operations executed.
    pub const fn disk_read_count(&self) -> u64 {
        self.disk_read_count
    }

    /// Returns the total number of simulated `SQLite` disk delete operations executed.
    pub const fn disk_delete_count(&self) -> u64 {
        self.disk_delete_count
    }

    /// Returns the raw serialized `JSON` payload stored for `tab_id`, if present.
    pub fn raw_json(&self, tab_id: TabId) -> Option<&str> {
        let key = discarded_tab_slot_key(tab_id);
        self.rows.get(&key).map(String::as_str)
    }

    /// Injects a single-shot failure on the next [`NormalDiscardStore::save_discarded_tab`] call.
    pub const fn inject_save_failure(&mut self) {
        self.fail_next_save = true;
    }

    /// Injects a single-shot failure on the next [`NormalDiscardStore::load_discarded_tab`] call.
    pub const fn inject_load_failure(&mut self) {
        self.fail_next_load = true;
    }
}

impl Default for InMemoryNormalDiscardStore {
    fn default() -> Self {
        Self::new()
    }
}

impl NormalDiscardStore for InMemoryNormalDiscardStore {
    fn save_discarded_tab(&mut self, snapshot: DiscardedTabSnapshot) -> Result<(), StorageError> {
        if self.fail_next_save {
            self.fail_next_save = false;
            return Err(StorageError::Io(
                "injected SQLite disk write failure".to_owned(),
            ));
        }
        let key = discarded_tab_slot_key(snapshot.tab_id);
        let json = snapshot.to_session_json();
        self.rows.insert(key, json);
        self.disk_write_count = self.disk_write_count.saturating_add(1);
        Ok(())
    }

    fn load_discarded_tab(
        &self,
        tab_id: TabId,
    ) -> Result<Option<DiscardedTabSnapshot>, StorageError> {
        if self.fail_next_load {
            return Err(StorageError::Io(
                "injected SQLite disk read failure".to_owned(),
            ));
        }
        let key = discarded_tab_slot_key(tab_id);
        let Some(raw) = self.rows.get(&key) else {
            return Ok(None);
        };
        DiscardedTabSnapshot::from_session_json(raw).map(Some)
    }

    fn remove_discarded_tab(&mut self, tab_id: TabId) -> Result<bool, StorageError> {
        let key = discarded_tab_slot_key(tab_id);
        let existed = self.rows.remove(&key).is_some();
        if existed {
            self.disk_delete_count = self.disk_delete_count.saturating_add(1);
        }
        Ok(existed)
    }

    fn discarded_count(&self) -> Result<usize, StorageError> {
        Ok(self.rows.len())
    }
}

/// Thread-affine `:memory:` discard store dedicated exclusively to [`ProfileMode::Incognito`].
///
/// Guarantees zero disk writes and zero form-data retention; wiped immediately on session close.
#[derive(Debug)]
pub struct IncognitoMemoryDiscardStore {
    stubs: ThreadAffine<BTreeMap<TabId, IncognitoDiscardedTabStub>>,
}

impl IncognitoMemoryDiscardStore {
    /// Creates an empty thread-affine `:memory:` `Incognito` discard store.
    pub fn new() -> Self {
        Self {
            stubs: ThreadAffine::new(BTreeMap::new()),
        }
    }

    /// Saves a lightweight URL/title stub in `:memory:` only.
    pub fn save(&mut self, stub: IncognitoDiscardedTabStub) {
        self.stubs.insert(stub.tab_id, stub);
    }

    /// Peeks a stored `Incognito` stub without removing it.
    pub fn get(&self, tab_id: TabId) -> Option<&IncognitoDiscardedTabStub> {
        self.stubs.get(&tab_id)
    }

    /// Removes and returns a stored `Incognito` stub.
    pub fn remove(&mut self, tab_id: TabId) -> Option<IncognitoDiscardedTabStub> {
        self.stubs.remove(&tab_id)
    }

    /// Returns the number of discarded `Incognito` stubs currently held in `:memory:`.
    pub fn len(&self) -> usize {
        self.stubs.len()
    }

    /// Returns `true` when zero `Incognito` stubs are stored.
    pub fn is_empty(&self) -> bool {
        self.stubs.is_empty()
    }

    /// Immediately wipes every `Incognito` stub from RAM and returns the count purged.
    pub fn wipe_all(&mut self) -> usize {
        let count = self.stubs.len();
        self.stubs.clear();
        count
    }
}

impl Default for IncognitoMemoryDiscardStore {
    fn default() -> Self {
        Self::new()
    }
}

/// Profile-aware persistence router enforcing strict `Normal` (`SQLite`) vs `Incognito` (`:memory:`)
/// discard isolation.
#[derive(Debug)]
pub struct DiscardPersistenceRouter<S: NormalDiscardStore> {
    normal_store: S,
    incognito_store: IncognitoMemoryDiscardStore,
}

impl<S: NormalDiscardStore> DiscardPersistenceRouter<S> {
    /// Creates a new router wrapping `normal_store` and a fresh `:memory:` `Incognito` store.
    pub fn new(normal_store: S) -> Self {
        Self {
            normal_store,
            incognito_store: IncognitoMemoryDiscardStore::new(),
        }
    }

    /// Persists a discarded `Normal`-profile snapshot to `SQLite` storage.
    pub fn save_normal(&mut self, snapshot: DiscardedTabSnapshot) -> Result<(), StorageError> {
        self.normal_store.save_discarded_tab(snapshot)
    }

    /// Persists a lightweight `Incognito` URL/title stub to `:memory:` ONLY (0 `SQLite` calls).
    pub fn save_incognito(&mut self, stub: IncognitoDiscardedTabStub) {
        self.incognito_store.save(stub);
    }

    /// Loads the stored discard payload for `tab_id` from the profile-appropriate store without
    /// deleting it yet (so a subsequent engine restore error leaves the saved record intact).
    pub fn load_for_restore(
        &self,
        profile: ProfileMode,
        tab_id: TabId,
    ) -> Result<Option<RestoredDiscardPayload>, StorageError> {
        match profile {
            ProfileMode::Normal => self
                .normal_store
                .load_discarded_tab(tab_id)
                .map(|opt| opt.map(RestoredDiscardPayload::Normal)),
            ProfileMode::Incognito => Ok(self
                .incognito_store
                .get(tab_id)
                .cloned()
                .map(RestoredDiscardPayload::Incognito)),
        }
    }

    /// Removes the stored discard payload after a restore succeeds or a discarded tab is closed.
    pub fn remove(&mut self, profile: ProfileMode, tab_id: TabId) -> Result<bool, StorageError> {
        match profile {
            ProfileMode::Normal => self.normal_store.remove_discarded_tab(tab_id),
            ProfileMode::Incognito => Ok(self.incognito_store.remove(tab_id).is_some()),
        }
    }

    /// Wipes all `:memory:` `Incognito` discard stubs (invoked on `Incognito` session close).
    pub fn wipe_incognito(&mut self) -> usize {
        self.incognito_store.wipe_all()
    }

    /// Returns an immutable reference to the `Normal`-profile `SQLite` discard store.
    pub const fn normal_store(&self) -> &S {
        &self.normal_store
    }

    /// Returns a mutable reference to the `Normal`-profile `SQLite` discard store.
    pub const fn normal_store_mut(&mut self) -> &mut S {
        &mut self.normal_store
    }

    /// Returns an immutable reference to the `:memory:` `Incognito` discard store.
    pub const fn incognito_store(&self) -> &IncognitoMemoryDiscardStore {
        &self.incognito_store
    }
}

// ---------------------------------------------------------------------------
// Minimal zero-dependency JSON serializer / parser for DiscardedTabSnapshot
// ---------------------------------------------------------------------------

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

struct JsonCursor<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    const fn new(raw: &'a str) -> Self {
        Self {
            src: raw.as_bytes(),
            pos: 0,
        }
    }

    const fn is_eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.src.get(self.pos) {
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), StorageError> {
        self.skip_ws();
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            other => Err(StorageError::FormatError(format!(
                "expected '{}' at offset {}, found {other:?}",
                expected as char, self.pos
            ))),
        }
    }

    fn parse_u64(&mut self) -> Result<u64, StorageError> {
        self.skip_ws();
        let start = self.pos;
        while let Some(&b) = self.src.get(self.pos) {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(StorageError::FormatError(format!(
                "expected integer at offset {start}"
            )));
        }
        let slice = std::str::from_utf8(&self.src[start..self.pos])
            .map_err(|err| StorageError::FormatError(err.to_string()))?;
        slice
            .parse::<u64>()
            .map_err(|err| StorageError::FormatError(format!("invalid integer '{slice}': {err}")))
    }

    fn parse_string(&mut self) -> Result<String, StorageError> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while let Some(&b) = self.src.get(self.pos) {
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let Some(&esc) = self.src.get(self.pos) else {
                        return Err(StorageError::FormatError(
                            "unterminated escape sequence".to_owned(),
                        ));
                    };
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = self.src.get(self.pos..self.pos + 4).ok_or_else(|| {
                                StorageError::FormatError(
                                    "truncated \\u escape sequence".to_owned(),
                                )
                            })?;
                            self.pos += 4;
                            let hex_str = std::str::from_utf8(hex)
                                .map_err(|err| StorageError::FormatError(err.to_string()))?;
                            let code = u32::from_str_radix(hex_str, 16)
                                .map_err(|err| StorageError::FormatError(err.to_string()))?;
                            let ch = char::from_u32(code).ok_or_else(|| {
                                StorageError::FormatError(format!(
                                    "invalid unicode scalar \\u{hex_str}"
                                ))
                            })?;
                            out.push(ch);
                        }
                        other => {
                            return Err(StorageError::FormatError(format!(
                                "unsupported JSON escape '\\{}'",
                                other as char
                            )));
                        }
                    }
                }
                _ => {
                    // Advance by full UTF-8 character.
                    let start = self.pos - 1;
                    let rest = std::str::from_utf8(&self.src[start..])
                        .map_err(|err| StorageError::FormatError(err.to_string()))?;
                    let ch = rest.chars().next().ok_or_else(|| {
                        StorageError::FormatError("unexpected EOF in string".to_owned())
                    })?;
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
                }
            }
        }
        Err(StorageError::FormatError(
            "unterminated JSON string".to_owned(),
        ))
    }

    fn parse_history_entries(&mut self) -> Result<Vec<HistoryEntry>, StorageError> {
        self.expect_byte(b'[')?;
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(entries);
        }
        loop {
            entries.push(self.parse_history_entry()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(entries);
                }
                other => {
                    return Err(StorageError::FormatError(format!(
                        "expected ',' or ']' in entries array, found {other:?}"
                    )));
                }
            }
        }
    }

    fn parse_history_entry(&mut self) -> Result<HistoryEntry, StorageError> {
        self.expect_byte(b'{')?;
        let mut kind = String::new();
        let mut url = String::new();
        let mut title = String::new();
        let mut scroll_y_px = 0_u32;

        loop {
            let key = self.parse_string()?;
            self.expect_byte(b':')?;
            match key.as_str() {
                "kind" => kind = self.parse_string()?,
                "url" => url = self.parse_string()?,
                "title" => title = self.parse_string()?,
                "scroll_y_px" => {
                    let raw = self.parse_u64()?;
                    scroll_y_px = u32::try_from(raw)
                        .map_err(|err| StorageError::FormatError(err.to_string()))?;
                }
                other => {
                    return Err(StorageError::FormatError(format!(
                        "unknown history entry field '{other}'"
                    )));
                }
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                other => {
                    return Err(StorageError::FormatError(format!(
                        "expected ',' or '}}' in history entry, found {other:?}"
                    )));
                }
            }
        }

        let target = match kind.as_str() {
            "native_home" => NavigationTarget::NativeHome,
            "native_bookmarks" => NavigationTarget::NativeBookmarks,
            "native_downloads" => NavigationTarget::NativeDownloads,
            "native_history" => NavigationTarget::NativeHistory,
            "native_import_passwords" => NavigationTarget::NativeImportPasswords,
            "url" => NavigationTarget::Url(url),
            other => {
                return Err(StorageError::FormatError(format!(
                    "invalid navigation target kind '{other}'"
                )));
            }
        };

        Ok(HistoryEntry {
            target,
            title,
            scroll_y_px,
        })
    }

    fn parse_form_data(&mut self) -> Result<Vec<(String, String)>, StorageError> {
        self.expect_byte(b'[')?;
        let mut pairs = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(pairs);
        }
        loop {
            self.expect_byte(b'[')?;
            let key = self.parse_string()?;
            self.expect_byte(b',')?;
            let value = self.parse_string()?;
            self.expect_byte(b']')?;
            pairs.push((key, value));

            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(pairs);
                }
                other => {
                    return Err(StorageError::FormatError(format!(
                        "expected ',' or ']' in form_data array, found {other:?}"
                    )));
                }
            }
        }
    }

    fn parse_snapshot(&mut self) -> Result<DiscardedTabSnapshot, StorageError> {
        self.expect_byte(b'{')?;
        let mut tab_id: Option<u64> = None;
        let mut url = String::new();
        let mut title = String::new();
        let mut scroll_y_px = 0_u32;
        let mut discarded_at_ms = 0_u64;
        let mut current_index = 0_usize;
        let mut entries = Vec::new();
        let mut form_data = Vec::new();

        loop {
            let key = self.parse_string()?;
            self.expect_byte(b':')?;
            match key.as_str() {
                "tab_id" => tab_id = Some(self.parse_u64()?),
                "url" => url = self.parse_string()?,
                "title" => title = self.parse_string()?,
                "scroll_y_px" => {
                    let raw = self.parse_u64()?;
                    scroll_y_px = u32::try_from(raw)
                        .map_err(|err| StorageError::FormatError(err.to_string()))?;
                }
                "discarded_at_ms" => discarded_at_ms = self.parse_u64()?,
                "current_index" => {
                    let raw = self.parse_u64()?;
                    current_index = usize::try_from(raw)
                        .map_err(|err| StorageError::FormatError(err.to_string()))?;
                }
                "entries" => entries = self.parse_history_entries()?,
                "form_data" => form_data = self.parse_form_data()?,
                "favicon_rgba" => {
                    let icon = self.parse_string()?;
                    if icon.len() != 2048 || !icon.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                        return Err(StorageError::FormatError(
                            "invalid discarded tab favicon".to_owned(),
                        ));
                    }
                }
                other => {
                    return Err(StorageError::FormatError(format!(
                        "unknown discarded snapshot field '{other}'"
                    )));
                }
            }

            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                other => {
                    return Err(StorageError::FormatError(format!(
                        "expected ',' or '}}' in snapshot object, found {other:?}"
                    )));
                }
            }
        }

        let raw_tab_id = tab_id.ok_or_else(|| {
            StorageError::FormatError("missing required field 'tab_id'".to_owned())
        })?;
        if entries.is_empty() || current_index >= entries.len() {
            return Err(StorageError::FormatError(
                "discarded snapshot history must be non-empty with valid current_index".to_owned(),
            ));
        }

        Ok(DiscardedTabSnapshot {
            tab_id: TabId::new(raw_tab_id),
            url,
            title,
            history: SerializedHistory {
                entries,
                current_index,
            },
            scroll_y_px,
            form_data,
            discarded_at_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_discard_snapshot_roundtrips_json_including_form_data() {
        let snap = DiscardedTabSnapshot {
            tab_id: TabId::new(42),
            url: "https://docs.example.org/form?q=a\"b".to_owned(),
            title: "Draft \"Notes\"\nLine 2".to_owned(),
            history: SerializedHistory {
                entries: vec![
                    HistoryEntry {
                        target: NavigationTarget::NativeHome,
                        title: "Petal Home".to_owned(),
                        scroll_y_px: 0,
                    },
                    HistoryEntry {
                        target: NavigationTarget::Url(
                            "https://docs.example.org/form?q=a\"b".to_owned(),
                        ),
                        title: "Draft \"Notes\"\nLine 2".to_owned(),
                        scroll_y_px: 480,
                    },
                ],
                current_index: 1,
            },
            scroll_y_px: 480,
            form_data: vec![
                ("email".to_owned(), "user@example.org".to_owned()),
                ("body".to_owned(), "hello\\world\tline".to_owned()),
            ],
            discarded_at_ms: 300_000,
        };

        let json = snap.to_session_json();
        let parsed = DiscardedTabSnapshot::from_session_json(&json).expect("valid JSON");
        assert_eq!(parsed, snap);
    }
}
