//! Deterministic, zero-network in-memory [`EngineAdapter`] simulator (`MockEngine`).
//!
//! Tracks per-tab simulated USS/PSS, renderer process pool slots, 4-state lifecycle transitions,
//! `HostZoomMap` zoom levels, audio muting, navigation stacks, find-in-page, `DevTools`,
//! print-to-PDF, extension service workers, memory pressure purges, and event callbacks.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::engine::{
    CreateTabRequest, DEFAULT_ZOOM_FACTOR, EngineAdapter, EngineError, EngineEvent,
    EngineEventCallback, FindInPageOptions, FindInPageResult, HistoryEntry, MAX_ZOOM_FACTOR,
    MIN_ZOOM_FACTOR, MemoryPressureLevel, MemoryPurgeReport, NavigationTarget, PrintToPdfOptions,
    ProfileMode, ReloadMode, RendererProcessInfo, SerializedHistory, TabId, TabLifecycleState,
    TabSnapshot,
};
use crate::thread_affinity::ThreadAffinityGuard;

const ACTIVE_TAB_USS_BYTES: u64 = 48 * 1024 * 1024;
const ACTIVE_TAB_PSS_BYTES: u64 = 54 * 1024 * 1024;
const THROTTLED_TAB_USS_BYTES: u64 = 34 * 1024 * 1024;
const THROTTLED_TAB_PSS_BYTES: u64 = 40 * 1024 * 1024;
const FROZEN_TAB_USS_BYTES: u64 = 14 * 1024 * 1024;
const FROZEN_TAB_PSS_BYTES: u64 = 18 * 1024 * 1024;
const DEVTOOLS_EXTRA_USS_BYTES: u64 = 12 * 1024 * 1024;
const EXTENSION_WORKER_USS_BYTES: u64 = 8 * 1024 * 1024;

/// Configuration knobs for [`MockEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MockEngineConfig {
    /// Maximum concurrent renderer pool slots before normal tabs share an existing process.
    pub max_renderer_pool_slots: usize,
    /// First synthetic PID assigned to simulated renderer processes.
    pub initial_pid: u32,
}

impl Default for MockEngineConfig {
    fn default() -> Self {
        Self {
            max_renderer_pool_slots: 16,
            initial_pid: 10_000,
        }
    }
}

#[derive(Debug, Clone)]
struct MockTabState {
    id: TabId,
    profile: ProfileMode,
    lifecycle: TabLifecycleState,
    pinned: bool,
    audio_muted: bool,
    zoom_factor: f64,
    devtools_open: bool,
    renderer_pid: Option<u32>,
    history: Vec<HistoryEntry>,
    history_index: usize,
    mock_document_text: String,
    active_find_query: Option<String>,
    active_find_ordinal: u32,
}

impl MockTabState {
    fn current_target(&self) -> &NavigationTarget {
        &self.history[self.history_index].target
    }

    fn memory_footprint(&self) -> (u64, u64) {
        if self.renderer_pid.is_none() || self.current_target().is_native_surface() {
            return (0, 0);
        }
        let (unique_bytes, proportional_bytes) = match self.lifecycle {
            TabLifecycleState::Active => (ACTIVE_TAB_USS_BYTES, ACTIVE_TAB_PSS_BYTES),
            TabLifecycleState::BackgroundThrottled => {
                (THROTTLED_TAB_USS_BYTES, THROTTLED_TAB_PSS_BYTES)
            }
            TabLifecycleState::Frozen => (FROZEN_TAB_USS_BYTES, FROZEN_TAB_PSS_BYTES),
            TabLifecycleState::Discarded => (0, 0),
        };
        let extra = if self.devtools_open && unique_bytes > 0 {
            DEVTOOLS_EXTRA_USS_BYTES
        } else {
            0
        };
        (unique_bytes + extra, proportional_bytes + extra)
    }

    fn to_snapshot(&self) -> TabSnapshot {
        let (uss, pss) = self.memory_footprint();
        TabSnapshot {
            id: self.id,
            profile: self.profile,
            target: self.current_target().clone(),
            lifecycle: self.lifecycle,
            pinned: self.pinned,
            audio_muted: self.audio_muted,
            zoom_factor: self.zoom_factor,
            devtools_open: self.devtools_open,
            renderer_pid: self.renderer_pid,
            can_go_back: self.history_index > 0,
            can_go_forward: self.history_index + 1 < self.history.len(),
            simulated_uss_bytes: uss,
            simulated_pss_bytes: pss,
        }
    }
}

#[derive(Debug, Clone)]
struct MockRendererSlot {
    pid: u32,
    profile: ProfileMode,
    attached_tabs: Vec<TabId>,
}

