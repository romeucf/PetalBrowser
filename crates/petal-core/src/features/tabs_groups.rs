//! Sections 5A.1 & 5A.2: Multi-tab management, tab groups, recently-closed reopen, and session restore.

use std::collections::HashMap;

use crate::features::FeatureError;
use crate::{HistoryEntry, NavigationTarget, ProfileMode, SerializedHistory, TabId};

/// Maximum number of recently closed `Normal`-profile tabs retained for `Ctrl+Shift+T` reopen.
pub const MAX_RECENTLY_CLOSED_TABS: usize = 32;

/// Unique opaque identifier for a [`TabGroup`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TabGroupId(pub u64);

impl TabGroupId {
    /// Creates a new [`TabGroupId`] from a raw numeric identifier.
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the underlying numeric identifier.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Palette of color-coded tab group accents rendered in the native chrome strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TabGroupColor {
    /// Royal blue accent.
    Blue,
    /// Teal accent.
    Teal,
    /// Emerald green accent.
    Green,
    /// Warm amber accent.
    Amber,
    /// Crimson red accent.
    Red,
    /// Violet purple accent.
    Purple,
    /// Rose pink accent.
    Pink,
    /// Neutral slate accent.
    Slate,
}

impl TabGroupColor {
    /// Returns the packed `0xRRGGBB` color value for native CPU chrome rendering.
    pub const fn rgb(self) -> u32 {
        match self {
            Self::Blue => 0x0025_63EB,
            Self::Teal => 0x000D_9488,
            Self::Green => 0x0016_A34A,
            Self::Amber => 0x00D9_7706,
            Self::Red => 0x00DC_2626,
            Self::Purple => 0x0093_33EA,
            Self::Pink => 0x00DB_2777,
            Self::Slate => 0x0047_5569,
        }
    }
}

/// Color-coded, collapsible tab group metadata (Section 5A.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabGroup {
    /// Unique identifier for this group.
    pub id: TabGroupId,
    /// User-visible group label.
    pub title: String,
    /// Accent color for the group header and underline.
    pub color: TabGroupColor,
    /// Whether the group's tabs are collapsed in the tab strip.
    pub collapsed: bool,
}

/// Live tab state tracked by [`TabManager`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedTab {
    /// Unique tab identifier.
    pub id: TabId,
    /// Profile isolation mode (`Normal` or `Incognito`).
    pub profile: ProfileMode,
    /// Current navigation target.
    pub target: NavigationTarget,
    /// Current document or native-surface title.
    pub title: String,
    /// Whether the tab is pinned at the start of the strip.
    pub pinned: bool,
    /// Optional parent [`TabGroupId`] (always `None` when `pinned` is `true`).
    pub group_id: Option<TabGroupId>,
    /// Serializable back/forward navigation stack.
    pub history: SerializedHistory,
}

/// Record of a recently closed `Normal`-profile tab for `Ctrl+Shift+T` reopen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedTabRecord {
    /// Last active navigation target before the tab closed.
    pub target: NavigationTarget,
    /// Last known tab title before close.
    pub title: String,
    /// Back/forward navigation stack preserved for reopen.
    pub history: SerializedHistory,
    /// Group the tab belonged to when closed, if any.
    pub group_id: Option<TabGroupId>,
    /// Whether the tab was pinned when closed.
    pub pinned: bool,
    /// Unix timestamp in seconds when the tab was closed.
    pub closed_at_secs: i64,
}

/// Serializable tab entry captured in a [`SessionSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTabRecord {
    /// Last navigation target for the tab.
    pub target: NavigationTarget,
    /// Last known tab title.
    pub title: String,
    /// Whether the tab was pinned.
    pub pinned: bool,
    /// Group identifier in [`SessionSnapshot::groups`], if grouped.
    pub group_id: Option<TabGroupId>,
    /// Back/forward navigation history.
    pub history: SerializedHistory,
    /// Whether this tab was the active foreground tab.
    pub active: bool,
}

/// Normal-profile session snapshot excluding all `Incognito` tabs and `Incognito`-only groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSnapshot {
    /// Ordered list of `Normal`-profile tabs.
    pub tabs: Vec<SessionTabRecord>,
    /// Tab groups referenced by at least one `Normal`-profile tab.
    pub groups: Vec<TabGroup>,
    /// Unix timestamp in seconds when the snapshot was captured.
    pub saved_at_secs: i64,
}

/// Control-plane manager for tabs, pinning, recently-closed reopen, tab groups, and sessions.
#[derive(Debug, Clone)]
pub struct TabManager {
    tabs: Vec<ManagedTab>,
    active_tab: Option<TabId>,
    groups: Vec<TabGroup>,
    next_group_id: u64,
    recently_closed: Vec<ClosedTabRecord>,
}

impl Default for TabManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TabManager {
    /// Creates an empty [`TabManager`].
    pub const fn new() -> Self {
        Self {
            tabs: Vec::new(),
            active_tab: None,
            groups: Vec::new(),
            next_group_id: 1,
            recently_closed: Vec::new(),
        }
    }

