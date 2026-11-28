//! Pure transition preconditions, timer evaluation, and post-transition invariant checks.
//!
//! Every function in this module is strictly pure (zero `EngineAdapter` calls, zero storage I/O,
//! zero mutation). [`crate::lifecycle::TabLifecycleManager`] validates transitions through these
//! functions *before* invoking `EngineAdapter` or persistence so Rust and C++ state cannot
//! diverge even when an engine or storage call fails.

use std::fmt;

use crate::engine::{MemoryPressureLevel, ProfileMode, TabId, TabLifecycleState, TabSnapshot};
use crate::lifecycle::clock::LifecycleInstant;
use crate::lifecycle::policy::LifecyclePolicy;
use crate::lifecycle::priority::{DiscardTier, TabActivitySignals, classify_discard_tier};

/// Cause of a lifecycle state transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransitionReason {
    /// User focused or switched to the tab.
    UserActivated,
    /// `15–30 s` background grace timer elapsed.
    BackgroundThrottleElapsed,
    /// `60 s` background freeze timer elapsed.
    FreezeElapsed,
    /// `2–3 min` aggressive/pressure discard timer elapsed.
    PressureDiscardElapsed,
    /// `5–10 min` standard calm-state idle discard timer elapsed.
    IdleDiscardElapsed,
    /// System reported [`MemoryPressureLevel::Moderate`].
    MemoryPressureModerate,
    /// System reported [`MemoryPressureLevel::Critical`].
    MemoryPressureCritical,
    /// Explicit caller/user request to discard a background tab.
    ManualDiscard,
}

impl TransitionReason {
    /// Returns the effective [`MemoryPressureLevel`] implied by this transition reason, if any.
    pub const fn implied_pressure(self) -> Option<MemoryPressureLevel> {
        match self {
            Self::PressureDiscardElapsed | Self::MemoryPressureModerate => {
                Some(MemoryPressureLevel::Moderate)
            }
            Self::MemoryPressureCritical => Some(MemoryPressureLevel::Critical),
            Self::UserActivated
            | Self::BackgroundThrottleElapsed
            | Self::FreezeElapsed
            | Self::IdleDiscardElapsed
            | Self::ManualDiscard => None,
        }
    }
}

/// Pure precondition or invariant rejection returned before any side effect occurs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransitionRejection {
    /// Tab is already in the requested [`TabLifecycleState`] (no redundant FFI call).
    AlreadyInState(TabLifecycleState),
    /// Requested edge is forbidden by the 4-state lifecycle FSM.
    InvalidStateEdge {
        /// Current state.
        from: TabLifecycleState,
        /// Rejected target state.
        to: TabLifecycleState,
    },
    /// Native CPU-rendered surfaces (`NativeHome`, `NativeBookmarks`) own 0 renderers and cannot
    /// transition to throttled, frozen, or discarded states.
    NativeSurfaceHasNoRenderer,
    /// Active foreground tab cannot be throttled, frozen, or discarded.
    ActiveForegroundTabProtected,
    /// Tab is protected by Tier 1 (active, audible, media capture, `DevTools`, or native surface).
    ProtectedByTier1 {
        /// Computed protection tier (`Tier1Protected`).
        tier: DiscardTier,
    },
    /// Tab is protected by Tier 2 (pinned or unsaved form data) outside `Critical` pressure.
    ProtectedByTier2 {
        /// Computed protection tier (`Tier2PinnedOrFormDirty`).
        tier: DiscardTier,
    },
    /// Control-plane Rust state disagrees with the engine's reported [`TabSnapshot`].
    EngineStateDivergence {
        /// State held by Rust control plane.
        rust_state: TabLifecycleState,
        /// State reported by [`crate::EngineAdapter`].
        engine_state: TabLifecycleState,
    },
    /// Post-transition engine snapshot violated a renderer or memory invariant.
    PostTransitionInvariantFailed(String),
}

impl fmt::Display for TransitionRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyInState(state) => write!(f, "tab is already in state {state:?}"),
            Self::InvalidStateEdge { from, to } => {
                write!(f, "invalid lifecycle edge {from:?} -> {to:?}")
            }
            Self::NativeSurfaceHasNoRenderer => {
                write!(
                    f,
                    "native surface owns zero renderers and cannot be frozen/discarded"
                )
            }
            Self::ActiveForegroundTabProtected => {
                write!(
                    f,
                    "active foreground tab cannot be throttled, frozen, or discarded"
                )
            }
            Self::ProtectedByTier1 { tier } => {
                write!(f, "tab protected from transition by {tier:?}")
            }
            Self::ProtectedByTier2 { tier } => {
                write!(
                    f,
                    "tab protected by {tier:?} (only eligible under Critical pressure)"
                )
            }
            Self::EngineStateDivergence {
                rust_state,
                engine_state,
            } => write!(
                f,
                "state divergence detected: rust={rust_state:?}, engine={engine_state:?}"
            ),
            Self::PostTransitionInvariantFailed(msg) => {
                write!(f, "post-transition invariant failed: {msg}")
            }
        }
    }
}