/// Deterministic, zero-network in-memory implementation of [`EngineAdapter`].
///
/// Bound to the creating OS thread via [`ThreadAffinityGuard`] (`!Send`, `!Sync`).
pub struct MockEngine {
    affinity: ThreadAffinityGuard,
    config: MockEngineConfig,
    next_tab_id: u64,
    next_pid: u32,
    shut_down: bool,
    tabs: BTreeMap<TabId, MockTabState>,
    renderers: BTreeMap<u32, MockRendererSlot>,
    host_zoom_map: HashMap<String, f64>,
    extension_workers: BTreeSet<String>,
    events: Vec<EngineEvent>,
    event_callback: Option<EngineEventCallback>,
}

impl std::fmt::Debug for MockEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockEngine")
            .field("config", &self.config)
            .field("tab_count", &self.tabs.len())
            .field("renderer_count", &self.renderers.len())
            .field("extension_workers", &self.extension_workers.len())
            .field("shut_down", &self.shut_down)
            .finish_non_exhaustive()
    }
}

impl Default for MockEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl MockEngine {
    /// Creates a new [`MockEngine`] with default pool configuration and zero renderers.
    pub fn new() -> Self {
        Self::with_config(MockEngineConfig::default())
    }

    /// Creates a new [`MockEngine`] with explicit pool and PID configuration.
    pub fn with_config(config: MockEngineConfig) -> Self {
        Self {
            affinity: ThreadAffinityGuard::current(),
            config,
            next_tab_id: 1,
            next_pid: config.initial_pid,
            shut_down: false,
            tabs: BTreeMap::new(),
            renderers: BTreeMap::new(),
            host_zoom_map: HashMap::new(),
            extension_workers: BTreeSet::new(),
            events: Vec::new(),
            event_callback: None,
        }
    }

    /// Returns whether [`EngineAdapter::shutdown`] has completed.
    pub fn is_shut_down(&self) -> bool {
        self.affinity.assert_same_thread();
        self.shut_down
    }

    /// Sets simulated document text for a tab to exercise deterministic find-in-page and PDF export.
    pub fn set_mock_document_text(
        &mut self,
        tab: TabId,
        text: impl Into<String>,
    ) -> Result<(), EngineError> {
        self.ensure_running()?;
        let state = self
            .tabs
            .get_mut(&tab)
            .ok_or(EngineError::TabNotFound(tab))?;
        state.mock_document_text = text.into();
        state.active_find_query = None;
        state.active_find_ordinal = 0;
        Ok(())
    }

    /// Registers a simulated extension service worker for termination and memory-pressure tests.
    pub fn register_mock_extension_worker(
        &mut self,
        extension_id: impl Into<String>,
    ) -> Result<(), EngineError> {
        self.ensure_running()?;
        self.extension_workers.insert(extension_id.into());
        Ok(())
    }

    /// Returns the number of currently active simulated extension service workers.
    pub fn active_extension_worker_count(&self) -> usize {
        self.affinity.assert_same_thread();
        self.extension_workers.len()
    }

    /// Returns the total simulated renderer USS across all live tabs and extension workers.
    pub fn total_simulated_uss_bytes(&self) -> u64 {
        self.affinity.assert_same_thread();
        let tab_uss: u64 = self.tabs.values().map(|tab| tab.memory_footprint().0).sum();
        let worker_uss = (self.extension_workers.len() as u64) * EXTENSION_WORKER_USS_BYTES;
        tab_uss + worker_uss
    }

    /// Returns the total simulated renderer PSS across all live tabs and extension workers.
    pub fn total_simulated_pss_bytes(&self) -> u64 {
        self.affinity.assert_same_thread();
        let tab_pss: u64 = self.tabs.values().map(|tab| tab.memory_footprint().1).sum();
        let worker_pss = (self.extension_workers.len() as u64) * EXTENSION_WORKER_USS_BYTES;
        tab_pss + worker_pss
    }

    /// Returns the `HostZoomMap` value recorded for a host, if customized.
    pub fn host_zoom(&self, host: &str) -> Option<f64> {
        self.affinity.assert_same_thread();
        self.host_zoom_map.get(&host.to_ascii_lowercase()).copied()
    }

    /// Returns recently recorded [`EngineEvent`] items in chronological order.
    pub fn recorded_events(&self) -> &[EngineEvent] {
        self.affinity.assert_same_thread();
        &self.events
    }

    /// Clears the internal recorded event log.
    pub fn clear_recorded_events(&mut self) {
        self.affinity.assert_same_thread();
        self.events.clear();
    }