    /// Opens a new tab, keeping pinned tabs partitioned before unpinned tabs, and activates it.
    pub fn open_tab(
        &mut self,
        id: TabId,
        profile: ProfileMode,
        target: NavigationTarget,
        title: impl Into<String>,
        pinned: bool,
    ) -> Result<&ManagedTab, FeatureError> {
        if self.tabs.iter().any(|tab| tab.id == id) {
            return Err(FeatureError::InvalidState(format!(
                "tab {} already exists",
                id.get()
            )));
        }

        let title = title.into();
        let history = SerializedHistory {
            entries: vec![HistoryEntry {
                target: target.clone(),
                title: title.clone(),
                scroll_y_px: 0,
            }],
            current_index: 0,
        };

        let tab = ManagedTab {
            id,
            profile,
            target,
            title,
            pinned,
            group_id: None,
            history,
        };

        let insert_idx = if pinned {
            self.pinned_count()
        } else {
            self.tabs.len()
        };
        self.tabs.insert(insert_idx, tab);
        self.active_tab = Some(id);
        Ok(&self.tabs[insert_idx])
    }

    /// Adopts an existing [`ManagedTab`] (e.g. merged from another window), keeping its history and pinned state.
    pub fn adopt_tab(&mut self, mut tab: ManagedTab) -> Result<&ManagedTab, FeatureError> {
        let id = tab.id;
        if self.tabs.iter().any(|existing| existing.id == id) {
            return Err(FeatureError::InvalidState(format!(
                "tab {} already exists",
                id.get()
            )));
        }
        tab.group_id = None;
        let insert_idx = if tab.pinned {
            self.pinned_count()
        } else {
            self.tabs.len()
        };
        self.tabs.insert(insert_idx, tab);
        if self.active_tab.is_none() {
            self.active_tab = Some(id);
        }
        Ok(&self.tabs[insert_idx])
    }

    /// Removes and returns all tabs from this manager (used when merging into another window).
    pub fn take_all_tabs(&mut self) -> Vec<ManagedTab> {
        self.active_tab = None;
        self.groups.clear();
        std::mem::take(&mut self.tabs)
    }

    /// Closes a tab, updates the active tab, and records `Normal`-profile tabs for `Ctrl+Shift+T`.
    ///
    /// `ProfileMode::Incognito` tabs are never pushed onto the `recently_closed` stack.
    pub fn close_tab(
        &mut self,
        id: TabId,
        closed_at_secs: i64,
    ) -> Result<ManagedTab, FeatureError> {
        let idx = self
            .tabs
            .iter()
            .position(|tab| tab.id == id)
            .ok_or_else(|| FeatureError::NotFound(format!("tab {} not found", id.get())))?;

        let removed = self.tabs.remove(idx);

        if self.active_tab == Some(id) {
            self.active_tab = if self.tabs.is_empty() {
                None
            } else {
                let next_idx = idx.min(self.tabs.len() - 1);
                Some(self.tabs[next_idx].id)
            };
        }

        if removed.profile == ProfileMode::Normal {
            if self.recently_closed.len() >= MAX_RECENTLY_CLOSED_TABS {
                self.recently_closed.remove(0);
            }
            self.recently_closed.push(ClosedTabRecord {
                target: removed.target.clone(),
                title: removed.title.clone(),
                history: removed.history.clone(),
                group_id: removed.group_id,
                pinned: removed.pinned,
                closed_at_secs,
            });
        }

        Ok(removed)
    }

    /// Reopens the most recently closed `Normal`-profile tab (`Ctrl+Shift+T`) with `new_id`.
    ///
    /// Restores the tab's `group_id` if that group still exists; otherwise clears `group_id`.
    pub fn reopen_last_closed_tab(
        &mut self,
        new_id: TabId,
    ) -> Result<Option<(ManagedTab, ClosedTabRecord)>, FeatureError> {
        match self.recently_closed.len().checked_sub(1) {
            Some(last) => self.reopen_closed_tab_at(last, new_id),
            None => Ok(None),
        }
    }

    /// Reopens the recently-closed entry at `index` (oldest-first, as in [`Self::recently_closed`]),
    /// removing it from the stack. Returns `Ok(None)` when `index` is out of range.
    pub fn reopen_closed_tab_at(
        &mut self,
        index: usize,
        new_id: TabId,
    ) -> Result<Option<(ManagedTab, ClosedTabRecord)>, FeatureError> {
        if self.tabs.iter().any(|tab| tab.id == new_id) {
            return Err(FeatureError::InvalidState(format!(
                "tab {} already exists",
                new_id.get()
            )));
        }
        if index >= self.recently_closed.len() {
            return Ok(None);
        }
        let record = self.recently_closed.remove(index);

        let group_id = if record.pinned {
            None
        } else {
            record
                .group_id
                .filter(|gid| self.groups.iter().any(|group| group.id == *gid))
        };

        let reopened = ManagedTab {
            id: new_id,
            profile: ProfileMode::Normal,
            target: record.target.clone(),
            title: record.title.clone(),
            pinned: record.pinned,
            group_id,
            history: record.history.clone(),
        };

        let insert_idx = if reopened.pinned {
            self.pinned_count()
        } else {
            self.tabs.len()
        };
        self.tabs.insert(insert_idx, reopened.clone());
        self.active_tab = Some(new_id);

        Ok(Some((reopened, record)))
    }

    /// Sets the active foreground tab.
    pub fn activate_tab(&mut self, id: TabId) -> Result<(), FeatureError> {
        if self.tabs.iter().any(|tab| tab.id == id) {
            self.active_tab = Some(id);
            Ok(())
        } else {
            Err(FeatureError::NotFound(format!(
                "tab {} not found",
                id.get()
            )))
        }
    }

    /// Returns a reference to the currently active tab, if any.
    pub fn active_tab(&self) -> Option<&ManagedTab> {
        self.active_tab.and_then(|id| self.get_tab(id))
    }

    /// Returns the [`TabId`] of the currently active tab, if any.
    pub const fn active_tab_id(&self) -> Option<TabId> {
        self.active_tab
    }

