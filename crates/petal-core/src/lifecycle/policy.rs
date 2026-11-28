//! Lifecycle timer thresholds and memory-budget policy for the 4-state tab lifecycle machine.
//!
//! Encodes Petal's deterministic timing ladder:
//! - **`15–30 s`**: `Active` (backgrounded) -> `BackgroundThrottled`
//! - **`60 s`**: `BackgroundThrottled` -> `Frozen`
//! - **`2–3 min` (`120–180 s`)**: `Frozen` -> `Discarded` under memory pressure or high live renderer count
//! - **`5–10 min` (`300–600 s`)**: `Frozen` -> `Discarded` under normal calm-state idle expiration

use std::time::Duration;

/// Lower bound of the `Active -> BackgroundThrottled` grace window (`15 s`).
pub const THROTTLE_MIN_SECS: u64 = 15;

/// Upper bound of the `Active -> BackgroundThrottled` grace window (`30 s`).
pub const THROTTLE_MAX_SECS: u64 = 30;

/// Default `Active -> BackgroundThrottled` grace window (`20 s`).
pub const DEFAULT_THROTTLE_SECS: u64 = 20;

/// Canonical `BackgroundThrottled -> Frozen` threshold (`60 s`).
pub const FREEZE_TARGET_SECS: u64 = 60;

/// Lower bound of the aggressive/pressure `Frozen -> Discarded` window (`2 min = 120 s`).
pub const PRESSURE_DISCARD_MIN_SECS: u64 = 120;

/// Upper bound of the aggressive/pressure `Frozen -> Discarded` window (`3 min = 180 s`).
pub const PRESSURE_DISCARD_MAX_SECS: u64 = 180;

/// Default aggressive/pressure `Frozen -> Discarded` threshold (`2 min 30 s = 150 s`).
pub const DEFAULT_PRESSURE_DISCARD_SECS: u64 = 150;

/// Lower bound of the standard calm-state `Frozen -> Discarded` window (`5 min = 300 s`).
pub const IDLE_DISCARD_MIN_SECS: u64 = 300;

/// Upper bound of the standard calm-state `Frozen -> Discarded` window (`10 min = 600 s`).
pub const IDLE_DISCARD_MAX_SECS: u64 = 600;

/// Default standard calm-state `Frozen -> Discarded` threshold (`5 min = 300 s`).
pub const DEFAULT_IDLE_DISCARD_SECS: u64 = 300;

/// Default soft live-renderer ceiling above which the `2–3 min` pressure discard window activates.
///
/// Aligns with Petal's `427 MB` (10 mixed tabs) and `437 MB` (30 mixed tabs) PSS budgets.
pub const DEFAULT_MAX_LIVE_RENDERERS_SOFT: usize = 6;

/// Default hard live-renderer ceiling triggering immediate pressure reclamation sweeps.
pub const DEFAULT_MAX_LIVE_RENDERERS_HARD: usize = 10;

/// Validated timing and renderer-budget policy governing tab lifecycle transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LifecyclePolicy {
    /// Elapsed background duration before `Active -> BackgroundThrottled` (`15–30 s`).
    pub background_throttle_after: Duration,
    /// Elapsed background duration before `BackgroundThrottled -> Frozen` (`60 s`).
    pub freeze_after: Duration,
    /// Elapsed background duration before `Frozen -> Discarded` under pressure or high tab count (`2–3 min`).
    pub pressure_discard_after: Duration,
    /// Elapsed background duration before `Frozen -> Discarded` under normal idle conditions (`5–10 min`).
    pub idle_discard_after: Duration,
    /// Live renderer count above which `pressure_discard_after` (`2–3 min`) becomes active.
    pub max_live_renderers_soft: usize,
    /// Live renderer count ceiling triggering immediate candidate reclamation.
    pub max_live_renderers_hard: usize,
}

impl LifecyclePolicy {
    /// Constructs a validated custom [`LifecyclePolicy`], enforcing all constitutional timing ranges.
    pub fn new(
        background_throttle_after: Duration,
        freeze_after: Duration,
        pressure_discard_after: Duration,
        idle_discard_after: Duration,
        max_live_renderers_soft: usize,
        max_live_renderers_hard: usize,
    ) -> Result<Self, String> {
        let policy = Self {
            background_throttle_after,
            freeze_after,
            pressure_discard_after,
            idle_discard_after,
            max_live_renderers_soft,
            max_live_renderers_hard,
        };
        policy.validate()?;
        Ok(policy)
    }

    /// Preset tuned to the lower bounds of each timing band (`15 s` / `60 s` / `2 min` / `5 min`).
    pub const fn aggressive() -> Self {
        Self {
            background_throttle_after: Duration::from_secs(THROTTLE_MIN_SECS),
            freeze_after: Duration::from_secs(FREEZE_TARGET_SECS),
            pressure_discard_after: Duration::from_secs(PRESSURE_DISCARD_MIN_SECS),
            idle_discard_after: Duration::from_secs(IDLE_DISCARD_MIN_SECS),
            max_live_renderers_soft: 4,
            max_live_renderers_hard: 8,
        }
    }