    fn ensure_running(&self) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        if self.shut_down {
            Err(EngineError::EngineShutDown)
        } else {
            Ok(())
        }
    }

    fn emit(&mut self, event: EngineEvent) {
        crate::engine::record_diagnostic_event(&mut self.events, event.clone());
        if let Some(ref mut cb) = self.event_callback {
            cb(event);
        }
    }

    fn validate_target(target: &NavigationTarget) -> Result<(), EngineError> {
        if let NavigationTarget::Url(url) = target
            && url.trim().is_empty()
        {
            return Err(EngineError::InvalidTarget("empty URL".to_owned()));
        }
        Ok(())
    }

    fn acquire_renderer(&mut self, tab: TabId, profile: ProfileMode, force_new_pid: bool) -> u32 {
        if !force_new_pid && self.renderers.len() >= self.config.max_renderer_pool_slots {
            // Reuse the least-loaded renderer slot matching the exact profile (never mix Normal & Incognito).
            if let Some(slot) = self
                .renderers
                .values_mut()
                .filter(|s| s.profile == profile)
                .min_by_key(|s| s.attached_tabs.len())
            {
                if !slot.attached_tabs.contains(&tab) {
                    slot.attached_tabs.push(tab);
                }
                return slot.pid;
            }
        }

        let pid = self.next_pid;
        self.next_pid = self.next_pid.saturating_add(1);
        self.renderers.insert(
            pid,
            MockRendererSlot {
                pid,
                profile,
                attached_tabs: vec![tab],
            },
        );
        pid
    }

    fn detach_renderer(&mut self, tab: TabId, pid: u32) {
        let remove_slot = if let Some(slot) = self.renderers.get_mut(&pid) {
            slot.attached_tabs.retain(|id| *id != tab);
            slot.attached_tabs.is_empty()
        } else {
            false
        };
        if remove_slot {
            self.renderers.remove(&pid);
        }
    }

    fn sync_tab_renderer_for_target(&mut self, tab: TabId) {
        let Some((profile, is_native, lifecycle, current_pid)) = self.tabs.get(&tab).map(|s| {
            (
                s.profile,
                s.current_target().is_native_surface(),
                s.lifecycle,
                s.renderer_pid,
            )
        }) else {
            return;
        };

        let needs_renderer = !is_native && lifecycle != TabLifecycleState::Discarded;
        match (needs_renderer, current_pid) {
            (true, None) => {
                let pid = self.acquire_renderer(tab, profile, false);
                if let Some(state) = self.tabs.get_mut(&tab) {
                    state.renderer_pid = Some(pid);
                }
            }
            (false, Some(pid)) => {
                self.detach_renderer(tab, pid);
                if let Some(state) = self.tabs.get_mut(&tab) {
                    state.renderer_pid = None;
                }
            }
            _ => {}
        }
    }

    fn default_title_for(target: &NavigationTarget) -> String {
        match target {
            NavigationTarget::NativeHome => "Petal Home".to_owned(),
            NavigationTarget::NativeBookmarks => "Bookmarks".to_owned(),
            NavigationTarget::NativeDownloads => "Downloads".to_owned(),
            NavigationTarget::NativeHistory => "History".to_owned(),
            NavigationTarget::NativeImportPasswords => "Import Passwords".to_owned(),
            NavigationTarget::Url(url) => url.clone(),
        }
    }
}

impl EngineAdapter for MockEngine {
    fn create_tab(&mut self, request: CreateTabRequest) -> Result<TabId, EngineError> {
        self.ensure_running()?;
        Self::validate_target(&request.initial_target)?;

        let id = TabId::new(self.next_tab_id);
        self.next_tab_id = self.next_tab_id.saturating_add(1);

        let host_key = request.initial_target.host_key();
        let zoom_factor = self
            .host_zoom_map
            .get(&host_key)
            .copied()
            .unwrap_or(DEFAULT_ZOOM_FACTOR);

        let is_native = request.initial_target.is_native_surface();
        let renderer_pid = if is_native {
            None
        } else {
            Some(self.acquire_renderer(id, request.profile, false))
        };

        let title = Self::default_title_for(&request.initial_target);
        let state = MockTabState {
            id,
            profile: request.profile,
            lifecycle: TabLifecycleState::Active,
            pinned: request.pinned,
            audio_muted: false,
            zoom_factor,
            devtools_open: false,
            renderer_pid,
            history: vec![HistoryEntry {
                target: request.initial_target.clone(),
                title: title.clone(),
                scroll_y_px: 0,
            }],
            history_index: 0,
            mock_document_text: title,
            active_find_query: None,
            active_find_ordinal: 0,
        };
        self.tabs.insert(id, state);
        self.emit(EngineEvent::TabCreated {
            tab: id,
            profile: request.profile,
        });
        self.emit(EngineEvent::NavigationCommitted {
            tab: id,
            target: request.initial_target,
        });
        Ok(id)
    }

    fn destroy_tab(&mut self, tab: TabId) -> Result<(), EngineError> {
        self.ensure_running()?;
        let removed = self
            .tabs
            .remove(&tab)
            .ok_or(EngineError::TabNotFound(tab))?;
        if let Some(pid) = removed.renderer_pid {
            self.detach_renderer(tab, pid);
        }
        self.emit(EngineEvent::TabDestroyed { tab });
        Ok(())
    }

