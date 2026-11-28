//! 5-tier deterministic discard priority policy for background tab reclamation.
//!
//! Tiers are numbered `Tier 1` (highest user protection — never auto-discarded) down to
//! `Tier 5` (lowest disruption cost — discarded first):
//!
//! 1. **Tier 1 (`Tier1Protected`)**: Active foreground tab, playing unmuted audio, active
//!    media capture / `WebRTC`, `DevTools` attached, or native CPU surface. **Never auto-discarded.**
//! 2. **Tier 2 (`Tier2PinnedOrFormDirty`)**: Pinned tabs or tabs with unsaved user form inputs.
//!    Protected from normal and moderate-pressure sweeps; eligible **only** under
//!    [`MemoryPressureLevel::Critical`] after Tiers 5, 4, and 3 are exhausted.
//! 3. **Tier 3 (`Tier3InteractiveBackground`)**: Background tabs holding live push/socket
//!    connections (`WebSocket`, `SSE`, granted notifications).
//! 4. **Tier 4 (`Tier4StandardBackground`)**: Standard previously-activated background web tabs.
//! 5. **Tier 5 (`Tier5Disposable`)**: Never-activated background tabs, tabs inside a collapsed
//!    tab group, or duplicate-URL background tabs. **Always discarded first.**

use std::cmp::Ordering;

use crate::engine::{MemoryPressureLevel, TabId};
use crate::lifecycle::clock::LifecycleInstant;

/// 5-tier protection and reclamation priority for browser tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiscardTier {
    /// Tier 1: Hard-protected tab (active, audible, media capture, `DevTools`, or native surface).
    /// Never eligible for automatic discard, even under [`MemoryPressureLevel::Critical`].
    Tier1Protected,
    /// Tier 2: Pinned tab or tab carrying unsaved form data.
    /// Eligible only under [`MemoryPressureLevel::Critical`] after Tiers 5, 4, and 3.
    Tier2PinnedOrFormDirty,
    /// Tier 3: Background tab with active real-time connection (`WebSocket`/`SSE`/notifications).
    Tier3InteractiveBackground,
    /// Tier 4: Standard visited background web tab.
    Tier4StandardBackground,
    /// Tier 5: Disposable background tab (never activated, collapsed group, or duplicate URL).
    /// Always reclaimed first.
    Tier5Disposable,
}

impl DiscardTier {
    /// Returns the human-facing tier number (`1` = most protected, `5` = discarded first).
    pub const fn tier_number(self) -> u8 {
        match self {
            Self::Tier1Protected => 1,
            Self::Tier2PinnedOrFormDirty => 2,
            Self::Tier3InteractiveBackground => 3,
            Self::Tier4StandardBackground => 4,
            Self::Tier5Disposable => 5,
        }
    }

    /// Returns the ascending discard order rank (`0` = discard first, `4` = never auto-discard).
    pub const fn discard_order_rank(self) -> u8 {
        match self {
            Self::Tier5Disposable => 0,
            Self::Tier4StandardBackground => 1,
            Self::Tier3InteractiveBackground => 2,
            Self::Tier2PinnedOrFormDirty => 3,
            Self::Tier1Protected => 4,
        }
    }

    /// Returns `true` if automatic lifecycle reclamation may discard a tab in this tier under
    /// the given [`MemoryPressureLevel`].
    pub const fn allows_auto_discard(self, pressure: Option<MemoryPressureLevel>) -> bool {
        match self {
            Self::Tier1Protected => false,
            Self::Tier2PinnedOrFormDirty => matches!(pressure, Some(MemoryPressureLevel::Critical)),
            Self::Tier3InteractiveBackground
            | Self::Tier4StandardBackground
            | Self::Tier5Disposable => true,
        }
    }
}

/// Pure, immutable activity and protection signals evaluated by [`classify_discard_tier`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct TabActivitySignals {
    /// Tab is currently the active foreground tab in the window.
    pub is_active: bool,
    /// Tab renders a native CPU surface (`NativeHome`/`NativeBookmarks`, 0 Blink renderers).
    pub is_native_surface: bool,
    /// Tab is currently playing unmuted audio.
    pub is_audible: bool,
    /// Tab holds an active camera, microphone, screen-share, or `WebRTC` capture stream.
    pub has_media_capture: bool,
    /// `DevTools` inspector is attached to this tab.
    pub devtools_open: bool,
    /// Tab is pinned in the tab strip.
    pub pinned: bool,
    /// Tab has dirty, unsaved user form inputs.
    pub has_unsaved_form_data: bool,
    /// Tab holds an active background `WebSocket`, `SSE`, or push-notification channel.
    pub has_live_connection: bool,
    /// Tab was opened in the background and has never been focused by the user.
    pub never_activated: bool,
    /// Tab resides inside a collapsed [`crate::features::TabGroup`].
    pub in_collapsed_group: bool,
    /// Another open tab already hosts the same canonical URL.
    pub is_duplicate_url: bool,
}

impl TabActivitySignals {
    /// Returns `true` when active real-time signals must also block `BackgroundThrottled -> Frozen`.
    pub const fn blocks_freezing(self) -> bool {
        self.is_active
            || self.is_native_surface
            || self.is_audible
            || self.has_media_capture
            || self.devtools_open
    }
}