    /// Preset tuned to the upper bounds of each timing band (`30 s` / `60 s` / `3 min` / `10 min`).
    pub const fn relaxed() -> Self {
        Self {
            background_throttle_after: Duration::from_secs(THROTTLE_MAX_SECS),
            freeze_after: Duration::from_secs(FREEZE_TARGET_SECS),
            pressure_discard_after: Duration::from_secs(PRESSURE_DISCARD_MAX_SECS),
            idle_discard_after: Duration::from_secs(IDLE_DISCARD_MAX_SECS),
            max_live_renderers_soft: 8,
            max_live_renderers_hard: 12,
        }
    }

    /// Validates all timer thresholds and renderer caps as a pure invariant check.
    pub fn validate(&self) -> Result<(), String> {
        let min_throttle = Duration::from_secs(THROTTLE_MIN_SECS);
        let max_throttle = Duration::from_secs(THROTTLE_MAX_SECS);
        if self.background_throttle_after < min_throttle
            || self.background_throttle_after > max_throttle
        {
            return Err(format!(
                "background_throttle_after ({:?}) must be within 15–30 s",
                self.background_throttle_after
            ));
        }

        let target_freeze = Duration::from_secs(FREEZE_TARGET_SECS);
        if self.freeze_after != target_freeze {
            return Err(format!(
                "freeze_after ({:?}) must equal 60 s",
                self.freeze_after
            ));
        }

        let min_pressure = Duration::from_secs(PRESSURE_DISCARD_MIN_SECS);
        let max_pressure = Duration::from_secs(PRESSURE_DISCARD_MAX_SECS);
        if self.pressure_discard_after < min_pressure || self.pressure_discard_after > max_pressure
        {
            return Err(format!(
                "pressure_discard_after ({:?}) must be within 2–3 min (120–180 s)",
                self.pressure_discard_after
            ));
        }

        let min_idle = Duration::from_secs(IDLE_DISCARD_MIN_SECS);
        let max_idle = Duration::from_secs(IDLE_DISCARD_MAX_SECS);
        if self.idle_discard_after < min_idle || self.idle_discard_after > max_idle {
            return Err(format!(
                "idle_discard_after ({:?}) must be within 5–10 min (300–600 s)",
                self.idle_discard_after
            ));
        }

        if self.max_live_renderers_soft == 0 {
            return Err("max_live_renderers_soft must be at least 1".to_owned());
        }
        if self.max_live_renderers_hard < self.max_live_renderers_soft {
            return Err(format!(
                "max_live_renderers_hard ({}) must be >= max_live_renderers_soft ({})",
                self.max_live_renderers_hard, self.max_live_renderers_soft
            ));
        }

        Ok(())
    }
}

impl Default for LifecyclePolicy {
    fn default() -> Self {
        Self {
            background_throttle_after: Duration::from_secs(DEFAULT_THROTTLE_SECS),
            freeze_after: Duration::from_secs(FREEZE_TARGET_SECS),
            pressure_discard_after: Duration::from_secs(DEFAULT_PRESSURE_DISCARD_SECS),
            idle_discard_after: Duration::from_secs(DEFAULT_IDLE_DISCARD_SECS),
            max_live_renderers_soft: DEFAULT_MAX_LIVE_RENDERERS_SOFT,
            max_live_renderers_hard: DEFAULT_MAX_LIVE_RENDERERS_HARD,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_aggressive_and_relaxed_presets_pass_validation() {
        assert!(LifecyclePolicy::default().validate().is_ok());
        assert!(LifecyclePolicy::aggressive().validate().is_ok());
        assert!(LifecyclePolicy::relaxed().validate().is_ok());
    }

    #[test]
    fn out_of_range_thresholds_are_rejected() {
        assert!(
            LifecyclePolicy::new(
                Duration::from_secs(14),
                Duration::from_secs(FREEZE_TARGET_SECS),
                Duration::from_secs(DEFAULT_PRESSURE_DISCARD_SECS),
                Duration::from_secs(IDLE_DISCARD_MIN_SECS),
                6,
                10,
            )
            .is_err()
        );
        assert!(
            LifecyclePolicy::new(
                Duration::from_secs(DEFAULT_THROTTLE_SECS),
                Duration::from_secs(FREEZE_TARGET_SECS),
                Duration::from_secs(119),
                Duration::from_secs(IDLE_DISCARD_MIN_SECS),
                6,
                10,
            )
            .is_err()
        );
        assert!(
            LifecyclePolicy::new(
                Duration::from_secs(DEFAULT_THROTTLE_SECS),
                Duration::from_secs(FREEZE_TARGET_SECS),
                Duration::from_secs(DEFAULT_PRESSURE_DISCARD_SECS),
                Duration::from_secs(601),
                6,
                10,
            )
            .is_err()
        );
    }
}