    fn navigate(&mut self, tab: TabId, target: NavigationTarget) -> Result<(), EngineError> {
        self.ensure_running()?;
        Self::validate_target(&target)?;

        let host_key = target.host_key();
        let host_zoom = self
            .host_zoom_map
            .get(&host_key)
            .copied()
            .unwrap_or(DEFAULT_ZOOM_FACTOR);

        let previous_lifecycle = {
            let state = self
                .tabs
                .get_mut(&tab)
                .ok_or(EngineError::TabNotFound(tab))?;
            let prev = state.lifecycle;
            state.history.truncate(state.history_index + 1);
            let title = Self::default_title_for(&target);
            state.history.push(HistoryEntry {
                target: target.clone(),
                title: title.clone(),
                scroll_y_px: 0,
            });
            state.history_index = state.history.len() - 1;
            state.zoom_factor = host_zoom;
            state.mock_document_text = title;
            state.active_find_query = None;
            state.active_find_ordinal = 0;
            if state.lifecycle == TabLifecycleState::Discarded {
                state.lifecycle = TabLifecycleState::Active;
            }
            prev
        };

        self.sync_tab_renderer_for_target(tab);
        if previous_lifecycle == TabLifecycleState::Discarded {
            self.emit(EngineEvent::LifecycleChanged {
                tab,
                from: TabLifecycleState::Discarded,
                to: TabLifecycleState::Active,
            });
        }
        self.emit(EngineEvent::NavigationCommitted { tab, target });
        Ok(())
    }

    fn go_back(&mut self, tab: TabId) -> Result<bool, EngineError> {
        self.ensure_running()?;
        let committed = {
            let state = self
                .tabs
                .get_mut(&tab)
                .ok_or(EngineError::TabNotFound(tab))?;
            if state.history_index == 0 {
                return Ok(false);
            }
            state.history_index -= 1;
            let target = state.current_target().clone();
            let host_key = target.host_key();
            state.zoom_factor = self
                .host_zoom_map
                .get(&host_key)
                .copied()
                .unwrap_or(DEFAULT_ZOOM_FACTOR);
            state.active_find_query = None;
            state.active_find_ordinal = 0;
            target
        };
        self.sync_tab_renderer_for_target(tab);
        self.emit(EngineEvent::NavigationCommitted {
            tab,
            target: committed,
        });
        Ok(true)
    }

    fn go_forward(&mut self, tab: TabId) -> Result<bool, EngineError> {
        self.ensure_running()?;
        let committed = {
            let state = self
                .tabs
                .get_mut(&tab)
                .ok_or(EngineError::TabNotFound(tab))?;
            if state.history_index + 1 >= state.history.len() {
                return Ok(false);
            }
            state.history_index += 1;
            let target = state.current_target().clone();
            let host_key = target.host_key();
            state.zoom_factor = self
                .host_zoom_map
                .get(&host_key)
                .copied()
                .unwrap_or(DEFAULT_ZOOM_FACTOR);
            state.active_find_query = None;
            state.active_find_ordinal = 0;
            target
        };
        self.sync_tab_renderer_for_target(tab);
        self.emit(EngineEvent::NavigationCommitted {
            tab,
            target: committed,
        });
        Ok(true)
    }

    fn serialize_history(&self, tab: TabId) -> Result<SerializedHistory, EngineError> {
        self.ensure_running()?;
        let state = self.tabs.get(&tab).ok_or(EngineError::TabNotFound(tab))?;
        Ok(SerializedHistory {
            entries: state.history.clone(),
            current_index: state.history_index,
        })
    }

    fn restore_history(
        &mut self,
        tab: TabId,
        history: SerializedHistory,
    ) -> Result<(), EngineError> {
        self.ensure_running()?;
        if history.entries.is_empty() || history.current_index >= history.entries.len() {
            return Err(EngineError::InvalidArgument(
                "serialized history must be non-empty with valid current_index".to_owned(),
            ));
        }
        for entry in &history.entries {
            Self::validate_target(&entry.target)?;
        }

        let committed = {
            let state = self
                .tabs
                .get_mut(&tab)
                .ok_or(EngineError::TabNotFound(tab))?;
            state.history = history.entries;
            state.history_index = history.current_index;
            let target = state.current_target().clone();
            state
                .mock_document_text
                .clone_from(&state.history[state.history_index].title);
            let host_key = target.host_key();
            state.zoom_factor = self
                .host_zoom_map
                .get(&host_key)
                .copied()
                .unwrap_or(DEFAULT_ZOOM_FACTOR);
            target
        };
        self.sync_tab_renderer_for_target(tab);
        self.emit(EngineEvent::NavigationCommitted {
            tab,
            target: committed,
        });
        Ok(())
    }

    fn set_lifecycle_state(
        &mut self,
        tab: TabId,
        target_state: TabLifecycleState,
    ) -> Result<(), EngineError> {
        self.ensure_running()?;
        let from = {
            let state = self
                .tabs
                .get_mut(&tab)
                .ok_or(EngineError::TabNotFound(tab))?;
            let prev = state.lifecycle;
            if prev == target_state {
                return Ok(());
            }
            state.lifecycle = target_state;
            if target_state == TabLifecycleState::Discarded {
                state.devtools_open = false;
                state.active_find_query = None;
                state.active_find_ordinal = 0;
            }
            prev
        };

        self.sync_tab_renderer_for_target(tab);
        self.emit(EngineEvent::LifecycleChanged {
            tab,
            from,
            to: target_state,
        });
        Ok(())
    }