/// Pure classifier mapping [`TabActivitySignals`] onto the 5-tier [`DiscardTier`] hierarchy.
pub const fn classify_discard_tier(signals: &TabActivitySignals) -> DiscardTier {
    if signals.is_active
        || signals.is_native_surface
        || signals.is_audible
        || signals.has_media_capture
        || signals.devtools_open
    {
        return DiscardTier::Tier1Protected;
    }

    if signals.pinned || signals.has_unsaved_form_data {
        return DiscardTier::Tier2PinnedOrFormDirty;
    }

    if signals.has_live_connection {
        return DiscardTier::Tier3InteractiveBackground;
    }

    if signals.never_activated || signals.in_collapsed_group || signals.is_duplicate_url {
        return DiscardTier::Tier5Disposable;
    }

    DiscardTier::Tier4StandardBackground
}

/// Deterministic ranking entry for a tab eligible to be discarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscardCandidate {
    /// Candidate tab identifier.
    pub tab_id: TabId,
    /// Computed 5-tier classification.
    pub tier: DiscardTier,
    /// Last timestamp when the tab was foreground-active (for `LRU` ordering).
    pub last_active_at: LifecycleInstant,
    /// Estimated `PSS` memory footprint in bytes (heaviest reclaimed first on tie).
    pub estimated_pss_bytes: u64,
}

/// Pure function that filters and orders discard candidates in strict 5-tier priority order:
///
/// 1. Tier order: **Tier 5 -> Tier 4 -> Tier 3 -> Tier 2** (`Tier 2` only under `Critical`; `Tier 1` never).
/// 2. Least recently used (`last_active_at` ascending).
/// 3. Largest `PSS` memory footprint (`estimated_pss_bytes` descending).
/// 4. Lowest [`TabId`] ascending for total deterministic ordering.
pub fn rank_discard_candidates(
    candidates: impl IntoIterator<Item = DiscardCandidate>,
    pressure: Option<MemoryPressureLevel>,
) -> Vec<DiscardCandidate> {
    let mut eligible: Vec<DiscardCandidate> = candidates
        .into_iter()
        .filter(|candidate| candidate.tier.allows_auto_discard(pressure))
        .collect();

    eligible.sort_by(|a, b| {
        a.tier
            .discard_order_rank()
            .cmp(&b.tier.discard_order_rank())
            .then_with(|| a.last_active_at.cmp(&b.last_active_at))
            .then_with(|| b.estimated_pss_bytes.cmp(&a.estimated_pss_bytes))
            .then_with(|| a.tab_id.cmp(&b.tab_id))
    });

    eligible
}

/// Compares two candidates directly using the canonical 5-tier ordering relation.
pub fn compare_discard_candidates(a: &DiscardCandidate, b: &DiscardCandidate) -> Ordering {
    a.tier
        .discard_order_rank()
        .cmp(&b.tier.discard_order_rank())
        .then_with(|| a.last_active_at.cmp(&b.last_active_at))
        .then_with(|| b.estimated_pss_bytes.cmp(&a.estimated_pss_bytes))
        .then_with(|| a.tab_id.cmp(&b.tab_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_all_five_tiers_cleanly() {
        let t1 = TabActivitySignals {
            is_audible: true,
            ..TabActivitySignals::default()
        };
        let t2 = TabActivitySignals {
            pinned: true,
            ..TabActivitySignals::default()
        };
        let t3 = TabActivitySignals {
            has_live_connection: true,
            ..TabActivitySignals::default()
        };
        let t4 = TabActivitySignals::default();
        let t5 = TabActivitySignals {
            never_activated: true,
            ..TabActivitySignals::default()
        };

        assert_eq!(classify_discard_tier(&t1), DiscardTier::Tier1Protected);
        assert_eq!(
            classify_discard_tier(&t2),
            DiscardTier::Tier2PinnedOrFormDirty
        );
        assert_eq!(
            classify_discard_tier(&t3),
            DiscardTier::Tier3InteractiveBackground
        );
        assert_eq!(
            classify_discard_tier(&t4),
            DiscardTier::Tier4StandardBackground
        );
        assert_eq!(classify_discard_tier(&t5), DiscardTier::Tier5Disposable);
    }

    #[test]
    fn ranks_tier5_through_tier2_and_never_includes_tier1() {
        let input = vec![
            DiscardCandidate {
                tab_id: TabId::new(1),
                tier: DiscardTier::Tier1Protected,
                last_active_at: LifecycleInstant::ZERO,
                estimated_pss_bytes: 90_000_000,
            },
            DiscardCandidate {
                tab_id: TabId::new(2),
                tier: DiscardTier::Tier2PinnedOrFormDirty,
                last_active_at: LifecycleInstant::from_secs(1),
                estimated_pss_bytes: 80_000_000,
            },
            DiscardCandidate {
                tab_id: TabId::new(3),
                tier: DiscardTier::Tier3InteractiveBackground,
                last_active_at: LifecycleInstant::from_secs(2),
                estimated_pss_bytes: 70_000_000,
            },
            DiscardCandidate {
                tab_id: TabId::new(4),
                tier: DiscardTier::Tier4StandardBackground,
                last_active_at: LifecycleInstant::from_secs(3),
                estimated_pss_bytes: 60_000_000,
            },
            DiscardCandidate {
                tab_id: TabId::new(5),
                tier: DiscardTier::Tier5Disposable,
                last_active_at: LifecycleInstant::from_secs(4),
                estimated_pss_bytes: 50_000_000,
            },
        ];

        let moderate: Vec<u64> =
            rank_discard_candidates(input.clone(), Some(MemoryPressureLevel::Moderate))
                .into_iter()
                .map(|c| c.tab_id.get())
                .collect();
        assert_eq!(moderate, vec![5, 4, 3]);

        let critical: Vec<u64> =
            rank_discard_candidates(input, Some(MemoryPressureLevel::Critical))
                .into_iter()
                .map(|c| c.tab_id.get())
                .collect();
        assert_eq!(critical, vec![5, 4, 3, 2]);
    }
}