    /// Pins or unpins a tab, preserving the pinned-before-unpinned strip invariant.
    ///
    /// Pinning automatically ungroups the tab and moves it to the end of the pinned prefix.
    /// Unpinning moves the tab to the start of the unpinned region.
    pub fn set_pinned(&mut self, id: TabId, pinned: bool) -> Result<(), FeatureError> {
        let idx = self
            .tabs
            .iter()
            .position(|tab| tab.id == id)
            .ok_or_else(|| FeatureError::NotFound(format!("tab {} not found", id.get())))?;

        if self.tabs[idx].pinned == pinned {
            if pinned {
                self.tabs[idx].group_id = None;
            }
            return Ok(());
        }

        let mut tab = self.tabs.remove(idx);
        tab.pinned = pinned;
        if pinned {
            tab.group_id = None;
        }

        let insert_idx = self.pinned_count();
        self.tabs.insert(insert_idx, tab);
        Ok(())
    }

    /// Moves a tab to `new_index`, clamping within its pinned or unpinned partition.
    pub fn reorder_tab(&mut self, id: TabId, new_index: usize) -> Result<(), FeatureError> {
        let idx = self
            .tabs
            .iter()
            .position(|tab| tab.id == id)
            .ok_or_else(|| FeatureError::NotFound(format!("tab {} not found", id.get())))?;

        if new_index >= self.tabs.len() {
            return Err(FeatureError::InvalidArgument(format!(
                "reorder index {new_index} out of bounds for {} tabs",
                self.tabs.len()
            )));
        }

        let pinned_count = self.pinned_count();
        let target_idx = if self.tabs[idx].pinned {
            new_index.min(pinned_count.saturating_sub(1))
        } else {
            new_index.max(pinned_count).min(self.tabs.len() - 1)
        };

        if target_idx != idx {
            let tab = self.tabs.remove(idx);
            self.tabs.insert(target_idx, tab);
        }

        Ok(())
    }

    /// Duplicates `source_id` immediately after the source tab with `new_id` and activates it.
    pub fn duplicate_tab(
        &mut self,
        source_id: TabId,
        new_id: TabId,
    ) -> Result<&ManagedTab, FeatureError> {
        if self.tabs.iter().any(|tab| tab.id == new_id) {
            return Err(FeatureError::InvalidState(format!(
                "tab {} already exists",
                new_id.get()
            )));
        }

        let source_idx = self
            .tabs
            .iter()
            .position(|tab| tab.id == source_id)
            .ok_or_else(|| {
                FeatureError::NotFound(format!("source tab {} not found", source_id.get()))
            })?;

        let source = &self.tabs[source_idx];
        let duplicate = ManagedTab {
            id: new_id,
            profile: source.profile,
            target: source.target.clone(),
            title: source.title.clone(),
            pinned: source.pinned,
            group_id: source.group_id,
            history: source.history.clone(),
        };

        let insert_idx = source_idx + 1;
        self.tabs.insert(insert_idx, duplicate);
        self.active_tab = Some(new_id);
        Ok(&self.tabs[insert_idx])
    }

    /// Closes all unpinned tabs other than `keep_id`.
    pub fn close_other_tabs(
        &mut self,
        keep_id: TabId,
        closed_at_secs: i64,
    ) -> Result<Vec<TabId>, FeatureError> {
        if !self.tabs.iter().any(|tab| tab.id == keep_id) {
            return Err(FeatureError::NotFound(format!(
                "tab {} not found",
                keep_id.get()
            )));
        }

        let to_close: Vec<TabId> = self
            .tabs
            .iter()
            .filter(|tab| tab.id != keep_id && !tab.pinned)
            .map(|tab| tab.id)
            .collect();

        for id in &to_close {
            self.close_tab(*id, closed_at_secs)?;
        }

        Ok(to_close)
    }

    /// Closes all unpinned tabs positioned to the right of `anchor_id`.
    pub fn close_tabs_to_right(
        &mut self,
        anchor_id: TabId,
        closed_at_secs: i64,
    ) -> Result<Vec<TabId>, FeatureError> {
        let anchor_idx = self
            .tabs
            .iter()
            .position(|tab| tab.id == anchor_id)
            .ok_or_else(|| FeatureError::NotFound(format!("tab {} not found", anchor_id.get())))?;

        let to_close: Vec<TabId> = self.tabs[anchor_idx + 1..]
            .iter()
            .filter(|tab| !tab.pinned)
            .map(|tab| tab.id)
            .collect();

        for id in &to_close {
            self.close_tab(*id, closed_at_secs)?;
        }

        Ok(to_close)
    }

    /// Returns the next [`TabId`] after the active tab, wrapping around to the first tab.
    pub fn next_tab(&self) -> Option<TabId> {
        if self.tabs.is_empty() {
            return None;
        }
        let idx = self
            .active_tab
            .and_then(|active| self.tabs.iter().position(|tab| tab.id == active));
        match idx {
            Some(i) => Some(self.tabs[(i + 1) % self.tabs.len()].id),
            None => self.tabs.first().map(|tab| tab.id),
        }
    }

    /// Returns the previous [`TabId`] before the active tab, wrapping around to the last tab.
    pub fn prev_tab(&self) -> Option<TabId> {
        if self.tabs.is_empty() {
            return None;
        }
        let idx = self
            .active_tab
            .and_then(|active| self.tabs.iter().position(|tab| tab.id == active));
        match idx {
            Some(i) => Some(self.tabs[(i + self.tabs.len() - 1) % self.tabs.len()].id),
            None => self.tabs.last().map(|tab| tab.id),
        }
    }

