//! Phase 3 — 4-state tab lifecycle machine, 5-tier discard priority policy, injectable
//! monotonic clock, pure transition preconditions, and profile-isolated discard storage.
//!
//! Architecture & Constitutional Guarantees:
//! - **Deterministic injectable timing** ([`Clock`], [`MonotonicClock`], [`TestClock`]):
//!   exercises `15–30 s`, `60 s`, `2–3 min`, and `5–10 min` thresholds in milliseconds with zero
//!   `thread::sleep`.
//! - **Pure precondition & invariant model** ([`transitions`]): validates every FSM edge,
//!   protection tier, and Rust/engine agreement *before* calling [`crate::EngineAdapter`] or
//!   storage so Rust and C++ state cannot diverge even on error.
//! - **5-tier discard priority** ([`priority`]): strictly discards **Tier 5 -> Tier 4 -> Tier 3
//!   -> Tier 2 (`Critical` only)** and **never** auto-discards **Tier 1**.
//! - **`Incognito` discard isolation** ([`storage`]): `Incognito` discard skips `SQLite` disk
//!   serialization completely, retaining only a lightweight `:memory:` URL/title stub with zero
//!   form data.

pub mod clock;
pub mod manager;
pub mod policy;
pub mod priority;
pub mod storage;
pub mod transitions;

pub use clock::{Clock, LifecycleInstant, MonotonicClock, TestClock};
pub use manager::{
    LifecycleError, LifecycleEvent, LifecycleTickReport, TabLifecycleManager, TrackedTab,
};
pub use policy::{
    DEFAULT_IDLE_DISCARD_SECS, DEFAULT_MAX_LIVE_RENDERERS_HARD, DEFAULT_MAX_LIVE_RENDERERS_SOFT,
    DEFAULT_PRESSURE_DISCARD_SECS, DEFAULT_THROTTLE_SECS, FREEZE_TARGET_SECS,
    IDLE_DISCARD_MAX_SECS, IDLE_DISCARD_MIN_SECS, LifecyclePolicy, PRESSURE_DISCARD_MAX_SECS,
    PRESSURE_DISCARD_MIN_SECS, THROTTLE_MAX_SECS, THROTTLE_MIN_SECS,
};
pub use priority::{
    DiscardCandidate, DiscardTier, TabActivitySignals, classify_discard_tier,
    compare_discard_candidates, rank_discard_candidates,
};
pub use storage::{
    DISCARDED_TAB_SLOT_PREFIX, DiscardPersistenceRouter, DiscardedTabSnapshot,
    InMemoryNormalDiscardStore, IncognitoDiscardedTabStub, IncognitoMemoryDiscardStore,
    NormalDiscardStore, RestoredDiscardPayload, discarded_tab_slot_key,
};
pub use transitions::{
    TransitionPlan, TransitionPreconditionInput, TransitionReason, TransitionRejection,
    check_rust_engine_agreement, evaluate_timer_transition, is_valid_lifecycle_edge,
    validate_transition_preconditions, verify_post_transition_invariants,
};
