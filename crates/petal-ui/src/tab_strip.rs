//! Virtualized `O(visible_count)` tab strip layout and hit testing.
//!
//! Computes only the visible paint slots for the current viewport so even 1,000+ open tabs
//! produce at most ~25 visible slots on a `1920` px display with zero thumbnail allocations.

#![forbid(unsafe_code)]

use petal_core::{TabId, TabLifecycleState};

use crate::model::{
    AudioState, CHROME_STRIP_HEIGHT_PX, GROUP_PILL_WIDTH_PX, MAX_TAB_WIDTH_PX, MIN_TAB_WIDTH_PX,
    PINNED_TAB_WIDTH_PX, TabGroupId, TabGroupMeta, TabStripItem,
};

/// Width in pixels of the new-tab (`+`) button placed immediately after the last tab.
pub const NEW_TAB_BUTTON_WIDTH_PX: u32 = 28;

/// Gap in pixels between the last tab and the new-tab (`+`) button.
const NEW_TAB_BUTTON_GAP_PX: u32 = 4;

/// Height in pixels of the interactive tab row within the 72 px chrome strip.
pub const TAB_ROW_HEIGHT_PX: u32 = 36;

/// Visible tab slot emitted by [`VirtualizedTabStrip::compute_layout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisibleTabSlot {
    /// Tab identifier.
    pub tab_id: TabId,
    /// Zero-based index of this tab in the input slice.
    pub tab_index: usize,
    /// Horizontal origin in viewport pixels.
    pub x_px: u32,
    /// Slot width in pixels.
    pub width_px: u32,
    /// Whether the tab is pinned.
    pub is_pinned: bool,
    /// Whether the tab is active.
    pub is_active: bool,
    /// Optional tab group membership.
    pub group_id: Option<TabGroupId>,
    /// Current audio playback/mute state.
    pub audio_state: AudioState,
    /// Current lifecycle state.
    pub lifecycle_state: TabLifecycleState,
    /// Whether keep-active exemption is enabled.
    pub is_keep_active: bool,
}

/// Visible tab group header pill emitted by [`VirtualizedTabStrip::compute_layout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisibleGroupPill {
    /// Group identifier.
    pub group_id: TabGroupId,
    /// Horizontal origin in viewport pixels.
    pub x_px: u32,
    /// Pill width in pixels.
    pub width_px: u32,
    /// Number of non-pinned tabs belonging to this group.
    pub tab_count: usize,
    /// Whether the group's tabs are currently collapsed.
    pub collapsed: bool,
}

/// Virtualized layout result containing only slots intersecting the active viewport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabStripLayout {
    /// Viewport width in pixels used for this layout pass.
    pub viewport_width_px: u32,
    /// Total width in pixels occupied by pinned tabs on the left.
    pub pinned_zone_width_px: u32,
    /// Total scrollable content width in pixels for normal tabs and group pills.
    pub normal_content_width_px: u32,
    /// Scroll offset clamped to `[0, max_scroll]`.
    pub clamped_scroll_offset_px: u32,
    /// Horizontal origin in pixels of the `+` new-tab button (immediately after the last tab).
    pub new_tab_button_x_px: u32,
    /// Visible tab slots intersecting the viewport.
    pub visible_tabs: Vec<VisibleTabSlot>,
    /// Visible group pills intersecting the viewport.
    pub visible_group_pills: Vec<VisibleGroupPill>,
}

/// Hit-test target returned by [`VirtualizedTabStrip::hit_test`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabStripHit {
    /// Main body of a tab slot.
    Tab(TabId),
    /// Close button on a normal tab slot.
    CloseButton(TabId),
    /// Pin badge / toggle target on a tab slot.
    PinToggle(TabId),
    /// Audio mute toggle target on a tab slot.
    MuteToggle(TabId),
    /// Group header pill toggle target.
    GroupPill(TabGroupId),
    /// Trailing new-tab (`+`) button.
    NewTabButton,
}

/// Stateless virtualized tab strip calculator.
#[derive(Debug, Clone, Copy, Default)]
pub struct VirtualizedTabStrip;

impl VirtualizedTabStrip {
    /// Creates a new [`VirtualizedTabStrip`] instance.
    pub const fn new() -> Self {
        Self
    }