    fn reload(&mut self, tab: TabId, mode: ReloadMode) -> Result<(), EngineError> {
        self.ensure_running()?;
        let (profile, is_native, old_pid, was_discarded) = {
            let state = self
                .tabs
                .get_mut(&tab)
                .ok_or(EngineError::TabNotFound(tab))?;
            let was_discarded = state.lifecycle == TabLifecycleState::Discarded;
            if was_discarded {
                state.lifecycle = TabLifecycleState::Active;
            }
            (
                state.profile,
                state.current_target().is_native_surface(),
                state.renderer_pid,
                was_discarded,
            )
        };

        let new_pid = if is_native {
            None
        } else if mode == ReloadMode::CleanProcess {
            if let Some(pid) = old_pid {
                self.detach_renderer(tab, pid);
            }
            let fresh_pid = self.acquire_renderer(tab, profile, true);
            if let Some(state) = self.tabs.get_mut(&tab) {
                state.renderer_pid = Some(fresh_pid);
            }
            Some(fresh_pid)
        } else {
            self.sync_tab_renderer_for_target(tab);
            self.tabs.get(&tab).and_then(|s| s.renderer_pid)
        };

        if was_discarded {
            self.emit(EngineEvent::LifecycleChanged {
                tab,
                from: TabLifecycleState::Discarded,
                to: TabLifecycleState::Active,
            });
        }
        self.emit(EngineEvent::TabReloaded {
            tab,
            mode,
            renderer_pid: new_pid,
        });
        Ok(())
    }

    fn set_audio_muted(&mut self, tab: TabId, muted: bool) -> Result<(), EngineError> {
        self.ensure_running()?;
        let state = self
            .tabs
            .get_mut(&tab)
            .ok_or(EngineError::TabNotFound(tab))?;
        if state.audio_muted != muted {
            state.audio_muted = muted;
            self.emit(EngineEvent::AudioMuteChanged { tab, muted });
        }
        Ok(())
    }

    fn is_audio_muted(&self, tab: TabId) -> Result<bool, EngineError> {
        self.ensure_running()?;
        let state = self.tabs.get(&tab).ok_or(EngineError::TabNotFound(tab))?;
        Ok(state.audio_muted)
    }

    fn set_zoom_level(&mut self, tab: TabId, zoom_factor: f64) -> Result<(), EngineError> {
        self.ensure_running()?;
        if !zoom_factor.is_finite() || !(MIN_ZOOM_FACTOR..=MAX_ZOOM_FACTOR).contains(&zoom_factor) {
            return Err(EngineError::InvalidArgument(format!(
                "zoom_factor {zoom_factor} outside allowed range {MIN_ZOOM_FACTOR}..={MAX_ZOOM_FACTOR}"
            )));
        }

        let host_key = {
            let state = self.tabs.get(&tab).ok_or(EngineError::TabNotFound(tab))?;
            state.current_target().host_key()
        };
        self.host_zoom_map.insert(host_key.clone(), zoom_factor);

        for entry in self.tabs.values_mut() {
            if entry.current_target().host_key() == host_key {
                entry.zoom_factor = zoom_factor;
            }
        }
        self.emit(EngineEvent::ZoomChanged {
            tab,
            host: host_key,
            zoom_factor,
        });
        Ok(())
    }

    fn zoom_level(&self, tab: TabId) -> Result<f64, EngineError> {
        self.ensure_running()?;
        let state = self.tabs.get(&tab).ok_or(EngineError::TabNotFound(tab))?;
        Ok(state.zoom_factor)
    }

    fn find_in_page(
        &mut self,
        tab: TabId,
        query: &str,
        options: FindInPageOptions,
    ) -> Result<FindInPageResult, EngineError> {
        self.ensure_running()?;
        let state = self
            .tabs
            .get_mut(&tab)
            .ok_or(EngineError::TabNotFound(tab))?;
        if query.is_empty() {
            state.active_find_query = None;
            state.active_find_ordinal = 0;
            return Ok(FindInPageResult::default());
        }

        let total = if options.match_case {
            state.mock_document_text.matches(query).count()
        } else {
            state
                .mock_document_text
                .to_lowercase()
                .matches(&query.to_lowercase())
                .count()
        };
        let total_u32 = u32::try_from(total).unwrap_or(u32::MAX);
        if total_u32 == 0 {
            state.active_find_query = Some(query.to_owned());
            state.active_find_ordinal = 0;
            return Ok(FindInPageResult {
                active_match_ordinal: 0,
                total_matches: 0,
            });
        }

        let same_query = state.active_find_query.as_deref() == Some(query);
        let ordinal = if options.find_next && same_query && state.active_find_ordinal > 0 {
            if options.forward {
                if state.active_find_ordinal >= total_u32 {
                    1
                } else {
                    state.active_find_ordinal + 1
                }
            } else if state.active_find_ordinal <= 1 {
                total_u32
            } else {
                state.active_find_ordinal - 1
            }
        } else if options.forward {
            1
        } else {
            total_u32
        };

        state.active_find_query = Some(query.to_owned());
        state.active_find_ordinal = ordinal;
        Ok(FindInPageResult {
            active_match_ordinal: ordinal,
            total_matches: total_u32,
        })
    }