impl std::error::Error for TransitionRejection {}

/// Borrowed pure input passed to [`validate_transition_preconditions`].
#[derive(Debug, Clone, Copy)]
pub struct TransitionPreconditionInput<'a> {
    /// Target tab identifier.
    pub tab_id: TabId,
    /// Isolation profile (`Normal` or `Incognito`).
    pub profile: ProfileMode,
    /// Current lifecycle state recorded in Rust.
    pub current_state: TabLifecycleState,
    /// Current live protection and activity signals.
    pub signals: TabActivitySignals,
    /// Optional live engine snapshot for pre-transition agreement verification.
    pub engine_snapshot: Option<&'a TabSnapshot>,
}

/// Validated, immutable transition plan proving all preconditions passed before any I/O or FFI call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransitionPlan {
    /// Target tab identifier.
    pub tab_id: TabId,
    /// Isolation profile (`Normal` or `Incognito`).
    pub profile: ProfileMode,
    /// Validated source state.
    pub from: TabLifecycleState,
    /// Validated destination state.
    pub to: TabLifecycleState,
    /// Transition trigger reason.
    pub reason: TransitionReason,
    /// Computed 5-tier classification at validation time.
    pub tier: DiscardTier,
    /// `true` when discarding requires serializing history/metadata before tearing down the renderer.
    pub requires_discard_persistence: bool,
    /// `true` when waking a discarded tab requires restoring navigation state after spawning a renderer.
    pub requires_discard_restore: bool,
}

/// Pure FSM transition-graph predicate for Petal's 4-state tab lifecycle machine.
///
/// Allowed edges:
/// - `Active -> BackgroundThrottled` (grace timer elapsed)
/// - `Active -> Frozen` (moderate pressure fast-path on backgrounded tab)
/// - `Active -> Discarded` (critical pressure / manual discard on backgrounded tab)
/// - `BackgroundThrottled -> Frozen` (`60 s` freeze timer or moderate pressure)
/// - `BackgroundThrottled -> Discarded` (critical pressure / manual discard)
/// - `Frozen -> Discarded` (`2–3 min` pressure discard, `5–10 min` idle discard, or critical/manual)
/// - `{BackgroundThrottled, Frozen, Discarded} -> Active` (user reactivation)
pub const fn is_valid_lifecycle_edge(from: TabLifecycleState, to: TabLifecycleState) -> bool {
    matches!(
        (from, to),
        (
            TabLifecycleState::Active,
            TabLifecycleState::BackgroundThrottled
                | TabLifecycleState::Frozen
                | TabLifecycleState::Discarded
        ) | (
            TabLifecycleState::BackgroundThrottled,
            TabLifecycleState::Active | TabLifecycleState::Frozen | TabLifecycleState::Discarded
        ) | (
            TabLifecycleState::Frozen,
            TabLifecycleState::Active | TabLifecycleState::Discarded
        ) | (TabLifecycleState::Discarded, TabLifecycleState::Active)
    )
}

/// Pure check confirming that Rust's tracked lifecycle state matches the engine's snapshot.
pub const fn check_rust_engine_agreement(
    rust_state: TabLifecycleState,
    engine_snap: &TabSnapshot,
) -> Result<(), TransitionRejection> {
    if rust_state as u8 == engine_snap.lifecycle as u8 {
        Ok(())
    } else {
        Err(TransitionRejection::EngineStateDivergence {
            rust_state,
            engine_state: engine_snap.lifecycle,
        })
    }
}