    /// Computes strictly the visible tab slots and group pills for the given viewport and scroll
    /// offset in `O(visible_count)` allocations.
    pub fn compute_layout(
        viewport_width_px: u32,
        scroll_offset_px: u32,
        tabs: &[TabStripItem],
        groups: &[TabGroupMeta],
    ) -> TabStripLayout {
        Self::compute_layout_with_reserve(viewport_width_px, 0, scroll_offset_px, tabs, groups)
    }

    /// Computes visible tab slots and group pills while reserving `right_reserve_px` on the
    /// trailing edge of Row 1 for custom window controls and tab-list buttons.
    pub fn compute_layout_with_reserve(
        viewport_width_px: u32,
        right_reserve_px: u32,
        scroll_offset_px: u32,
        tabs: &[TabStripItem],
        groups: &[TabGroupMeta],
    ) -> TabStripLayout {
        if viewport_width_px == 0 {
            return TabStripLayout {
                viewport_width_px: 0,
                pinned_zone_width_px: 0,
                normal_content_width_px: 0,
                clamped_scroll_offset_px: 0,
                new_tab_button_x_px: 0,
                visible_tabs: Vec::new(),
                visible_group_pills: Vec::new(),
            };
        }

        let pinned_count = tabs.iter().filter(|t| t.is_pinned).count();
        let pinned_zone_width_px = u32::try_from(pinned_count)
            .unwrap_or(u32::MAX)
            .saturating_mul(PINNED_TAB_WIDTH_PX);

        // Reserve trailing space for right-side controls + the '+' button immediately after tabs.
        let strip_usable_right_px = viewport_width_px
            .saturating_sub(right_reserve_px)
            .saturating_sub(NEW_TAB_BUTTON_WIDTH_PX.saturating_add(NEW_TAB_BUTTON_GAP_PX));
        let normal_viewport_width_px = strip_usable_right_px.saturating_sub(pinned_zone_width_px);

        let (normal_tab_width_px, normal_content_width_px) =
            measure_normal_zone(normal_viewport_width_px, tabs, groups);
        let max_scroll_px = normal_content_width_px.saturating_sub(normal_viewport_width_px);
        let clamped_scroll_offset_px = scroll_offset_px.min(max_scroll_px);

        // Pre-reserve only the visible slice capacity (O(visible_count) allocations).
        let max_visible_estimate =
            usize::try_from((viewport_width_px / PINNED_TAB_WIDTH_PX).saturating_add(2))
                .unwrap_or(32)
                .min(32);
        let mut visible_tabs = Vec::with_capacity(max_visible_estimate);
        let mut visible_group_pills = Vec::with_capacity(8);

        collect_visible_pinned(tabs, strip_usable_right_px, &mut visible_tabs);
        collect_visible_normal(
            tabs,
            groups,
            pinned_zone_width_px,
            clamped_scroll_offset_px,
            normal_viewport_width_px,
            normal_tab_width_px,
            &mut visible_tabs,
            &mut visible_group_pills,
        );

        let last_tab_edge = visible_tabs
            .iter()
            .map(|slot| slot.x_px.saturating_add(slot.width_px))
            .max()
            .unwrap_or(0);
        let last_pill_edge = visible_group_pills
            .iter()
            .map(|pill| pill.x_px.saturating_add(pill.width_px))
            .max()
            .unwrap_or(0);
        let last_edge = last_tab_edge.max(last_pill_edge);
        let new_tab_button_x_px = if last_edge == 0 {
            NEW_TAB_BUTTON_GAP_PX.min(strip_usable_right_px)
        } else {
            last_edge
                .saturating_add(NEW_TAB_BUTTON_GAP_PX)
                .min(strip_usable_right_px.saturating_add(NEW_TAB_BUTTON_GAP_PX))
        };

        TabStripLayout {
            viewport_width_px,
            pinned_zone_width_px,
            normal_content_width_px,
            clamped_scroll_offset_px,
            new_tab_button_x_px,
            visible_tabs,
            visible_group_pills,
        }
    }

