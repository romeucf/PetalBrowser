//! Thread-affine `TabLifecycleManager` orchestrating the 4-state tab lifecycle machine,
//! 5-tier discard priority policy, deterministic injectable clock, and transactional
//! Rust/C++ state synchronization.

use std::collections::BTreeMap;
use std::fmt;

use crate::engine::{
    EngineAdapter, EngineError, MemoryPressureLevel, NavigationTarget, ProfileMode, TabId,
    TabLifecycleState,
};
use crate::lifecycle::clock::{Clock, LifecycleInstant};
use crate::lifecycle::policy::LifecyclePolicy;
use crate::lifecycle::priority::{
    DiscardCandidate, DiscardTier, TabActivitySignals, classify_discard_tier,
    rank_discard_candidates,
};
use crate::lifecycle::storage::{
    DiscardPersistenceRouter, DiscardedTabSnapshot, IncognitoDiscardedTabStub, NormalDiscardStore,
    RestoredDiscardPayload,
};
use crate::lifecycle::transitions::{
    TransitionPlan, TransitionPreconditionInput, TransitionReason, TransitionRejection,
    check_rust_engine_agreement, evaluate_timer_transition, validate_transition_preconditions,
    verify_post_transition_invariants,
};
use crate::thread_affinity::ThreadAffinityGuard;
use crate::traits::StorageError;

/// Errors returned by [`TabLifecycleManager`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleError {
    /// Policy failed constitutional threshold validation.
    InvalidPolicy(String),
    /// Referenced tab is not tracked by the lifecycle manager.
    TabNotFound(TabId),
    /// Attempted to register a duplicate [`TabId`].
    DuplicateTab(TabId),
    /// Pure precondition or post-transition invariant check rejected the transition.
    Rejected(TransitionRejection),
    /// Underlying [`EngineAdapter`] returned an error; Rust state was left unchanged.
    Engine(EngineError),
    /// Underlying [`NormalDiscardStore`] returned an error; engine state was rolled back.
    Storage(StorageError),
    /// Engine rollback failed after a downstream persistence or history-restore error.
    RollbackFailed {
        /// Primary error that triggered rollback.
        cause: String,
        /// Error returned while attempting to restore the prior engine state.
        rollback_error: EngineError,
    },
}

impl fmt::Display for LifecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPolicy(msg) => write!(f, "invalid lifecycle policy: {msg}"),
            Self::TabNotFound(id) => write!(f, "lifecycle tab {} not found", id.get()),
            Self::DuplicateTab(id) => write!(f, "lifecycle tab {} already tracked", id.get()),
            Self::Rejected(rej) => write!(f, "lifecycle transition rejected: {rej}"),
            Self::Engine(err) => write!(f, "lifecycle engine error: {err}"),
            Self::Storage(err) => write!(f, "lifecycle storage error: {err}"),
            Self::RollbackFailed {
                cause,
                rollback_error,
            } => write!(
                f,
                "lifecycle rollback failed after '{cause}': {rollback_error}"
            ),
        }
    }
}

impl std::error::Error for LifecycleError {}

impl From<TransitionRejection> for LifecycleError {
    fn from(value: TransitionRejection) -> Self {
        Self::Rejected(value)
    }
}

impl From<EngineError> for LifecycleError {
    fn from(value: EngineError) -> Self {
        Self::Engine(value)
    }
}

impl From<StorageError> for LifecycleError {
    fn from(value: StorageError) -> Self {
        Self::Storage(value)
    }
}

/// Control-plane lifecycle metadata tracked for each open tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedTab {
    /// Unique tab identifier.
    pub id: TabId,
    /// Profile isolation mode (`Normal` or `Incognito`).
    pub profile: ProfileMode,
    /// Current 4-state lifecycle phase.
    pub state: TabLifecycleState,
    /// Current navigation target.
    pub target: NavigationTarget,
    /// Current human-readable title.
    pub title: String,
    /// Live protection and priority signals.
    pub signals: TabActivitySignals,
    /// Timestamp when the tab was registered.
    pub opened_at: LifecycleInstant,
    /// Timestamp when the tab was last foreground-active (used for `LRU` tie-breaking).
    pub last_active_at: LifecycleInstant,
    /// Timestamp when the tab moved into the background (`None` while foreground-active).
    pub backgrounded_at: Option<LifecycleInstant>,
    /// Timestamp when the tab entered `state`.
    pub state_entered_at: LifecycleInstant,
    /// Last observed `USS` footprint in bytes.
    pub estimated_uss_bytes: u64,
    /// Last observed `PSS` footprint in bytes.
    pub estimated_pss_bytes: u64,
    /// In-memory form-input draft (persisted on `Normal` discard, wiped on `Incognito` discard).
    pub form_data_draft: Vec<(String, String)>,
}