    /// Searches open tabs case-insensitively across title and URL.
    pub fn find_tabs(&self, query: &str) -> Vec<&ManagedTab> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }

        self.tabs
            .iter()
            .filter(|tab| {
                let title_matches = tab.title.to_ascii_lowercase().contains(&needle);
                let url_matches = match &tab.target {
                    NavigationTarget::Url(url) => url.to_ascii_lowercase().contains(&needle),
                    NavigationTarget::NativeHome => "petal://home".contains(&needle),
                    NavigationTarget::NativeBookmarks => "petal://bookmarks".contains(&needle),
                    NavigationTarget::NativeDownloads => "petal://downloads".contains(&needle),
                    NavigationTarget::NativeHistory => "petal://history".contains(&needle),
                    NavigationTarget::NativeImportPasswords => "petal://import".contains(&needle),
                };
                title_matches || url_matches
            })
            .collect()
    }

    /// Updates a tab's current navigation target, title, and serialized history.
    pub fn update_tab_navigation(
        &mut self,
        id: TabId,
        target: NavigationTarget,
        title: impl Into<String>,
        history: SerializedHistory,
    ) -> Result<(), FeatureError> {
        let tab = self
            .tabs
            .iter_mut()
            .find(|tab| tab.id == id)
            .ok_or_else(|| FeatureError::NotFound(format!("tab {} not found", id.get())))?;

        tab.target = target;
        tab.title = title.into();
        tab.history = history;
        Ok(())
    }

    /// Returns all open tabs in strip order.
    pub fn tabs(&self) -> &[ManagedTab] {
        &self.tabs
    }

    /// Returns a reference to the tab with `id`, if open.
    pub fn get_tab(&self, id: TabId) -> Option<&ManagedTab> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    /// Returns the bounded stack of recently closed `Normal`-profile tabs.
    pub fn recently_closed(&self) -> &[ClosedTabRecord] {
        &self.recently_closed
    }

    /// Returns the total number of open tabs.
    pub const fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    /// Creates a new uncollapsed tab group with the given title and color.
    pub fn create_group(&mut self, title: impl Into<String>, color: TabGroupColor) -> TabGroupId {
        let id = TabGroupId::new(self.next_group_id);
        self.next_group_id += 1;
        self.groups.push(TabGroup {
            id,
            title: title.into(),
            color,
            collapsed: false,
        });
        id
    }

    /// Renames an existing tab group.
    pub fn rename_group(
        &mut self,
        group_id: TabGroupId,
        title: impl Into<String>,
    ) -> Result<(), FeatureError> {
        let group = self
            .groups
            .iter_mut()
            .find(|group| group.id == group_id)
            .ok_or_else(|| {
                FeatureError::NotFound(format!("tab group {} not found", group_id.get()))
            })?;
        group.title = title.into();
        Ok(())
    }

    /// Changes the accent color of an existing tab group.
    pub fn recolor_group(
        &mut self,
        group_id: TabGroupId,
        color: TabGroupColor,
    ) -> Result<(), FeatureError> {
        let group = self
            .groups
            .iter_mut()
            .find(|group| group.id == group_id)
            .ok_or_else(|| {
                FeatureError::NotFound(format!("tab group {} not found", group_id.get()))
            })?;
        group.color = color;
        Ok(())
    }

    /// Sets the collapsed state of an existing tab group.
    pub fn set_group_collapsed(
        &mut self,
        group_id: TabGroupId,
        collapsed: bool,
    ) -> Result<(), FeatureError> {
        let group = self
            .groups
            .iter_mut()
            .find(|group| group.id == group_id)
            .ok_or_else(|| {
                FeatureError::NotFound(format!("tab group {} not found", group_id.get()))
            })?;
        group.collapsed = collapsed;
        Ok(())
    }

    /// Toggles the collapsed state of an existing tab group and returns the new state.
    pub fn toggle_group_collapsed(&mut self, group_id: TabGroupId) -> Result<bool, FeatureError> {
        let group = self
            .groups
            .iter_mut()
            .find(|group| group.id == group_id)
            .ok_or_else(|| {
                FeatureError::NotFound(format!("tab group {} not found", group_id.get()))
            })?;
        group.collapsed = !group.collapsed;
        Ok(group.collapsed)
    }

    /// Assigns an unpinned tab to an existing tab group.
    ///
    /// Rejects pinned tabs with [`FeatureError::InvalidState`] and missing tabs/groups with
    /// [`FeatureError::NotFound`].
    pub fn assign_tab_to_group(
        &mut self,
        tab_id: TabId,
        group_id: TabGroupId,
    ) -> Result<(), FeatureError> {
        if !self.groups.iter().any(|group| group.id == group_id) {
            return Err(FeatureError::NotFound(format!(
                "tab group {} not found",
                group_id.get()
            )));
        }

        let tab = self
            .tabs
            .iter_mut()
            .find(|tab| tab.id == tab_id)
            .ok_or_else(|| FeatureError::NotFound(format!("tab {} not found", tab_id.get())))?;

        if tab.pinned {
            return Err(FeatureError::InvalidState(format!(
                "pinned tab {} cannot be assigned to a group",
                tab_id.get()
            )));
        }

        tab.group_id = Some(group_id);
        Ok(())
    }

    /// Removes a tab from its current group, if any.
    pub fn ungroup_tab(&mut self, tab_id: TabId) -> Result<(), FeatureError> {
        let tab = self
            .tabs
            .iter_mut()
            .find(|tab| tab.id == tab_id)
            .ok_or_else(|| FeatureError::NotFound(format!("tab {} not found", tab_id.get())))?;

        tab.group_id = None;
        Ok(())
    }

    /// Returns all open tabs currently belonging to `group_id`.
    pub fn tabs_in_group(&self, group_id: TabGroupId) -> Vec<&ManagedTab> {
        self.tabs
            .iter()
            .filter(|tab| tab.group_id == Some(group_id))
            .collect()
    }

    /// Closes all tabs in `group_id` and removes the group itself.
    pub fn close_group(
        &mut self,
        group_id: TabGroupId,
        closed_at_secs: i64,
    ) -> Result<Vec<TabId>, FeatureError> {
        if !self.groups.iter().any(|group| group.id == group_id) {
            return Err(FeatureError::NotFound(format!(
                "tab group {} not found",
                group_id.get()
            )));
        }

        let to_close: Vec<TabId> = self
            .tabs
            .iter()
            .filter(|tab| tab.group_id == Some(group_id))
            .map(|tab| tab.id)
            .collect();

        for id in &to_close {
            self.close_tab(*id, closed_at_secs)?;
        }

        self.groups.retain(|group| group.id != group_id);
        Ok(to_close)
    }

    /// Removes all groups that currently have zero open tabs and returns the count removed.
    pub fn remove_empty_groups(&mut self) -> usize {
        let before = self.groups.len();
        self.groups
            .retain(|group| self.tabs.iter().any(|tab| tab.group_id == Some(group.id)));
        before - self.groups.len()
    }

    /// Returns all tab groups.
    pub fn groups(&self) -> &[TabGroup] {
        &self.groups
    }

    /// Returns a reference to the group with `group_id`, if it exists.
    pub fn get_group(&self, group_id: TabGroupId) -> Option<&TabGroup> {
        self.groups.iter().find(|group| group.id == group_id)
    }

    /// Captures a `Normal`-profile [`SessionSnapshot`].
    ///
    /// Strictly excludes all `ProfileMode::Incognito` tabs and any groups that only contained
    /// `Incognito` tabs (or zero `Normal` tabs).
    pub fn snapshot_session(&self, saved_at_secs: i64) -> SessionSnapshot {
        let normal_tabs: Vec<SessionTabRecord> = self
            .tabs
            .iter()
            .filter(|tab| tab.profile == ProfileMode::Normal)
            .map(|tab| SessionTabRecord {
                target: tab.target.clone(),
                title: tab.title.clone(),
                pinned: tab.pinned,
                group_id: tab.group_id,
                history: tab.history.clone(),
                active: self.active_tab == Some(tab.id),
            })
            .collect();

        let groups: Vec<TabGroup> = self
            .groups
            .iter()
            .filter(|group| normal_tabs.iter().any(|tab| tab.group_id == Some(group.id)))
            .cloned()
            .collect();

        SessionSnapshot {
            tabs: normal_tabs,
            groups,
            saved_at_secs,
        }
    }

    /// Restores `Normal`-profile tabs and groups from a [`SessionSnapshot`], remapping group IDs.
    pub fn restore_session<F>(
        &mut self,
        snapshot: &SessionSnapshot,
        mut next_tab_id: F,
    ) -> Result<Vec<TabId>, FeatureError>
    where
        F: FnMut() -> TabId,
    {
        let mut group_id_map = HashMap::with_capacity(snapshot.groups.len());
        for group in &snapshot.groups {
            let new_gid = TabGroupId::new(self.next_group_id);
            self.next_group_id += 1;
            self.groups.push(TabGroup {
                id: new_gid,
                title: group.title.clone(),
                color: group.color,
                collapsed: group.collapsed,
            });
            group_id_map.insert(group.id, new_gid);
        }

        let mut restored_ids = Vec::with_capacity(snapshot.tabs.len());
        let mut restored_active = None;

        for record in &snapshot.tabs {
            let id = next_tab_id();
            if self.tabs.iter().any(|tab| tab.id == id) {
                return Err(FeatureError::InvalidState(format!(
                    "restored tab id {} already exists",
                    id.get()
                )));
            }

            let mapped_group = if record.pinned {
                None
            } else {
                record
                    .group_id
                    .and_then(|old_gid| group_id_map.get(&old_gid).copied())
            };

            let tab = ManagedTab {
                id,
                profile: ProfileMode::Normal,
                target: record.target.clone(),
                title: record.title.clone(),
                pinned: record.pinned,
                group_id: mapped_group,
                history: record.history.clone(),
            };

            let insert_idx = if tab.pinned {
                self.pinned_count()
            } else {
                self.tabs.len()
            };
            self.tabs.insert(insert_idx, tab);
            restored_ids.push(id);

            if record.active {
                restored_active = Some(id);
            }
        }

        if let Some(active_id) = restored_active {
            self.active_tab = Some(active_id);
        } else if self.active_tab.is_none()
            && let Some(first_id) = restored_ids.first().copied()
        {
            self.active_tab = Some(first_id);
        }

        Ok(restored_ids)
    }

    fn pinned_count(&self) -> usize {
        self.tabs.iter().filter(|tab| tab.pinned).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> NavigationTarget {
        NavigationTarget::Url(s.to_owned())
    }

    #[test]
    fn open_duplicate_id_rejected_and_pinned_partition_maintained() {
        let mut mgr = TabManager::new();
        mgr.open_tab(
            TabId::new(1),
            ProfileMode::Normal,
            url("https://a.example"),
            "A",
            false,
        )
        .unwrap();
        mgr.open_tab(
            TabId::new(2),
            ProfileMode::Normal,
            url("https://b.example"),
            "B",
            true,
        )
        .unwrap();
        mgr.open_tab(
            TabId::new(3),
            ProfileMode::Normal,
            url("https://c.example"),
            "C",
            true,
        )
        .unwrap();

        let ids: Vec<u64> = mgr.tabs().iter().map(|t| t.id.get()).collect();
        assert_eq!(ids, vec![2, 3, 1]);
        assert_eq!(mgr.active_tab_id(), Some(TabId::new(3)));

        let dup_err = mgr
            .open_tab(
                TabId::new(1),
                ProfileMode::Normal,
                url("https://dup.example"),
                "Dup",
                false,
            )
            .unwrap_err();
        assert!(matches!(dup_err, FeatureError::InvalidState(_)));
    }

    #[test]
    fn close_tab_updates_active_and_excludes_incognito_from_recently_closed() {
        let mut mgr = TabManager::new();
        mgr.open_tab(
            TabId::new(1),
            ProfileMode::Normal,
            url("https://one.example"),
            "One",
            false,
        )
        .unwrap();
        mgr.open_tab(
            TabId::new(2),
            ProfileMode::Incognito,
            url("https://secret.example"),
            "Secret",
            false,
        )
        .unwrap();
        mgr.open_tab(
            TabId::new(3),
            ProfileMode::Normal,
            url("https://three.example"),
            "Three",
            false,
        )
        .unwrap();

        // Close Incognito tab (index 1) while active is 3.
        mgr.activate_tab(TabId::new(2)).unwrap();
        let closed_incognito = mgr.close_tab(TabId::new(2), 100).unwrap();
        assert_eq!(closed_incognito.profile, ProfileMode::Incognito);
        assert!(mgr.recently_closed().is_empty());
        assert_eq!(mgr.active_tab_id(), Some(TabId::new(3)));

        // Close Normal tab 3 (last tab) -> active falls back to tab 1.
        mgr.close_tab(TabId::new(3), 101).unwrap();
        assert_eq!(mgr.recently_closed().len(), 1);
        assert_eq!(mgr.active_tab_id(), Some(TabId::new(1)));

        // Close remaining tab 1 -> active becomes None.
        mgr.close_tab(TabId::new(1), 102).unwrap();
        assert_eq!(mgr.active_tab_id(), None);
        assert_eq!(mgr.recently_closed().len(), 2);
    }

    #[test]
    fn recently_closed_is_bounded_and_reopen_restores_or_clears_group() {
        let mut mgr = TabManager::new();
        for i in 1..=40_u64 {
            let id = TabId::new(i);
            mgr.open_tab(
                id,
                ProfileMode::Normal,
                url(&format!("https://t{i}.example")),
                format!("Tab {i}"),
                false,
            )
            .unwrap();
            mgr.close_tab(id, i.cast_signed()).unwrap();
        }
        assert_eq!(mgr.recently_closed().len(), MAX_RECENTLY_CLOSED_TABS);

        let gid = mgr.create_group("Work", TabGroupColor::Blue);
        mgr.open_tab(
            TabId::new(100),
            ProfileMode::Normal,
            url("https://work.example"),
            "Work",
            false,
        )
        .unwrap();
        mgr.assign_tab_to_group(TabId::new(100), gid).unwrap();
        mgr.close_tab(TabId::new(100), 200).unwrap();

        // Group still exists -> group_id restored.
        let (reopened, _) = mgr
            .reopen_last_closed_tab(TabId::new(101))
            .unwrap()
            .unwrap();
        assert_eq!(reopened.group_id, Some(gid));

        // Close again, remove empty group, then reopen -> group_id cleared.
        mgr.close_tab(TabId::new(101), 201).unwrap();
        assert_eq!(mgr.remove_empty_groups(), 1);
        let (reopened2, _) = mgr
            .reopen_last_closed_tab(TabId::new(102))
            .unwrap()
            .unwrap();
        assert_eq!(reopened2.group_id, None);
    }

    #[test]
    fn reopen_closed_tab_at_restores_chosen_entry_and_leaves_others() {
        let mut mgr = TabManager::new();
        for i in 1..=3_u64 {
            let id = TabId::new(i);
            mgr.open_tab(
                id,
                ProfileMode::Normal,
                url(&format!("https://t{i}.example")),
                format!("Tab {i}"),
                false,
            )
            .unwrap();
            mgr.close_tab(id, i.cast_signed()).unwrap();
        }
        // Oldest-first stack: [Tab 1, Tab 2, Tab 3]. Restore the middle one.
        let (reopened, record) = mgr
            .reopen_closed_tab_at(1, TabId::new(50))
            .unwrap()
            .unwrap();
        assert_eq!(reopened.title, "Tab 2");
        assert_eq!(record.title, "Tab 2");
        let remaining: Vec<&str> = mgr
            .recently_closed()
            .iter()
            .map(|r| r.title.as_str())
            .collect();
        assert_eq!(remaining, vec!["Tab 1", "Tab 3"]);
        assert_eq!(mgr.active_tab().map(|t| t.id), Some(TabId::new(50)));
        // Out-of-range index is a harmless no-op.
        assert!(
            mgr.reopen_closed_tab_at(9, TabId::new(51))
                .unwrap()
                .is_none()
        );
        assert_eq!(mgr.recently_closed().len(), 2);
        // Duplicate live id is rejected without consuming the entry.
        assert!(mgr.reopen_closed_tab_at(0, TabId::new(50)).is_err());
        assert_eq!(mgr.recently_closed().len(), 2);
    }

    #[test]
    fn pinning_ungroups_and_reorder_respects_partition() {
        let mut mgr = TabManager::new();
        let gid = mgr.create_group("Docs", TabGroupColor::Teal);

        for i in 1..=4_u64 {
            mgr.open_tab(
                TabId::new(i),
                ProfileMode::Normal,
                url(&format!("https://{i}.example")),
                format!("T{i}"),
                false,
            )
            .unwrap();
        }
        mgr.assign_tab_to_group(TabId::new(3), gid).unwrap();

        // Pinning tab 3 ungroups it and moves it to index 0 (end of pinned prefix).
        mgr.set_pinned(TabId::new(3), true).unwrap();
        assert_eq!(mgr.get_tab(TabId::new(3)).unwrap().group_id, None);
        assert!(mgr.get_tab(TabId::new(3)).unwrap().pinned);
        assert_eq!(mgr.tabs()[0].id, TabId::new(3));

        // Attempting to assign a pinned tab to a group fails with InvalidState.
        let err = mgr.assign_tab_to_group(TabId::new(3), gid).unwrap_err();
        assert!(matches!(err, FeatureError::InvalidState(_)));

        // Pin tab 4 too; pinned prefix is [3, 4], unpinned is [1, 2].
        mgr.set_pinned(TabId::new(4), true).unwrap();
        // Reordering pinned tab 3 to index 3 clamps to end of pinned prefix (index 1).
        mgr.reorder_tab(TabId::new(3), 3).unwrap();
        assert_eq!(
            mgr.tabs().iter().map(|t| t.id.get()).collect::<Vec<_>>(),
            vec![4, 3, 1, 2]
        );

        // Reordering unpinned tab 2 to index 0 clamps to start of unpinned region (index 2).
        mgr.reorder_tab(TabId::new(2), 0).unwrap();
        assert_eq!(
            mgr.tabs().iter().map(|t| t.id.get()).collect::<Vec<_>>(),
            vec![4, 3, 2, 1]
        );

        // Unpinning tab 4 moves it to start of unpinned region.
        mgr.set_pinned(TabId::new(4), false).unwrap();
        assert_eq!(
            mgr.tabs().iter().map(|t| t.id.get()).collect::<Vec<_>>(),
            vec![3, 4, 2, 1]
        );
    }

    #[test]
    fn duplicate_bulk_close_navigation_and_search() {
        let mut mgr = TabManager::new();
        let gid = mgr.create_group("Dev", TabGroupColor::Purple);

        mgr.open_tab(
            TabId::new(1),
            ProfileMode::Normal,
            url("https://pinned.example"),
            "Pinned",
            true,
        )
        .unwrap();
        mgr.open_tab(
            TabId::new(2),
            ProfileMode::Normal,
            url("https://rust-lang.org"),
            "Rust",
            false,
        )
        .unwrap();
        mgr.assign_tab_to_group(TabId::new(2), gid).unwrap();
        mgr.open_tab(
            TabId::new(3),
            ProfileMode::Normal,
            url("https://petal.dev"),
            "Petal",
            false,
        )
        .unwrap();

        // Duplicate tab 2 -> inserted immediately after tab 2 with same group.
        let dup = mgr.duplicate_tab(TabId::new(2), TabId::new(4)).unwrap();
        assert_eq!(dup.group_id, Some(gid));
        assert_eq!(
            mgr.tabs().iter().map(|t| t.id.get()).collect::<Vec<_>>(),
            vec![1, 2, 4, 3]
        );

        // Next/prev wrap around.
        mgr.activate_tab(TabId::new(3)).unwrap();
        assert_eq!(mgr.next_tab(), Some(TabId::new(1)));
        mgr.activate_tab(TabId::new(1)).unwrap();
        assert_eq!(mgr.prev_tab(), Some(TabId::new(3)));

        // Search case-insensitively across title and URL.
        assert_eq!(mgr.find_tabs("RUST").len(), 2);
        assert_eq!(mgr.find_tabs("petal.DEV").len(), 1);
        assert!(mgr.find_tabs("   ").is_empty());

        // Close tabs to right of tab 2 -> closes 4 and 3, keeps 1 and 2.
        let closed_right = mgr.close_tabs_to_right(TabId::new(2), 300).unwrap();
        assert_eq!(closed_right, vec![TabId::new(4), TabId::new(3)]);
        assert_eq!(mgr.tab_count(), 2);

        // Close other tabs keeping tab 2 -> skips pinned tab 1.
        let closed_other = mgr.close_other_tabs(TabId::new(2), 301).unwrap();
        assert!(closed_other.is_empty());
        assert_eq!(mgr.tab_count(), 2);

        // Update navigation.
        let new_hist = SerializedHistory {
            entries: vec![HistoryEntry {
                target: NavigationTarget::NativeHome,
                title: "Home".to_owned(),
                scroll_y_px: 120,
            }],
            current_index: 0,
        };
        mgr.update_tab_navigation(
            TabId::new(2),
            NavigationTarget::NativeHome,
            "Home",
            new_hist.clone(),
        )
        .unwrap();
        assert_eq!(mgr.get_tab(TabId::new(2)).unwrap().history, new_hist);
    }

    #[test]
    fn group_management_and_close_group() {
        let mut mgr = TabManager::new();
        let gid = mgr.create_group("Research", TabGroupColor::Amber);
        assert_eq!(TabGroupColor::Amber.rgb(), 0x00D9_7706);

        mgr.rename_group(gid, "Deep Research").unwrap();
        mgr.recolor_group(gid, TabGroupColor::Green).unwrap();
        assert!(!mgr.get_group(gid).unwrap().collapsed);
        assert!(mgr.toggle_group_collapsed(gid).unwrap());
        mgr.set_group_collapsed(gid, false).unwrap();
        assert!(!mgr.get_group(gid).unwrap().collapsed);
        assert_eq!(mgr.get_group(gid).unwrap().title, "Deep Research");
        assert_eq!(mgr.get_group(gid).unwrap().color, TabGroupColor::Green);

        mgr.open_tab(
            TabId::new(10),
            ProfileMode::Normal,
            url("https://r1.example"),
            "R1",
            false,
        )
        .unwrap();
        mgr.open_tab(
            TabId::new(11),
            ProfileMode::Normal,
            url("https://r2.example"),
            "R2",
            false,
        )
        .unwrap();
        mgr.assign_tab_to_group(TabId::new(10), gid).unwrap();
        mgr.assign_tab_to_group(TabId::new(11), gid).unwrap();
        assert_eq!(mgr.tabs_in_group(gid).len(), 2);

        mgr.ungroup_tab(TabId::new(10)).unwrap();
        assert_eq!(mgr.tabs_in_group(gid).len(), 1);

        let closed = mgr.close_group(gid, 500).unwrap();
        assert_eq!(closed, vec![TabId::new(11)]);
        assert!(mgr.get_group(gid).is_none());
        assert_eq!(mgr.groups().len(), 0);
    }

    #[test]
    fn session_snapshot_excludes_incognito_and_restore_remaps_groups() {
        let mut mgr = TabManager::new();
        let normal_gid = mgr.create_group("NormalGrp", TabGroupColor::Pink);
        let incog_gid = mgr.create_group("IncogGrp", TabGroupColor::Red);
        mgr.set_group_collapsed(normal_gid, true).unwrap();

        mgr.open_tab(
            TabId::new(1),
            ProfileMode::Normal,
            url("https://pinned.example"),
            "Pinned",
            true,
        )
        .unwrap();
        mgr.open_tab(
            TabId::new(2),
            ProfileMode::Normal,
            url("https://normal.example"),
            "Normal",
            false,
        )
        .unwrap();
        mgr.assign_tab_to_group(TabId::new(2), normal_gid).unwrap();

        mgr.open_tab(
            TabId::new(3),
            ProfileMode::Incognito,
            url("https://incognito.example"),
            "Incognito",
            false,
        )
        .unwrap();
        mgr.assign_tab_to_group(TabId::new(3), incog_gid).unwrap();
        mgr.activate_tab(TabId::new(2)).unwrap();

        let snapshot = mgr.snapshot_session(999);
        assert_eq!(snapshot.saved_at_secs, 999);
        assert_eq!(snapshot.tabs.len(), 2);
        assert_eq!(snapshot.groups.len(), 1);
        assert_eq!(snapshot.groups[0].title, "NormalGrp");
        assert!(snapshot.tabs[1].active);

        let mut restored_mgr = TabManager::new();
        // Pre-create a group so restored group ID must be remapped to 2.
        let existing_gid = restored_mgr.create_group("Existing", TabGroupColor::Slate);
        assert_eq!(existing_gid, TabGroupId::new(1));

        let mut next_id = 50_u64;
        let restored_ids = restored_mgr
            .restore_session(&snapshot, || {
                next_id += 1;
                TabId::new(next_id)
            })
            .unwrap();

        assert_eq!(restored_ids, vec![TabId::new(51), TabId::new(52)]);
        assert_eq!(restored_mgr.active_tab_id(), Some(TabId::new(52)));
        assert_eq!(restored_mgr.groups().len(), 2);

        let restored_tab = restored_mgr.get_tab(TabId::new(52)).unwrap();
        assert_eq!(restored_tab.group_id, Some(TabGroupId::new(2)));
        assert!(
            restored_mgr
                .get_group(TabGroupId::new(2))
                .unwrap()
                .collapsed
        );
    }

    #[test]
    fn take_all_tabs_and_adopt_tab_preserve_pinned_and_history() {
        let mut target = TabManager::new();
        target
            .open_tab(
                TabId::new(1),
                ProfileMode::Normal,
                url("https://target.example"),
                "Target",
                false,
            )
            .unwrap();

        let mut source = TabManager::new();
        let gid = source.create_group("Grp", TabGroupColor::Pink);
        source
            .open_tab(
                TabId::new(2),
                ProfileMode::Normal,
                url("https://pinned.example"),
                "Pinned Source",
                true,
            )
            .unwrap();
        source
            .open_tab(
                TabId::new(3),
                ProfileMode::Normal,
                url("https://other.example"),
                "Normal Source",
                false,
            )
            .unwrap();
        source.assign_tab_to_group(TabId::new(3), gid).unwrap();

        let moved = source.take_all_tabs();
        assert!(source.tabs().is_empty());
        assert_eq!(source.active_tab_id(), None);
        assert_eq!(moved.len(), 2);

        for tab in moved {
            target.adopt_tab(tab).unwrap();
        }
        assert_eq!(target.active_tab_id(), Some(TabId::new(1)));
        let ids: Vec<u64> = target.tabs().iter().map(|t| t.id.get()).collect();
        // Pinned tab (2) inserted at pinned boundary ahead of normal tabs (1, 3).
        assert_eq!(ids, vec![2, 1, 3]);
        assert_eq!(target.get_tab(TabId::new(3)).unwrap().group_id, None);
        assert!(
            target
                .adopt_tab(ManagedTab {
                    id: TabId::new(3),
                    profile: ProfileMode::Normal,
                    target: url("https://dup.example"),
                    title: "Dup".to_owned(),
                    pinned: false,
                    group_id: None,
                    history: SerializedHistory {
                        entries: Vec::new(),
                        current_index: 0,
                    },
                })
                .is_err()
        );
    }
}