    fn stop_find_in_page(&mut self, tab: TabId) -> Result<(), EngineError> {
        self.ensure_running()?;
        let state = self
            .tabs
            .get_mut(&tab)
            .ok_or(EngineError::TabNotFound(tab))?;
        state.active_find_query = None;
        state.active_find_ordinal = 0;
        Ok(())
    }

    fn toggle_devtools(&mut self, tab: TabId) -> Result<bool, EngineError> {
        self.ensure_running()?;
        let open = {
            let state = self
                .tabs
                .get_mut(&tab)
                .ok_or(EngineError::TabNotFound(tab))?;
            if state.lifecycle == TabLifecycleState::Discarded {
                return Err(EngineError::InvalidArgument(
                    "cannot toggle DevTools on a discarded tab".to_owned(),
                ));
            }
            state.devtools_open = !state.devtools_open;
            state.devtools_open
        };
        self.emit(EngineEvent::DevToolsToggled { tab, open });
        Ok(open)
    }

    fn print_to_pdf(
        &mut self,
        tab: TabId,
        options: PrintToPdfOptions,
    ) -> Result<Vec<u8>, EngineError> {
        self.ensure_running()?;
        if !options.scale.is_finite() || !(0.1..=2.0).contains(&options.scale) {
            return Err(EngineError::InvalidArgument(
                "PDF print scale must be within 0.1..=2.0".to_owned(),
            ));
        }
        let state = self.tabs.get(&tab).ok_or(EngineError::TabNotFound(tab))?;
        if state.lifecycle == TabLifecycleState::Discarded {
            return Err(EngineError::InvalidArgument(
                "cannot export PDF from a discarded tab".to_owned(),
            ));
        }
        let target_label = match state.current_target() {
            NavigationTarget::NativeHome => "petal://home",
            NavigationTarget::NativeBookmarks => "petal://bookmarks",
            NavigationTarget::NativeDownloads => "petal://downloads",
            NavigationTarget::NativeHistory => "petal://history",
            NavigationTarget::NativeImportPasswords => "petal://import",
            NavigationTarget::Url(url) => url.as_str(),
        };
        let payload = format!(
            "%PDF-1.4\n% Petal headless print-to-PDF (tab={}, target={}, landscape={}, scale={:.2})\n%%EOF\n",
            tab.get(),
            target_label,
            options.landscape,
            options.scale
        );
        Ok(payload.into_bytes())
    }

    fn purge_memory(
        &mut self,
        level: MemoryPressureLevel,
    ) -> Result<MemoryPurgeReport, EngineError> {
        self.ensure_running()?;
        let before_uss = self.total_simulated_uss_bytes();
        let mut discarded_tabs = 0usize;
        let mut terminated_workers = 0usize;

        let tab_ids: Vec<TabId> = self.tabs.keys().copied().collect();
        for tab_id in tab_ids {
            let Some((lifecycle, pinned)) = self.tabs.get(&tab_id).map(|t| (t.lifecycle, t.pinned))
            else {
                continue;
            };
            match level {
                MemoryPressureLevel::Moderate => {
                    if lifecycle == TabLifecycleState::BackgroundThrottled {
                        self.set_lifecycle_state(tab_id, TabLifecycleState::Frozen)?;
                    }
                }
                MemoryPressureLevel::Critical => {
                    if !pinned
                        && lifecycle != TabLifecycleState::Active
                        && lifecycle != TabLifecycleState::Discarded
                    {
                        self.set_lifecycle_state(tab_id, TabLifecycleState::Discarded)?;
                        discarded_tabs += 1;
                    }
                }
            }
        }

        if level == MemoryPressureLevel::Critical {
            let workers: Vec<String> = self.extension_workers.iter().cloned().collect();
            for ext_id in workers {
                if self.terminate_extension_service_worker(&ext_id)? {
                    terminated_workers += 1;
                }
            }
        }

        let after_uss = self.total_simulated_uss_bytes();
        let report = MemoryPurgeReport {
            reclaimed_bytes: before_uss.saturating_sub(after_uss),
            discarded_tabs,
            terminated_workers,
        };
        self.emit(EngineEvent::MemoryPurged { level, report });
        Ok(report)
    }

    fn active_renderer_count(&self) -> u32 {
        self.affinity.assert_same_thread();
        u32::try_from(self.renderers.len()).unwrap_or(u32::MAX)
    }