impl TrackedTab {
    /// Computes the tab's current 5-tier [`DiscardTier`].
    pub const fn discard_tier(&self) -> DiscardTier {
        classify_discard_tier(&self.signals)
    }

    fn url_string(&self) -> String {
        match &self.target {
            NavigationTarget::NativeHome => "petal://home".to_owned(),
            NavigationTarget::NativeBookmarks => "petal://bookmarks".to_owned(),
            NavigationTarget::NativeDownloads => "petal://downloads".to_owned(),
            NavigationTarget::NativeHistory => "petal://history".to_owned(),
            NavigationTarget::NativeImportPasswords => "petal://import".to_owned(),
            NavigationTarget::Url(url) => url.clone(),
        }
    }
}

/// Structured lifecycle telemetry event emitted after a committed transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleEvent {
    /// Affected tab identifier.
    pub tab_id: TabId,
    /// Profile isolation mode.
    pub profile: ProfileMode,
    /// Previous lifecycle state.
    pub from: TabLifecycleState,
    /// Committed new lifecycle state.
    pub to: TabLifecycleState,
    /// Reason that triggered this transition.
    pub reason: TransitionReason,
    /// 5-tier classification at transition time.
    pub tier: DiscardTier,
    /// Monotonic timestamp when the transition committed.
    pub at: LifecycleInstant,
}

/// Summary of transitions executed during a single [`TabLifecycleManager::tick`] or
/// [`TabLifecycleManager::handle_memory_pressure`] pass.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LifecycleTickReport {
    /// Tabs transitioned to [`TabLifecycleState::BackgroundThrottled`].
    pub throttled: Vec<TabId>,
    /// Tabs transitioned to [`TabLifecycleState::Frozen`].
    pub frozen: Vec<TabId>,
    /// Tabs transitioned to [`TabLifecycleState::Discarded`], in exact execution order.
    pub discarded: Vec<TabId>,
    /// Tabs evaluated for discard that were protected by Tier 1 or Tier 2 rules.
    pub skipped_protected: Vec<TabId>,
}

/// Thread-affine (`!Send`, `!Sync`) controller governing Petal's 4-state tab lifecycle machine.
///
/// Guarantees:
/// - Deterministic timing via an injectable [`Clock`] (`MonotonicClock` in prod, `TestClock` in tests).
/// - Pure precondition validation before every `EngineAdapter` and storage call.
/// - Transactional commit/rollback so Rust and C++ engine states cannot diverge on error.
/// - Strict `Incognito` discard isolation (zero `SQLite` writes, lightweight URL/title only, zero form data).
#[derive(Debug)]
pub struct TabLifecycleManager<C: Clock, S: NormalDiscardStore> {
    affinity: ThreadAffinityGuard,
    clock: C,
    policy: LifecyclePolicy,
    tabs: BTreeMap<TabId, TrackedTab>,
    active_tab: Option<TabId>,
    persistence: DiscardPersistenceRouter<S>,
    events: Vec<LifecycleEvent>,
}

impl<C: Clock, S: NormalDiscardStore> TabLifecycleManager<C, S> {
    /// Creates a new [`TabLifecycleManager`] after validating `policy`.
    pub fn new(clock: C, policy: LifecyclePolicy, normal_store: S) -> Result<Self, LifecycleError> {
        policy.validate().map_err(LifecycleError::InvalidPolicy)?;
        Ok(Self {
            affinity: ThreadAffinityGuard::current(),
            clock,
            policy,
            tabs: BTreeMap::new(),
            active_tab: None,
            persistence: DiscardPersistenceRouter::new(normal_store),
            events: Vec::new(),
        })
    }

    /// Returns a reference to the injected [`Clock`].
    pub fn clock(&self) -> &C {
        self.affinity.assert_same_thread();
        &self.clock
    }

    /// Returns the active [`LifecyclePolicy`].
    pub fn policy(&self) -> LifecyclePolicy {
        self.affinity.assert_same_thread();
        self.policy
    }

    /// Returns an immutable reference to the profile-isolated persistence router.
    pub fn persistence(&self) -> &DiscardPersistenceRouter<S> {
        self.affinity.assert_same_thread();
        &self.persistence
    }