/// Pure precondition validator executed *before* any [`crate::EngineAdapter`] or storage call.
pub fn validate_transition_preconditions(
    input: &TransitionPreconditionInput<'_>,
    target: TabLifecycleState,
    reason: TransitionReason,
) -> Result<TransitionPlan, TransitionRejection> {
    if input.current_state == target {
        return Err(TransitionRejection::AlreadyInState(target));
    }

    if let Some(snap) = input.engine_snapshot {
        check_rust_engine_agreement(input.current_state, snap)?;
    }

    if input.signals.is_native_surface && target != TabLifecycleState::Active {
        return Err(TransitionRejection::NativeSurfaceHasNoRenderer);
    }

    if !is_valid_lifecycle_edge(input.current_state, target) {
        return Err(TransitionRejection::InvalidStateEdge {
            from: input.current_state,
            to: target,
        });
    }

    if target != TabLifecycleState::Active && input.signals.is_active {
        return Err(TransitionRejection::ActiveForegroundTabProtected);
    }

    let tier = classify_discard_tier(&input.signals);

    if target == TabLifecycleState::Frozen && input.signals.blocks_freezing() {
        return Err(TransitionRejection::ProtectedByTier1 {
            tier: DiscardTier::Tier1Protected,
        });
    }

    if target == TabLifecycleState::Discarded {
        if reason == TransitionReason::ManualDiscard {
            // Active foreground and native surfaces are already rejected above.
            if input.signals.is_audible
                || input.signals.has_media_capture
                || input.signals.devtools_open
            {
                return Err(TransitionRejection::ProtectedByTier1 {
                    tier: DiscardTier::Tier1Protected,
                });
            }
        } else {
            let pressure = reason.implied_pressure();
            if tier == DiscardTier::Tier1Protected {
                return Err(TransitionRejection::ProtectedByTier1 { tier });
            }
            if tier == DiscardTier::Tier2PinnedOrFormDirty && !tier.allows_auto_discard(pressure) {
                return Err(TransitionRejection::ProtectedByTier2 { tier });
            }
        }
    }

    Ok(TransitionPlan {
        tab_id: input.tab_id,
        profile: input.profile,
        from: input.current_state,
        to: target,
        reason,
        tier,
        requires_discard_persistence: target == TabLifecycleState::Discarded,
        requires_discard_restore: input.current_state == TabLifecycleState::Discarded
            && target == TabLifecycleState::Active,
    })
}

/// Pure timer evaluator determining the next scheduled lifecycle transition for a background tab.
///
/// Uses elapsed time since `backgrounded_at` against [`LifecyclePolicy`]:
/// - `15–30 s` (`policy.background_throttle_after`): `Active -> BackgroundThrottled`
/// - `60 s` (`policy.freeze_after`): `BackgroundThrottled -> Frozen` (blocked by audible/capture/`DevTools`)
/// - `2–3 min` (`policy.pressure_discard_after`): `Frozen -> Discarded` when `pressure_discard_active`
/// - `5–10 min` (`policy.idle_discard_after`): `Frozen -> Discarded` under calm-state idle expiration
pub fn evaluate_timer_transition(
    current_state: TabLifecycleState,
    signals: &TabActivitySignals,
    backgrounded_at: Option<LifecycleInstant>,
    now: LifecycleInstant,
    policy: &LifecyclePolicy,
    pressure_discard_active: bool,
) -> Option<(TabLifecycleState, TransitionReason)> {
    if signals.is_active || signals.is_native_surface {
        return None;
    }

    let bg_since = backgrounded_at?;
    let elapsed = now.saturating_duration_since(bg_since);

    match current_state {
        TabLifecycleState::Active => {
            if elapsed >= policy.background_throttle_after {
                Some((
                    TabLifecycleState::BackgroundThrottled,
                    TransitionReason::BackgroundThrottleElapsed,
                ))
            } else {
                None
            }
        }
        TabLifecycleState::BackgroundThrottled => {
            if signals.blocks_freezing() {
                return None;
            }
            if elapsed >= policy.freeze_after {
                Some((TabLifecycleState::Frozen, TransitionReason::FreezeElapsed))
            } else {
                None
            }
        }
        TabLifecycleState::Frozen => {
            let tier = classify_discard_tier(signals);
            if !tier.allows_auto_discard(None) {
                return None;
            }
            if pressure_discard_active && elapsed >= policy.pressure_discard_after {
                Some((
                    TabLifecycleState::Discarded,
                    TransitionReason::PressureDiscardElapsed,
                ))
            } else if elapsed >= policy.idle_discard_after {
                Some((
                    TabLifecycleState::Discarded,
                    TransitionReason::IdleDiscardElapsed,
                ))
            } else {
                None
            }
        }
        TabLifecycleState::Discarded => None,
    }
}