    /// Performs a hit test against a previously computed [`TabStripLayout`].
    pub fn hit_test(&self, layout: &TabStripLayout, x_px: u32, y_px: u32) -> Option<TabStripHit> {
        if x_px >= layout.viewport_width_px || y_px >= CHROME_STRIP_HEIGHT_PX {
            return None;
        }
        if y_px >= TAB_ROW_HEIGHT_PX {
            return None;
        }

        let new_tab_end = layout
            .new_tab_button_x_px
            .saturating_add(NEW_TAB_BUTTON_WIDTH_PX);
        if layout.viewport_width_px >= NEW_TAB_BUTTON_WIDTH_PX
            && x_px >= layout.new_tab_button_x_px
            && x_px < new_tab_end
        {
            return Some(TabStripHit::NewTabButton);
        }

        for pill in &layout.visible_group_pills {
            if x_px >= pill.x_px && x_px < pill.x_px.saturating_add(pill.width_px) {
                return Some(TabStripHit::GroupPill(pill.group_id));
            }
        }

        for slot in &layout.visible_tabs {
            let slot_end = slot.x_px.saturating_add(slot.width_px);
            if x_px >= slot.x_px && x_px < slot_end {
                if slot.is_pinned {
                    if y_px < 12 && x_px < slot.x_px.saturating_add(12) {
                        return Some(TabStripHit::PinToggle(slot.tab_id));
                    }
                    return Some(TabStripHit::Tab(slot.tab_id));
                }

                // Trailing close button region on normal tabs wide enough to show it.
                if slot.width_px >= 48 && x_px >= slot_end.saturating_sub(20) {
                    return Some(TabStripHit::CloseButton(slot.tab_id));
                }

                // Leading audio mute toggle region when tab has active/muted audio.
                if slot.audio_state != AudioState::Silent
                    && slot.width_px >= 64
                    && x_px >= slot.x_px.saturating_add(4)
                    && x_px < slot.x_px.saturating_add(22)
                {
                    return Some(TabStripHit::MuteToggle(slot.tab_id));
                }

                return Some(TabStripHit::Tab(slot.tab_id));
            }
        }

        None
    }
}

fn measure_normal_zone(
    normal_viewport_width_px: u32,
    tabs: &[TabStripItem],
    groups: &[TabGroupMeta],
) -> (u32, u32) {
    let mut visible_normal_tab_count: u32 = 0;
    let mut group_pill_count: u32 = 0;
    let mut prev_group_id: Option<TabGroupId> = None;

    for tab in tabs {
        if tab.is_pinned {
            continue;
        }
        if let Some(gid) = tab.group_id {
            if prev_group_id != Some(gid) {
                group_pill_count = group_pill_count.saturating_add(1);
            }
            prev_group_id = Some(gid);
            if is_group_collapsed(groups, gid) {
                continue;
            }
        } else {
            prev_group_id = None;
        }
        visible_normal_tab_count = visible_normal_tab_count.saturating_add(1);
    }

    let pills_total_px = group_pill_count.saturating_mul(GROUP_PILL_WIDTH_PX);
    let remaining_for_tabs_px = normal_viewport_width_px.saturating_sub(pills_total_px);
    let normal_tab_width_px = remaining_for_tabs_px
        .checked_div(visible_normal_tab_count)
        .map_or(MAX_TAB_WIDTH_PX, |w| {
            w.clamp(MIN_TAB_WIDTH_PX, MAX_TAB_WIDTH_PX)
        });
    let normal_content_width_px =
        pills_total_px.saturating_add(visible_normal_tab_count.saturating_mul(normal_tab_width_px));

    (normal_tab_width_px, normal_content_width_px)
}