    /// Returns a mutable reference to the profile-isolated persistence router.
    pub fn persistence_mut(&mut self) -> &mut DiscardPersistenceRouter<S> {
        self.affinity.assert_same_thread();
        &mut self.persistence
    }

    /// Returns the currently active foreground [`TabId`], if any.
    pub fn active_tab_id(&self) -> Option<TabId> {
        self.affinity.assert_same_thread();
        self.active_tab
    }

    /// Returns a tracked tab by [`TabId`], if registered.
    pub fn get_tab(&self, tab_id: TabId) -> Option<&TrackedTab> {
        self.affinity.assert_same_thread();
        self.tabs.get(&tab_id)
    }

    /// Returns the total number of tracked tabs.
    pub fn tab_count(&self) -> usize {
        self.affinity.assert_same_thread();
        self.tabs.len()
    }

    /// Returns the number of tracked web tabs currently expected to hold a live renderer
    /// (non-native and non-discarded).
    pub fn live_renderer_tab_count(&self) -> usize {
        self.affinity.assert_same_thread();
        self.tabs
            .values()
            .filter(|tab| {
                !tab.signals.is_native_surface && tab.state != TabLifecycleState::Discarded
            })
            .count()
    }

    /// Returns recently committed [`LifecycleEvent`] records in chronological order.
    pub fn recorded_events(&self) -> &[LifecycleEvent] {
        self.affinity.assert_same_thread();
        &self.events
    }

    /// Clears the recorded lifecycle event log.
    pub fn clear_events(&mut self) {
        self.affinity.assert_same_thread();
        self.events.clear();
    }

    /// Registers a newly created tab with the lifecycle manager.
    ///
    /// When `make_active` is `true`, any previously active tab is marked backgrounded at
    /// `clock.now()`. When `make_active` is `false`, the tab starts in the background with
    /// `never_activated = true` (Tier 5 disposable unless protected by higher signals).
    #[allow(clippy::too_many_arguments)]
    pub fn register_tab(
        &mut self,
        tab_id: TabId,
        profile: ProfileMode,
        target: NavigationTarget,
        title: impl Into<String>,
        pinned: bool,
        make_active: bool,
        initial_pss_bytes: u64,
    ) -> Result<&TrackedTab, LifecycleError> {
        self.affinity.assert_same_thread();
        if self.tabs.contains_key(&tab_id) {
            return Err(LifecycleError::DuplicateTab(tab_id));
        }

        let now = self.clock.now();
        if make_active
            && let Some(prev_id) = self.active_tab
            && let Some(prev) = self.tabs.get_mut(&prev_id)
        {
            prev.signals.is_active = false;
            prev.backgrounded_at = Some(now);
        }

        let is_native_surface = target.is_native_surface();
        let signals = TabActivitySignals {
            is_active: make_active,
            is_native_surface,
            pinned,
            never_activated: !make_active,
            ..TabActivitySignals::default()
        };

        let tracked = TrackedTab {
            id: tab_id,
            profile,
            state: TabLifecycleState::Active,
            target,
            title: title.into(),
            signals,
            opened_at: now,
            last_active_at: now,
            backgrounded_at: if make_active { None } else { Some(now) },
            state_entered_at: now,
            estimated_uss_bytes: if is_native_surface {
                0
            } else {
                initial_pss_bytes
            },
            estimated_pss_bytes: if is_native_surface {
                0
            } else {
                initial_pss_bytes
            },
            form_data_draft: Vec::new(),
        };

        self.tabs.insert(tab_id, tracked);
        if make_active {
            self.active_tab = Some(tab_id);
        }

        self.tabs
            .get(&tab_id)
            .ok_or(LifecycleError::TabNotFound(tab_id))
    }

    /// Unregisters a closed tab and removes any persisted discard record for it.
    pub fn unregister_tab(&mut self, tab_id: TabId) -> Result<TrackedTab, LifecycleError> {
        self.affinity.assert_same_thread();
        let removed = self
            .tabs
            .remove(&tab_id)
            .ok_or(LifecycleError::TabNotFound(tab_id))?;
        if self.active_tab == Some(tab_id) {
            self.active_tab = None;
        }
        let _ = self.persistence.remove(removed.profile, tab_id)?;
        Ok(removed)
    }

    /// Mutates live protection/activity signals for `tab_id` (e.g., audio, `WebRTC`, `DevTools`,
    /// pinned state, collapsed tab group, live `WebSocket`).
    pub fn update_signals<F>(&mut self, tab_id: TabId, update: F) -> Result<(), LifecycleError>
    where
        F: FnOnce(&mut TabActivitySignals),
    {
        self.affinity.assert_same_thread();
        let tab = self
            .tabs
            .get_mut(&tab_id)
            .ok_or(LifecycleError::TabNotFound(tab_id))?;
        update(&mut tab.signals);
        Ok(())
    }