    fn renderer_processes(&self) -> Vec<RendererProcessInfo> {
        self.affinity.assert_same_thread();
        self.renderers
            .values()
            .map(|slot| {
                let mut uss = 0u64;
                let mut pss = 0u64;
                for tab_id in &slot.attached_tabs {
                    if let Some(tab) = self.tabs.get(tab_id) {
                        let (tab_unique, tab_proportional) = tab.memory_footprint();
                        uss = uss.saturating_add(tab_unique);
                        pss = pss.saturating_add(tab_proportional);
                    }
                }
                RendererProcessInfo {
                    pid: slot.pid,
                    profile: slot.profile,
                    attached_tabs: slot.attached_tabs.clone(),
                    uss_bytes: uss,
                    pss_bytes: pss,
                }
            })
            .collect()
    }

    fn tab_snapshot(&self, tab: TabId) -> Option<TabSnapshot> {
        self.affinity.assert_same_thread();
        self.tabs.get(&tab).map(MockTabState::to_snapshot)
    }

    fn terminate_extension_service_worker(
        &mut self,
        extension_id: &str,
    ) -> Result<bool, EngineError> {
        self.ensure_running()?;
        let removed = self.extension_workers.remove(extension_id);
        if removed {
            self.emit(EngineEvent::ExtensionWorkerTerminated {
                extension_id: extension_id.to_owned(),
            });
        }
        Ok(removed)
    }

    fn set_event_callback(&mut self, callback: Option<EngineEventCallback>) {
        self.affinity.assert_same_thread();
        self.event_callback = callback;
    }