/// Pure post-transition invariant check run against the live [`TabSnapshot`] after an engine call.
pub fn verify_post_transition_invariants(
    target: TabLifecycleState,
    is_native_surface: bool,
    engine_snap: &TabSnapshot,
) -> Result<(), TransitionRejection> {
    if engine_snap.lifecycle != target {
        return Err(TransitionRejection::EngineStateDivergence {
            rust_state: target,
            engine_state: engine_snap.lifecycle,
        });
    }

    if target == TabLifecycleState::Discarded {
        if engine_snap.renderer_pid.is_some() {
            return Err(TransitionRejection::PostTransitionInvariantFailed(
                "discarded tab still holds a live renderer PID".to_owned(),
            ));
        }
        if engine_snap.simulated_uss_bytes != 0 || engine_snap.simulated_pss_bytes != 0 {
            return Err(TransitionRejection::PostTransitionInvariantFailed(
                "discarded tab still reports non-zero renderer USS/PSS".to_owned(),
            ));
        }
    } else if is_native_surface {
        if engine_snap.renderer_pid.is_some() {
            return Err(TransitionRejection::PostTransitionInvariantFailed(
                "native surface unexpectedly holds a renderer PID".to_owned(),
            ));
        }
    } else if target == TabLifecycleState::Active && engine_snap.renderer_pid.is_none() {
        return Err(TransitionRejection::PostTransitionInvariantFailed(
            "active web tab missing a backing renderer PID".to_owned(),
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn valid_and_invalid_fsm_edges_match_specification() {
        assert!(is_valid_lifecycle_edge(
            TabLifecycleState::Active,
            TabLifecycleState::BackgroundThrottled
        ));
        assert!(is_valid_lifecycle_edge(
            TabLifecycleState::BackgroundThrottled,
            TabLifecycleState::Frozen
        ));
        assert!(is_valid_lifecycle_edge(
            TabLifecycleState::Frozen,
            TabLifecycleState::Discarded
        ));
        assert!(is_valid_lifecycle_edge(
            TabLifecycleState::Discarded,
            TabLifecycleState::Active
        ));
        assert!(!is_valid_lifecycle_edge(
            TabLifecycleState::Discarded,
            TabLifecycleState::Frozen
        ));
        assert!(!is_valid_lifecycle_edge(
            TabLifecycleState::Frozen,
            TabLifecycleState::BackgroundThrottled
        ));
    }

    #[test]
    fn timer_evaluation_throttle_and_freeze_boundaries() {
        let policy = LifecyclePolicy::aggressive(); // 15s / 60s / 120s / 300s
        let signals = TabActivitySignals::default();
        let bg = Some(LifecycleInstant::ZERO);

        assert_eq!(
            evaluate_timer_transition(
                TabLifecycleState::Active,
                &signals,
                bg,
                LifecycleInstant::from_millis(14_999),
                &policy,
                false,
            ),
            None
        );
        assert_eq!(
            evaluate_timer_transition(
                TabLifecycleState::Active,
                &signals,
                bg,
                LifecycleInstant::from_millis(15_000),
                &policy,
                false,
            ),
            Some((
                TabLifecycleState::BackgroundThrottled,
                TransitionReason::BackgroundThrottleElapsed
            ))
        );
        assert_eq!(
            evaluate_timer_transition(
                TabLifecycleState::BackgroundThrottled,
                &signals,
                bg,
                LifecycleInstant::from_millis(59_999),
                &policy,
                false,
            ),
            None
        );
        assert_eq!(
            evaluate_timer_transition(
                TabLifecycleState::BackgroundThrottled,
                &signals,
                bg,
                LifecycleInstant::from_duration(Duration::from_secs(
                    crate::lifecycle::policy::FREEZE_TARGET_SECS,
                )),
                &policy,
                false,
            ),
            Some((TabLifecycleState::Frozen, TransitionReason::FreezeElapsed))
        );
    }

    #[test]
    fn timer_evaluation_pressure_and_idle_discard_boundaries() {
        let policy = LifecyclePolicy::aggressive(); // 15s / 60s / 120s / 300s
        let signals = TabActivitySignals::default();
        let bg = Some(LifecycleInstant::ZERO);

        // Under pressure: 120s triggers discard; calm mode waits until 300s.
        assert_eq!(
            evaluate_timer_transition(
                TabLifecycleState::Frozen,
                &signals,
                bg,
                LifecycleInstant::from_secs(120),
                &policy,
                false,
            ),
            None
        );
        assert_eq!(
            evaluate_timer_transition(
                TabLifecycleState::Frozen,
                &signals,
                bg,
                LifecycleInstant::from_secs(120),
                &policy,
                true,
            ),
            Some((
                TabLifecycleState::Discarded,
                TransitionReason::PressureDiscardElapsed
            ))
        );
        assert_eq!(
            evaluate_timer_transition(
                TabLifecycleState::Frozen,
                &signals,
                bg,
                LifecycleInstant::from_millis(299_999),
                &policy,
                false,
            ),
            None
        );
        assert_eq!(
            evaluate_timer_transition(
                TabLifecycleState::Frozen,
                &signals,
                bg,
                LifecycleInstant::from_secs(300),
                &policy,
                false,
            ),
            Some((
                TabLifecycleState::Discarded,
                TransitionReason::IdleDiscardElapsed
            ))
        );
    }
}