    /// Updates a tab's in-memory form-input draft and synchronizes `has_unsaved_form_data`.
    pub fn set_form_data(
        &mut self,
        tab_id: TabId,
        form_data: Vec<(String, String)>,
    ) -> Result<(), LifecycleError> {
        self.affinity.assert_same_thread();
        let tab = self
            .tabs
            .get_mut(&tab_id)
            .ok_or(LifecycleError::TabNotFound(tab_id))?;
        tab.signals.has_unsaved_form_data = !form_data.is_empty();
        tab.form_data_draft = form_data;
        Ok(())
    }

    /// Synchronizes per-tab `USS`/`PSS` footprints from live [`EngineAdapter::tab_snapshot`] values.
    pub fn sync_footprints_from_engine<E: EngineAdapter>(&mut self, engine: &E) {
        self.affinity.assert_same_thread();
        for tab in self.tabs.values_mut() {
            if let Some(snap) = engine.tab_snapshot(tab.id) {
                tab.estimated_uss_bytes = snap.simulated_uss_bytes;
                tab.estimated_pss_bytes = snap.simulated_pss_bytes;
            }
        }
    }

    /// Activates `tab_id` as the foreground tab, waking/restoring it if throttled, frozen, or
    /// discarded.
    ///
    /// If waking a discarded or frozen tab fails in `engine`, the previously active tab remains
    /// active and **no** Rust state is mutated (zero Rust/C++ state divergence).
    pub fn activate_tab<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        tab_id: TabId,
    ) -> Result<TabLifecycleState, LifecycleError> {
        self.affinity.assert_same_thread();
        let current_state = self
            .tabs
            .get(&tab_id)
            .ok_or(LifecycleError::TabNotFound(tab_id))?
            .state;

        let now = self.clock.now();

        if current_state != TabLifecycleState::Active {
            // Execute validated engine wake/restore FIRST before touching active_tab ownership.
            self.apply_transition(
                engine,
                tab_id,
                TabLifecycleState::Active,
                TransitionReason::UserActivated,
            )?;
        }

        if let Some(prev_id) = self.active_tab
            && prev_id != tab_id
            && let Some(prev) = self.tabs.get_mut(&prev_id)
        {
            prev.signals.is_active = false;
            prev.backgrounded_at = Some(now);
        }

        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            tab.signals.is_active = true;
            tab.signals.never_activated = false;
            tab.last_active_at = now;
            tab.backgrounded_at = None;
        }
        self.active_tab = Some(tab_id);

        Ok(current_state)
    }

    /// Explicitly discards a background tab after validating all pure preconditions.
    pub fn discard_tab<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        tab_id: TabId,
        reason: TransitionReason,
    ) -> Result<(), LifecycleError> {
        self.affinity.assert_same_thread();
        self.apply_transition(engine, tab_id, TabLifecycleState::Discarded, reason)
    }

    /// Evaluates every tracked tab against [`Clock::now`] and [`LifecyclePolicy`], executing
    /// valid transitions deterministically with zero `thread::sleep`.
    ///
    /// Order of operations per tick:
    /// 1. Advance backgrounded tabs through `Active -> BackgroundThrottled` (`15–30 s`) and
    ///    `BackgroundThrottled -> Frozen` (`60 s`).
    /// 2. Collect `Frozen` tabs whose discard timer (`2–3 min` under pressure / soft renderer cap,
    ///    or `5–10 min` standard idle) has elapsed, rank them in strict **5-tier priority order**,
    ///    and discard them deterministically.
    /// 3. If `pressure == Some(MemoryPressureLevel::Critical)`, run emergency reclamation across
    ///    remaining eligible background tabs in strict **Tier 5 -> Tier 4 -> Tier 3 -> Tier 2**
    ///    order (never touching **Tier 1**).
    pub fn tick<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        pressure: Option<MemoryPressureLevel>,
    ) -> Result<LifecycleTickReport, LifecycleError> {
        self.affinity.assert_same_thread();
        let mut report = LifecycleTickReport::default();
        let now = self.clock.now();

        self.advance_throttle_and_freeze(engine, now, &mut report)?;
        self.sweep_timed_discards(engine, now, pressure, &mut report)?;

        if pressure == Some(MemoryPressureLevel::Critical) {
            let pressure_report =
                self.handle_memory_pressure(engine, MemoryPressureLevel::Critical, None)?;
            report.frozen.extend(pressure_report.frozen);
            report.discarded.extend(pressure_report.discarded);
            for protected_id in pressure_report.skipped_protected {
                if !report.skipped_protected.contains(&protected_id) {
                    report.skipped_protected.push(protected_id);
                }
            }
        }

        Ok(report)
    }

    fn advance_throttle_and_freeze<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        now: LifecycleInstant,
        report: &mut LifecycleTickReport,
    ) -> Result<(), LifecycleError> {
        let tab_ids: Vec<TabId> = self.tabs.keys().copied().collect();
        for tab_id in tab_ids {
            // Up to 2 steps so a large clock jump cleanly traverses Active -> Throttled -> Frozen.
            for _ in 0..2 {
                let next = {
                    let Some(tab) = self.tabs.get(&tab_id) else {
                        break;
                    };
                    if matches!(
                        tab.state,
                        TabLifecycleState::Frozen | TabLifecycleState::Discarded
                    ) {
                        break;
                    }
                    evaluate_timer_transition(
                        tab.state,
                        &tab.signals,
                        tab.backgrounded_at,
                        now,
                        &self.policy,
                        false,
                    )
                };

                let Some((target, reason)) = next else {
                    break;
                };

                self.apply_transition(engine, tab_id, target, reason)?;
                match target {
                    TabLifecycleState::BackgroundThrottled => report.throttled.push(tab_id),
                    TabLifecycleState::Frozen => report.frozen.push(tab_id),
                    TabLifecycleState::Active | TabLifecycleState::Discarded => {}
                }
            }
        }
        Ok(())
    }

    fn sweep_timed_discards<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        now: LifecycleInstant,
        pressure: Option<MemoryPressureLevel>,
        report: &mut LifecycleTickReport,
    ) -> Result<(), LifecycleError> {
        let pressure_discard_active = matches!(
            pressure,
            Some(MemoryPressureLevel::Moderate | MemoryPressureLevel::Critical)
        ) || self.live_renderer_tab_count()
            > self.policy.max_live_renderers_soft;

        let mut timed_discard_candidates: Vec<(DiscardCandidate, TransitionReason)> = Vec::new();
        for tab in self.tabs.values() {
            if tab.state != TabLifecycleState::Frozen || tab.signals.is_native_surface {
                continue;
            }
            let tier = tab.discard_tier();
            if !tier.allows_auto_discard(None) {
                if let Some(bg_since) = tab.backgrounded_at {
                    let elapsed = now.saturating_duration_since(bg_since);
                    let threshold = if pressure_discard_active {
                        self.policy.pressure_discard_after
                    } else {
                        self.policy.idle_discard_after
                    };
                    if elapsed >= threshold {
                        report.skipped_protected.push(tab.id);
                    }
                }
                continue;
            }

            if let Some((TabLifecycleState::Discarded, reason)) = evaluate_timer_transition(
                tab.state,
                &tab.signals,
                tab.backgrounded_at,
                now,
                &self.policy,
                pressure_discard_active,
            ) {
                timed_discard_candidates.push((
                    DiscardCandidate {
                        tab_id: tab.id,
                        tier,
                        last_active_at: tab.last_active_at,
                        estimated_pss_bytes: tab.estimated_pss_bytes,
                    },
                    reason,
                ));
            }
        }

        let ordered =
            rank_discard_candidates(timed_discard_candidates.iter().map(|(c, _)| *c), None);
        let reason_map: BTreeMap<TabId, TransitionReason> = timed_discard_candidates
            .into_iter()
            .map(|(c, r)| (c.tab_id, r))
            .collect();

        for candidate in ordered {
            let reason = reason_map
                .get(&candidate.tab_id)
                .copied()
                .unwrap_or(TransitionReason::IdleDiscardElapsed);
            self.apply_transition(
                engine,
                candidate.tab_id,
                TabLifecycleState::Discarded,
                reason,
            )?;
            report.discarded.push(candidate.tab_id);
        }
        Ok(())
    }

    /// Handles an explicit OS/engine memory pressure event in strict 5-tier priority order.
    ///
    /// - [`MemoryPressureLevel::Moderate`]: freezes eligible non-frozen background tabs, then
    ///   discards up to `max_discards` eligible tabs in **Tier 5 -> Tier 4 -> Tier 3** order
    ///   (protecting **Tier 2** and **Tier 1**).
    /// - [`MemoryPressureLevel::Critical`]: immediately discards up to `max_discards` (or all
    ///   eligible when `None`) background tabs in **Tier 5 -> Tier 4 -> Tier 3 -> Tier 2** order,
    ///   **never** discarding **Tier 1**.
    pub fn handle_memory_pressure<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        level: MemoryPressureLevel,
        max_discards: Option<usize>,
    ) -> Result<LifecycleTickReport, LifecycleError> {
        self.affinity.assert_same_thread();
        let mut report = LifecycleTickReport::default();

        if level == MemoryPressureLevel::Moderate {
            let to_freeze: Vec<TabId> = self
                .tabs
                .values()
                .filter(|tab| {
                    !tab.signals.blocks_freezing()
                        && matches!(
                            tab.state,
                            TabLifecycleState::Active | TabLifecycleState::BackgroundThrottled
                        )
                })
                .map(|tab| tab.id)
                .collect();

            for tab_id in to_freeze {
                self.apply_transition(
                    engine,
                    tab_id,
                    TabLifecycleState::Frozen,
                    TransitionReason::MemoryPressureModerate,
                )?;
                report.frozen.push(tab_id);
            }
        }

        let mut all_candidates = Vec::new();
        for tab in self.tabs.values() {
            if tab.state == TabLifecycleState::Discarded || tab.signals.is_native_surface {
                continue;
            }
            let tier = tab.discard_tier();
            if !tier.allows_auto_discard(Some(level)) {
                if !tab.signals.is_active {
                    report.skipped_protected.push(tab.id);
                }
                continue;
            }
            all_candidates.push(DiscardCandidate {
                tab_id: tab.id,
                tier,
                last_active_at: tab.last_active_at,
                estimated_pss_bytes: tab.estimated_pss_bytes,
            });
        }

        let ranked = rank_discard_candidates(all_candidates, Some(level));
        let reason = match level {
            MemoryPressureLevel::Moderate => TransitionReason::MemoryPressureModerate,
            MemoryPressureLevel::Critical => TransitionReason::MemoryPressureCritical,
        };

        let limit = max_discards.unwrap_or(ranked.len());
        for candidate in ranked.into_iter().take(limit) {
            self.apply_transition(
                engine,
                candidate.tab_id,
                TabLifecycleState::Discarded,
                reason,
            )?;
            report.discarded.push(candidate.tab_id);
        }

        Ok(report)
    }

    /// Immediately wipes all `:memory:` `Incognito` discard stubs (called when an `Incognito`
    /// session closes).
    pub fn wipe_incognito_discard_store(&mut self) -> usize {
        self.affinity.assert_same_thread();
        self.persistence.wipe_incognito()
    }

    /// Audits every tracked tab against `engine`, confirming 100% agreement between Rust's
    /// lifecycle state and C++ / [`EngineAdapter`] state plus renderer/memory invariants.
    pub fn verify_all_invariants<E: EngineAdapter>(
        &self,
        engine: &E,
    ) -> Result<(), LifecycleError> {
        self.affinity.assert_same_thread();
        for tab in self.tabs.values() {
            let snap = engine
                .tab_snapshot(tab.id)
                .ok_or(LifecycleError::Engine(EngineError::TabNotFound(tab.id)))?;
            check_rust_engine_agreement(tab.state, &snap)?;
            verify_post_transition_invariants(tab.state, tab.signals.is_native_surface, &snap)?;
        }
        Ok(())
    }

    fn apply_transition<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        tab_id: TabId,
        target: TabLifecycleState,
        reason: TransitionReason,
    ) -> Result<(), LifecycleError> {
        // Step 1: Pure precondition check against live engine snapshot (ZERO side effects).
        let engine_snap = engine
            .tab_snapshot(tab_id)
            .ok_or(LifecycleError::Engine(EngineError::TabNotFound(tab_id)))?;
        let plan = {
            let tab = self
                .tabs
                .get(&tab_id)
                .ok_or(LifecycleError::TabNotFound(tab_id))?;
            let input = TransitionPreconditionInput {
                tab_id,
                profile: tab.profile,
                current_state: tab.state,
                signals: tab.signals,
                engine_snapshot: Some(&engine_snap),
            };
            validate_transition_preconditions(&input, target, reason)?
        };

        // Step 2: Execute transactional state transition with zero Rust/C++ divergence on error.
        if plan.requires_discard_persistence {
            self.commit_discard(engine, plan)
        } else if plan.requires_discard_restore {
            self.commit_restore_from_discard(engine, plan)
        } else {
            self.commit_in_memory_transition(engine, plan)
        }
    }

    fn commit_discard<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        plan: TransitionPlan,
    ) -> Result<(), LifecycleError> {
        let now = self.clock.now();
        let (url, title, form_data, is_native) = {
            let tab = self
                .tabs
                .get(&plan.tab_id)
                .ok_or(LifecycleError::TabNotFound(plan.tab_id))?;
            (
                tab.url_string(),
                tab.title.clone(),
                tab.form_data_draft.clone(),
                tab.signals.is_native_surface,
            )
        };

        // Read-only history serialization for Normal tabs ONLY.
        // Incognito skips SQLite serialization and form-data capture completely.
        let staged_normal = if plan.profile == ProfileMode::Normal {
            let history = engine.serialize_history(plan.tab_id)?;
            let scroll_y_px = history
                .entries
                .get(history.current_index)
                .map_or(0, |entry| entry.scroll_y_px);
            Some(DiscardedTabSnapshot {
                tab_id: plan.tab_id,
                url: url.clone(),
                title: title.clone(),
                history,
                scroll_y_px,
                form_data,
                discarded_at_ms: now.as_millis(),
            })
        } else {
            None
        };

        // Commit engine transition first; if it fails, zero Rust state and zero storage changed.
        engine.set_lifecycle_state(plan.tab_id, TabLifecycleState::Discarded)?;

        // Verify post-transition invariants on the engine before persisting.
        let Some(post_snap) = engine.tab_snapshot(plan.tab_id) else {
            return Err(Self::rollback_engine(
                engine,
                plan.tab_id,
                plan.from,
                "tab snapshot vanished after discard".to_owned(),
            ));
        };
        if let Err(rej) =
            verify_post_transition_invariants(TabLifecycleState::Discarded, is_native, &post_snap)
        {
            return Err(Self::rollback_engine(
                engine,
                plan.tab_id,
                plan.from,
                rej.to_string(),
            ));
        }

        // Persist profile-appropriate discard payload. Roll back engine if SQLite persistence fails.
        match plan.profile {
            ProfileMode::Normal => {
                if let Some(snapshot) = staged_normal
                    && let Err(storage_err) = self.persistence.save_normal(snapshot)
                {
                    if let Err(rollback_error) = engine.set_lifecycle_state(plan.tab_id, plan.from)
                    {
                        return Err(LifecycleError::RollbackFailed {
                            cause: storage_err.to_string(),
                            rollback_error,
                        });
                    }
                    return Err(LifecycleError::Storage(storage_err));
                }
            }
            ProfileMode::Incognito => {
                // Lightweight URL/title stub in :memory: ONLY — zero SQLite writes, zero form data.
                self.persistence.save_incognito(IncognitoDiscardedTabStub {
                    tab_id: plan.tab_id,
                    url,
                    title,
                    discarded_at_ms: now.as_millis(),
                });
            }
        }

        // Commit Rust control-plane state only after engine + persistence both succeeded.
        if let Some(tab) = self.tabs.get_mut(&plan.tab_id) {
            tab.state = TabLifecycleState::Discarded;
            tab.state_entered_at = now;
            tab.estimated_uss_bytes = post_snap.simulated_uss_bytes;
            tab.estimated_pss_bytes = post_snap.simulated_pss_bytes;
            tab.form_data_draft.clear();
            if plan.profile == ProfileMode::Incognito {
                // Incognito permanently drops form data on discard.
                tab.signals.has_unsaved_form_data = false;
            }
        }

        self.record_event(plan, now);
        Ok(())
    }

    fn commit_restore_from_discard<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        plan: TransitionPlan,
    ) -> Result<(), LifecycleError> {
        let now = self.clock.now();
        let is_native = self
            .tabs
            .get(&plan.tab_id)
            .ok_or(LifecycleError::TabNotFound(plan.tab_id))?
            .signals
            .is_native_surface;

        // Peek saved payload first (read-only) so any engine failure leaves storage intact.
        let saved = self
            .persistence
            .load_for_restore(plan.profile, plan.tab_id)?;

        // Wake the renderer on the engine.
        engine.set_lifecycle_state(plan.tab_id, TabLifecycleState::Active)?;

        // Restore navigation history (full for Normal, lightweight URL/title only for Incognito).
        let restored_form_data = match &saved {
            Some(RestoredDiscardPayload::Normal(snapshot)) => {
                if let Err(err) = engine.restore_history(plan.tab_id, snapshot.history.clone()) {
                    return Err(Self::rollback_engine_after_error(
                        engine,
                        plan.tab_id,
                        TabLifecycleState::Discarded,
                        err,
                    ));
                }
                snapshot.form_data.clone()
            }
            Some(RestoredDiscardPayload::Incognito(stub)) => {
                let minimal_history = stub.to_lightweight_history();
                if let Err(err) = engine.restore_history(plan.tab_id, minimal_history) {
                    return Err(Self::rollback_engine_after_error(
                        engine,
                        plan.tab_id,
                        TabLifecycleState::Discarded,
                        err,
                    ));
                }
                Vec::new()
            }
            None => Vec::new(),
        };

        let Some(post_snap) = engine.tab_snapshot(plan.tab_id) else {
            return Err(Self::rollback_engine(
                engine,
                plan.tab_id,
                TabLifecycleState::Discarded,
                "tab snapshot vanished after restore".to_owned(),
            ));
        };
        if let Err(rej) =
            verify_post_transition_invariants(TabLifecycleState::Active, is_native, &post_snap)
        {
            return Err(Self::rollback_engine(
                engine,
                plan.tab_id,
                TabLifecycleState::Discarded,
                rej.to_string(),
            ));
        }

        // Consume saved discard entry now that engine restore is verified.
        let _ = self.persistence.remove(plan.profile, plan.tab_id)?;

        if let Some(tab) = self.tabs.get_mut(&plan.tab_id) {
            tab.state = TabLifecycleState::Active;
            tab.state_entered_at = now;
            tab.estimated_uss_bytes = post_snap.simulated_uss_bytes;
            tab.estimated_pss_bytes = post_snap.simulated_pss_bytes;
            tab.form_data_draft = restored_form_data;
            tab.signals.has_unsaved_form_data = !tab.form_data_draft.is_empty();
        }

        self.record_event(plan, now);
        Ok(())
    }

    fn commit_in_memory_transition<E: EngineAdapter>(
        &mut self,
        engine: &mut E,
        plan: TransitionPlan,
    ) -> Result<(), LifecycleError> {
        let now = self.clock.now();
        let is_native = self
            .tabs
            .get(&plan.tab_id)
            .ok_or(LifecycleError::TabNotFound(plan.tab_id))?
            .signals
            .is_native_surface;

        // Call engine first; on error, Rust state remains untouched.
        engine.set_lifecycle_state(plan.tab_id, plan.to)?;

        let Some(post_snap) = engine.tab_snapshot(plan.tab_id) else {
            return Err(Self::rollback_engine(
                engine,
                plan.tab_id,
                plan.from,
                "tab snapshot vanished after transition".to_owned(),
            ));
        };
        if let Err(rej) = verify_post_transition_invariants(plan.to, is_native, &post_snap) {
            return Err(Self::rollback_engine(
                engine,
                plan.tab_id,
                plan.from,
                rej.to_string(),
            ));
        }

        if let Some(tab) = self.tabs.get_mut(&plan.tab_id) {
            tab.state = plan.to;
            tab.state_entered_at = now;
            tab.estimated_uss_bytes = post_snap.simulated_uss_bytes;
            tab.estimated_pss_bytes = post_snap.simulated_pss_bytes;
        }

        self.record_event(plan, now);
        Ok(())
    }

    fn rollback_engine<E: EngineAdapter>(
        engine: &mut E,
        tab_id: TabId,
        previous: TabLifecycleState,
        cause: String,
    ) -> LifecycleError {
        if let Err(rollback_error) = engine.set_lifecycle_state(tab_id, previous) {
            LifecycleError::RollbackFailed {
                cause,
                rollback_error,
            }
        } else {
            LifecycleError::Rejected(TransitionRejection::PostTransitionInvariantFailed(cause))
        }
    }

    fn rollback_engine_after_error<E: EngineAdapter>(
        engine: &mut E,
        tab_id: TabId,
        previous: TabLifecycleState,
        err: EngineError,
    ) -> LifecycleError {
        if let Err(rollback_error) = engine.set_lifecycle_state(tab_id, previous) {
            LifecycleError::RollbackFailed {
                cause: err.to_string(),
                rollback_error,
            }
        } else {
            LifecycleError::Engine(err)
        }
    }

    fn record_event(&mut self, plan: TransitionPlan, at: LifecycleInstant) {
        crate::engine::record_diagnostic_event(
            &mut self.events,
            LifecycleEvent {
                tab_id: plan.tab_id,
                profile: plan.profile,
                from: plan.from,
                to: plan.to,
                reason: plan.reason,
                tier: plan.tier,
                at,
            },
        );
    }
}