    fn shutdown(&mut self) -> Result<(), EngineError> {
        self.affinity.assert_same_thread();
        if self.shut_down {
            return Ok(());
        }
        let tab_ids: Vec<TabId> = self.tabs.keys().copied().collect();
        for tab in tab_ids {
            self.tabs.remove(&tab);
            self.emit(EngineEvent::TabDestroyed { tab });
        }
        self.renderers.clear();
        let workers: Vec<String> = self.extension_workers.iter().cloned().collect();
        self.extension_workers.clear();
        for ext_id in workers {
            self.emit(EngineEvent::ExtensionWorkerTerminated {
                extension_id: ext_id,
            });
        }
        self.shut_down = true;
        self.emit(EngineEvent::EngineShutdown);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    #[test]
    fn native_home_startup_spawns_zero_renderers() {
        let mut engine = MockEngine::new();
        let tab = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
            .expect("native home tab created");
        assert_eq!(engine.active_renderer_count(), 0);
        assert_eq!(engine.total_simulated_uss_bytes(), 0);
        let snap = engine.tab_snapshot(tab).expect("snapshot exists");
        assert_eq!(snap.renderer_pid, None);
        assert_eq!(snap.lifecycle, TabLifecycleState::Active);
    }

    #[test]
    fn normal_and_incognito_tabs_never_share_renderer_slots() {
        let mut engine = MockEngine::with_config(MockEngineConfig {
            max_renderer_pool_slots: 1,
            initial_pid: 5000,
        });
        let normal = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
                "https://example.org".to_owned(),
            )))
            .expect("normal tab created");
        let incognito = engine
            .create_tab(CreateTabRequest::incognito(NavigationTarget::Url(
                "https://example.org".to_owned(),
            )))
            .expect("incognito tab created");

        let n_snap = engine.tab_snapshot(normal).expect("normal snapshot");
        let i_snap = engine.tab_snapshot(incognito).expect("incognito snapshot");
        assert_ne!(n_snap.renderer_pid, i_snap.renderer_pid);
        assert_eq!(engine.active_renderer_count(), 2);
    }

    #[test]
    fn four_state_lifecycle_and_clean_process_reload_track_uss_and_pids() {
        let mut engine = MockEngine::new();
        let tab = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
                "https://rust-lang.org".to_owned(),
            )))
            .expect("tab created");

        let active_snap = engine.tab_snapshot(tab).expect("active");
        let initial_pid = active_snap.renderer_pid.expect("renderer pid assigned");

        engine
            .set_lifecycle_state(tab, TabLifecycleState::BackgroundThrottled)
            .expect("throttled");
        let throttled_uss = engine
            .tab_snapshot(tab)
            .expect("throttled")
            .simulated_uss_bytes;
        assert!(throttled_uss < active_snap.simulated_uss_bytes);

        engine
            .set_lifecycle_state(tab, TabLifecycleState::Frozen)
            .expect("frozen");
        let frozen_uss = engine
            .tab_snapshot(tab)
            .expect("frozen")
            .simulated_uss_bytes;
        assert!(frozen_uss < throttled_uss);

        engine
            .set_lifecycle_state(tab, TabLifecycleState::Discarded)
            .expect("discarded");
        let discarded = engine.tab_snapshot(tab).expect("discarded");
        assert_eq!(discarded.renderer_pid, None);
        assert_eq!(discarded.simulated_uss_bytes, 0);
        assert_eq!(engine.active_renderer_count(), 0);

        engine
            .reload(tab, ReloadMode::CleanProcess)
            .expect("clean reload");
        let reloaded = engine.tab_snapshot(tab).expect("reloaded");
        let new_pid = reloaded.renderer_pid.expect("new pid assigned");
        assert_ne!(new_pid, initial_pid);
        assert_eq!(reloaded.lifecycle, TabLifecycleState::Active);
    }

    #[test]
    fn history_back_forward_and_serialization_round_trip() {
        let mut engine = MockEngine::new();
        let tab = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
            .expect("home");
        engine
            .navigate(tab, NavigationTarget::Url("https://a.example".to_owned()))
            .expect("nav a");
        engine
            .navigate(tab, NavigationTarget::Url("https://b.example".to_owned()))
            .expect("nav b");

        assert!(engine.go_back(tab).expect("go back"));
        assert_eq!(
            engine.tab_snapshot(tab).expect("snap").target,
            NavigationTarget::Url("https://a.example".to_owned())
        );

        let serialized = engine.serialize_history(tab).expect("serialize");
        assert_eq!(serialized.entries.len(), 3);
        assert_eq!(serialized.current_index, 1);

        let restored_tab = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome))
            .expect("tab 2");
        engine
            .restore_history(restored_tab, serialized)
            .expect("restore");
        assert!(engine.go_forward(restored_tab).expect("go forward"));
        assert_eq!(
            engine.tab_snapshot(restored_tab).expect("snap 2").target,
            NavigationTarget::Url("https://b.example".to_owned())
        );
    }

    #[test]
    fn zoom_mute_find_devtools_pdf_purge_workers_and_shutdown() {
        let seen = Rc::new(RefCell::new(Vec::<EngineEvent>::new()));
        let seen_clone = Rc::clone(&seen);

        let mut engine = MockEngine::new();
        engine.set_event_callback(Some(Box::new(move |evt| {
            seen_clone.borrow_mut().push(evt);
        })));

        let tab1 = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
                "https://docs.example.org/intro".to_owned(),
            )))
            .expect("tab1");
        let tab2 = engine
            .create_tab(CreateTabRequest::normal(NavigationTarget::Url(
                "https://docs.example.org/api".to_owned(),
            )))
            .expect("tab2");

        // HostZoomMap applies across tabs sharing the same host.
        engine.set_zoom_level(tab1, 1.25).expect("zoom set");
        assert!((engine.zoom_level(tab2).expect("tab2 zoom") - 1.25).abs() < f64::EPSILON);

        // Audio mute.
        engine.set_audio_muted(tab1, true).expect("mute");
        assert!(engine.is_audio_muted(tab1).expect("is muted"));

        // Find-in-page.
        engine
            .set_mock_document_text(tab1, "Petal browser is fast. Petal uses low memory.")
            .expect("doc text");
        let r1 = engine
            .find_in_page(tab1, "petal", FindInPageOptions::default())
            .expect("find 1");
        assert_eq!(
            r1,
            FindInPageResult {
                active_match_ordinal: 1,
                total_matches: 2,
            }
        );
        let r2 = engine
            .find_in_page(
                tab1,
                "petal",
                FindInPageOptions {
                    match_case: false,
                    forward: true,
                    find_next: true,
                },
            )
            .expect("find 2");
        assert_eq!(r2.active_match_ordinal, 2);
        engine.stop_find_in_page(tab1).expect("stop find");

        // DevTools toggle + Print-to-PDF.
        assert!(engine.toggle_devtools(tab1).expect("open devtools"));
        let pdf = engine
            .print_to_pdf(tab1, PrintToPdfOptions::default())
            .expect("pdf export");
        assert!(pdf.starts_with(b"%PDF-1.4"));

        // Memory pressure purge + extension worker termination.
        engine
            .set_lifecycle_state(tab2, TabLifecycleState::BackgroundThrottled)
            .expect("bg");
        engine
            .register_mock_extension_worker("ext-adblock-helper")
            .expect("worker");
        let purge = engine
            .purge_memory(MemoryPressureLevel::Critical)
            .expect("critical purge");
        assert_eq!(purge.discarded_tabs, 1);
        assert_eq!(purge.terminated_workers, 1);
        assert!(purge.reclaimed_bytes > 0);

        // Clean shutdown leaves 0 renderers and rejects further calls.
        engine.shutdown().expect("shutdown");
        assert_eq!(engine.active_renderer_count(), 0);
        assert!(engine.is_shut_down());
        assert_eq!(
            engine.create_tab(CreateTabRequest::normal(NavigationTarget::NativeHome)),
            Err(EngineError::EngineShutDown)
        );
        assert!(
            seen.borrow()
                .iter()
                .any(|e| matches!(e, EngineEvent::EngineShutdown))
        );
    }
}