fn collect_visible_pinned(
    tabs: &[TabStripItem],
    strip_usable_right_px: u32,
    visible_tabs: &mut Vec<VisibleTabSlot>,
) {
    let mut pinned_x_px: u32 = 0;
    for (tab_index, tab) in tabs.iter().enumerate() {
        if !tab.is_pinned {
            continue;
        }
        if pinned_x_px >= strip_usable_right_px {
            break;
        }
        let width_px = PINNED_TAB_WIDTH_PX.min(strip_usable_right_px - pinned_x_px);
        if width_px > 0 {
            visible_tabs.push(VisibleTabSlot {
                tab_id: tab.id,
                tab_index,
                x_px: pinned_x_px,
                width_px,
                is_pinned: true,
                is_active: tab.is_active,
                group_id: tab.group_id,
                audio_state: tab.audio_state,
                lifecycle_state: tab.lifecycle_state,
                is_keep_active: tab.is_keep_active,
            });
        }
        pinned_x_px = pinned_x_px.saturating_add(PINNED_TAB_WIDTH_PX);
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_visible_normal(
    tabs: &[TabStripItem],
    groups: &[TabGroupMeta],
    pinned_zone_width_px: u32,
    scroll_start: u32,
    normal_viewport_width_px: u32,
    normal_tab_width_px: u32,
    visible_tabs: &mut Vec<VisibleTabSlot>,
    visible_group_pills: &mut Vec<VisibleGroupPill>,
) {
    let scroll_end = scroll_start.saturating_add(normal_viewport_width_px);
    let mut cursor_px: u32 = 0;
    let mut active_run_group: Option<TabGroupId> = None;

    for (tab_index, tab) in tabs.iter().enumerate() {
        if tab.is_pinned {
            continue;
        }

        if let Some(gid) = tab.group_id {
            let is_new_run = active_run_group != Some(gid);
            active_run_group = Some(gid);
            let collapsed = is_group_collapsed(groups, gid);

            if is_new_run {
                let pill_end = cursor_px.saturating_add(GROUP_PILL_WIDTH_PX);
                if pill_end > scroll_start && cursor_px < scroll_end {
                    let visible_start = cursor_px.max(scroll_start);
                    let visible_end = pill_end.min(scroll_end);
                    visible_group_pills.push(VisibleGroupPill {
                        group_id: gid,
                        x_px: pinned_zone_width_px.saturating_add(visible_start - scroll_start),
                        width_px: visible_end - visible_start,
                        tab_count: count_group_tabs(tabs, gid),
                        collapsed,
                    });
                }
                cursor_px = pill_end;
            }

            if collapsed {
                continue;
            }
        } else {
            active_run_group = None;
        }

        let tab_end = cursor_px.saturating_add(normal_tab_width_px);
        if tab_end > scroll_start && cursor_px < scroll_end {
            let visible_start = cursor_px.max(scroll_start);
            let visible_end = tab_end.min(scroll_end);
            visible_tabs.push(VisibleTabSlot {
                tab_id: tab.id,
                tab_index,
                x_px: pinned_zone_width_px.saturating_add(visible_start - scroll_start),
                width_px: visible_end - visible_start,
                is_pinned: false,
                is_active: tab.is_active,
                group_id: tab.group_id,
                audio_state: tab.audio_state,
                lifecycle_state: tab.lifecycle_state,
                is_keep_active: tab.is_keep_active,
            });
        }
        cursor_px = tab_end;

        if cursor_px >= scroll_end {
            break;
        }
    }
}

fn is_group_collapsed(groups: &[TabGroupMeta], group_id: TabGroupId) -> bool {
    groups
        .iter()
        .find(|g| g.id == group_id)
        .is_some_and(|g| g.collapsed)
}

fn count_group_tabs(tabs: &[TabStripItem], group_id: TabGroupId) -> usize {
    tabs.iter()
        .filter(|t| !t.is_pinned && t.group_id == Some(group_id))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_tab(id: u64, pinned: bool, group: Option<TabGroupId>) -> TabStripItem {
        TabStripItem {
            id: TabId::new(id),
            title: format!("Tab {id}"),
            favicon_rgba_16x16: None,
            group_id: group,
            is_pinned: pinned,
            is_active: id == 1,
            lifecycle_state: TabLifecycleState::Active,
            audio_state: AudioState::Silent,
            is_keep_active: false,
        }
    }

    #[test]
    fn thousand_tabs_produce_at_most_25_visible_slots() {
        let tabs: Vec<TabStripItem> = (1..=1_000).map(|i| make_tab(i, false, None)).collect();
        let layout = VirtualizedTabStrip::compute_layout(1920, 0, &tabs, &[]);

        assert!(
            layout.visible_tabs.len() <= 25,
            "expected <= 25 visible slots, got {}",
            layout.visible_tabs.len()
        );
        assert_eq!(layout.pinned_zone_width_px, 0);
        assert_eq!(layout.clamped_scroll_offset_px, 0);
        assert_eq!(layout.normal_content_width_px, 1_000 * MIN_TAB_WIDTH_PX);
    }

    #[test]
    fn pinned_tabs_stay_in_left_36px_zone_while_normal_tabs_scroll() {
        let mut tabs = vec![make_tab(1, true, None), make_tab(2, true, None)];
        tabs.extend((3..=40).map(|i| make_tab(i, false, None)));

        let layout = VirtualizedTabStrip::compute_layout(1000, 500, &tabs, &[]);
        assert_eq!(layout.pinned_zone_width_px, 2 * PINNED_TAB_WIDTH_PX);
        assert_eq!(layout.clamped_scroll_offset_px, 500);

        let pinned_visible: Vec<_> = layout.visible_tabs.iter().filter(|s| s.is_pinned).collect();
        assert_eq!(pinned_visible.len(), 2);
        assert_eq!(pinned_visible[0].x_px, 0);
        assert_eq!(pinned_visible[0].width_px, PINNED_TAB_WIDTH_PX);
        assert_eq!(pinned_visible[1].x_px, PINNED_TAB_WIDTH_PX);
    }

    #[test]
    fn collapsed_group_hides_member_tabs_and_emits_pill() {
        let g1 = TabGroupId(7);
        let groups = vec![TabGroupMeta {
            id: g1,
            label: "Work".to_owned(),
            color_rgb: 0x33_66_FF,
            collapsed: true,
        }];
        let tabs = vec![
            make_tab(1, false, Some(g1)),
            make_tab(2, false, Some(g1)),
            make_tab(3, false, None),
        ];

        let layout = VirtualizedTabStrip::compute_layout(800, 0, &tabs, &groups);
        assert_eq!(layout.visible_group_pills.len(), 1);
        assert_eq!(layout.visible_group_pills[0].group_id, g1);
        assert_eq!(layout.visible_group_pills[0].tab_count, 2);
        assert!(layout.visible_group_pills[0].collapsed);
        assert_eq!(layout.visible_tabs.len(), 1);
        assert_eq!(layout.visible_tabs[0].tab_id, TabId::new(3));
    }

    #[test]
    fn hit_test_identifies_all_targets() {
        let g1 = TabGroupId(1);
        let groups = vec![TabGroupMeta {
            id: g1,
            label: "Docs".to_owned(),
            color_rgb: 0x00_AA_88,
            collapsed: false,
        }];
        let mut tab_audio = make_tab(2, false, Some(g1));
        tab_audio.audio_state = AudioState::Playing;
        let tabs = vec![make_tab(1, true, None), tab_audio];

        let strip = VirtualizedTabStrip::new();
        let layout = VirtualizedTabStrip::compute_layout(800, 0, &tabs, &groups);

        // Pinned tab pin toggle (top-left corner) vs body.
        assert_eq!(
            strip.hit_test(&layout, 4, 4),
            Some(TabStripHit::PinToggle(TabId::new(1)))
        );
        assert_eq!(
            strip.hit_test(&layout, 20, 20),
            Some(TabStripHit::Tab(TabId::new(1)))
        );

        // Group pill starts at x = 36.
        assert_eq!(
            strip.hit_test(&layout, 50, 16),
            Some(TabStripHit::GroupPill(g1))
        );

        // Normal tab starts at x = 36 + 88 = 124.
        let normal_slot = layout.visible_tabs.iter().find(|s| !s.is_pinned).unwrap();
        assert_eq!(
            strip.hit_test(&layout, normal_slot.x_px + 10, 16),
            Some(TabStripHit::MuteToggle(TabId::new(2)))
        );
        assert_eq!(
            strip.hit_test(&layout, normal_slot.x_px + 40, 16),
            Some(TabStripHit::Tab(TabId::new(2)))
        );
        assert_eq!(
            strip.hit_test(&layout, normal_slot.x_px + normal_slot.width_px - 5, 16),
            Some(TabStripHit::CloseButton(TabId::new(2)))
        );

        // New-tab button sits immediately adjacent to the last tab (not stranded at far right).
        let expected_plus_x = normal_slot.x_px + normal_slot.width_px + NEW_TAB_BUTTON_GAP_PX;
        assert_eq!(layout.new_tab_button_x_px, expected_plus_x);
        assert_eq!(
            strip.hit_test(&layout, expected_plus_x + 10, 16),
            Some(TabStripHit::NewTabButton)
        );
        // Empty space beyond '+' returns None (draggable window region).
        assert_eq!(strip.hit_test(&layout, 790, 16), None);
        // Below tab row returns None.
        assert_eq!(strip.hit_test(&layout, 50, 50), None);
    }
}
