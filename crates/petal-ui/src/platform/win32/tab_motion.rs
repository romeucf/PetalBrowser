//! Paint-only tab motion, using the same layout the browser uses for tab order.
//!
//! Powered by Petal's centralized [`crate::motion`] design tokens:
//! - Interruptible FLIP position & width redistribution on open, close, pin, and reorder.
//! - Multi-tab opening rise + alpha reveal (handles rapid `Ctrl+T` cleanly).
//! - Smooth collapsing ghost tabs on close (handles rapid `Ctrl+W` cleanly).
//! - Smooth per-tab hover pill fade & active-tab highlight transition.
//! - Interruptible hover bloom for the built-in tab favicon.

use std::time::{Duration, Instant};

use petal_core::TabId;

use super::tab_favicon_motion::TabFaviconMotion;
use crate::canvas::PixelCanvas;
use crate::icons::FlowerPose;
use crate::model::{ChromeViewModel, TabStripItem};
use crate::motion::{AnimatedFloat, EaseCurve, durations, lerp_f32, progress};
use crate::tab_strip::{
    NEW_TAB_BUTTON_WIDTH_PX, TabStripHit, TabStripLayout, VirtualizedTabStrip, VisibleTabSlot,
};

const DRAG_THRESHOLD_PX: u32 = 5;
const SLIDE_DURATION: Duration = durations::FAST;
const OPEN_DURATION: Duration = durations::NORMAL;
const CLOSE_DURATION: Duration = durations::FAST;
const BLOSSOM_OPEN_DURATION: Duration = durations::SLOW;
const BLOSSOM_CLOSE_DURATION: Duration = durations::NORMAL;
const MAX_CLOSING_GHOSTS: usize = 6;
const MAX_OPENING_TABS: usize = 8;

pub(super) struct TabMotion {
    pub(super) enabled: bool,
    pub(super) drag: Option<TabDrag>,
    pub(super) favicons: TabFaviconMotion,
    opening: Vec<OpeningTab>,
    closing: Vec<ClosingTab>,
    settling: Option<TabId>,
    slides: Vec<Slide>,
    hover_levels: Vec<TabScalar>,
    hovered_tab: Option<TabId>,
    blossom_levels: Vec<TabScalar>,
    blossom_hover: Option<TabId>,
    active_levels: Vec<TabScalar>,
    active_tab: Option<TabId>,
    new_tab_x: AnimatedFloat,
    new_tab_x_seeded: bool,
}

struct OpeningTab {
    id: TabId,
    started: Instant,
}

struct ClosingTab {
    x: i32,
    width: u32,
    was_active: bool,
    started: Instant,
}

struct Slide {
    id: TabId,
    x_offset: i32,
    width_offset: i32,
    started: Instant,
}

struct TabScalar {
    id: TabId,
    anim: AnimatedFloat,
}

pub(super) struct TabDrag {
    id: TabId,
    pub(super) started: bool,
    press_x: i32,
    grip: i32,
    x: i32,
    requested_index: usize,
}

pub(super) struct TabFrame<'a> {
    pub(super) layout: &'a TabStripLayout,
    motion: &'a TabMotion,
    now: Instant,
}

pub(super) struct TabVisual {
    pub(super) x: i32,
    pub(super) width_px: u32,
    pub(super) y_offset: i32,
    pub(super) fill_alpha: u8,
    pub(super) hover_t: f32,
    pub(super) active_t: f32,
}

pub(super) struct ClosingGhostVisual {
    pub(super) x: f32,
    pub(super) width: f32,
    pub(super) y_offset: f32,
    pub(super) alpha: u8,
    pub(super) was_active: bool,
}

impl TabMotion {
    pub(super) const fn new(enabled: bool) -> Self {
        Self {
            enabled,
            drag: None,
            favicons: TabFaviconMotion::new(),
            opening: Vec::new(),
            closing: Vec::new(),
            settling: None,
            slides: Vec::new(),
            hover_levels: Vec::new(),
            hovered_tab: None,
            blossom_levels: Vec::new(),
            blossom_hover: None,
            active_levels: Vec::new(),
            active_tab: None,
            new_tab_x: AnimatedFloat::new(0.0),
            new_tab_x_seeded: false,
        }
    }

    pub(super) const fn frame<'a>(
        &'a self,
        layout: &'a TabStripLayout,
        now: Instant,
    ) -> TabFrame<'a> {
        TabFrame {
            layout,
            motion: self,
            now,
        }
    }

    pub(super) fn set_hovered_tab(&mut self, next: Option<TabId>, now: Instant) {
        if self.hovered_tab == next {
            return;
        }
        let prev = self.hovered_tab;
        self.hovered_tab = next;
        if let Some(id) = prev {
            set_scalar(
                &mut self.hover_levels,
                id,
                0.0,
                now,
                durations::FAST,
                EaseCurve::Standard,
                self.enabled,
            );
        }
        if let Some(id) = next {
            set_scalar(
                &mut self.hover_levels,
                id,
                1.0,
                now,
                durations::INSTANT,
                EaseCurve::OutExpo,
                self.enabled,
            );
        }
    }

    pub(super) fn set_blossom_hover(&mut self, next: Option<TabId>) -> bool {
        std::mem::replace(&mut self.blossom_hover, next) != next
    }

    pub(super) fn sync_blossom(
        &mut self,
        layout: &TabStripLayout,
        model: &ChromeViewModel,
        now: Instant,
    ) {
        if !self.enabled {
            return;
        }
        let visible_tab = |id| {
            layout
                .visible_tabs
                .iter()
                .find(|slot| slot.tab_id == id)
                .and_then(|slot| model.tabs.get(slot.tab_index))
        };
        // Let an existing bloom relax during the loading or favicon transition.
        self.blossom_levels.retain(|entry| {
            visible_tab(entry.id).is_some_and(|tab| {
                tab.favicon_rgba_16x16.is_none() || self.favicons.is_transitioning(entry.id)
            })
        });
        let next = self.blossom_hover.filter(|&id| {
            visible_tab(id).is_some_and(|tab| !tab.is_loading && tab.favicon_rgba_16x16.is_none())
        });
        if let Some(previous) = self
            .blossom_levels
            .iter_mut()
            .find(|entry| entry.anim.target() > 0.0)
        {
            if Some(previous.id) == next {
                return;
            }
            previous
                .anim
                .animate_to(0.0, now, BLOSSOM_CLOSE_DURATION, EaseCurve::Standard, true);
        }
        if let Some(id) = next {
            set_scalar(
                &mut self.blossom_levels,
                id,
                1.0,
                now,
                BLOSSOM_OPEN_DURATION,
                EaseCurve::SpringSnappy,
                true,
            );
        }
    }

    pub(super) fn press(&mut self, slot: &VisibleTabSlot, pointer_x: i32, drawn_x: i32) {
        self.drag = Some(TabDrag {
            id: slot.tab_id,
            started: false,
            press_x: pointer_x,
            grip: pointer_x - drawn_x,
            x: drawn_x,
            requested_index: slot.tab_index,
        });
    }

    pub(super) fn move_pointer(
        &mut self,
        layout: &TabStripLayout,
        pointer_x: i32,
    ) -> Option<(TabId, usize)> {
        let drag = self.drag.as_mut()?;
        if !drag.started && pointer_x.abs_diff(drag.press_x) < DRAG_THRESHOLD_PX {
            return None;
        }
        let source = layout
            .visible_tabs
            .iter()
            .find(|slot| slot.tab_id == drag.id)?;
        if !drag.started {
            drag.started = true;
            self.opening.retain(|item| item.id != drag.id);
            self.settling = None;
            self.slides.retain(|slide| slide.id != drag.id);
        }
        let pointer_origin = pointer_x - drag.grip;
        drag.x = bounded_x(layout, source, pointer_origin);
        let center = pointer_origin + coord(source.width_px) / 2;
        let mut target = source.tab_index;
        for peer in layout
            .visible_tabs
            .iter()
            .filter(|slot| slot.is_pinned == source.is_pinned)
        {
            let midpoint = coord(peer.x_px) + coord(peer.width_px) / 2;
            let crossed_left = peer.tab_index < target && center <= midpoint;
            let crossed_right = peer.tab_index > source.tab_index && center >= midpoint;
            if crossed_left || crossed_right {
                target = peer.tab_index;
            }
        }
        if target == drag.requested_index {
            return None;
        }
        drag.requested_index = target;
        Some((drag.id, target))
    }

    pub(super) fn finish_drag(&mut self, layout: &TabStripLayout, now: Instant) -> Option<TabId> {
        let drag = self.drag.take()?;
        if drag.started {
            if self.enabled
                && let Some(slot) = layout
                    .visible_tabs
                    .iter()
                    .find(|slot| slot.tab_id == drag.id)
            {
                let offset = drag.x - coord(slot.x_px);
                self.settling = (offset != 0).then_some(drag.id);
                self.slide(drag.id, offset, 0, now);
            }
            None
        } else {
            Some(drag.id)
        }
    }

    #[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
    pub(super) fn sync_layout(
        &mut self,
        previous: &TabStripLayout,
        layout: &TabStripLayout,
        opened: Option<TabId>,
        now: Instant,
    ) {
        let next_active = layout
            .visible_tabs
            .iter()
            .find(|slot| slot.is_active)
            .map(|slot| slot.tab_id);

        if !self.enabled {
            self.active_tab = next_active;
            self.new_tab_x.snap(layout.new_tab_button_x_px as f32);
            self.new_tab_x_seeded = true;
            return;
        }
        self.advance(now);

        let same_viewport = previous.viewport_width_px == layout.viewport_width_px
            && previous.clamped_scroll_offset_px == layout.clamped_scroll_offset_px;

        // Capture closing tab ghosts before pruning slides so closing tabs collapse smoothly.
        if same_viewport {
            for old in &previous.visible_tabs {
                if !layout
                    .visible_tabs
                    .iter()
                    .any(|slot| slot.tab_id == old.tab_id)
                {
                    let vis = self.frame(previous, now).visual(old);
                    if self.closing.len() >= MAX_CLOSING_GHOSTS {
                        self.closing.remove(0);
                    }
                    self.closing.push(ClosingTab {
                        x: vis.x,
                        width: vis.width_px,
                        was_active: old.is_active,
                        started: now,
                    });
                }
            }
        }

        // Snapshot current visual positions & widths of surviving tabs BEFORE updating slides
        // so FLIP redistribution handles tab open, tab close, reorder, and pin/unpin smoothly.
        let drag_id = self
            .drag
            .as_ref()
            .filter(|drag| drag.started)
            .map(|drag| drag.id);
        let mut pending_slides = Vec::new();
        if same_viewport {
            let prev_frame = self.frame(previous, now);
            for slot in &layout.visible_tabs {
                if Some(slot.tab_id) == drag_id {
                    continue;
                }
                if let Some(old) = previous
                    .visible_tabs
                    .iter()
                    .find(|old| old.tab_id == slot.tab_id)
                    && (old.x_px != slot.x_px || old.width_px != slot.width_px)
                {
                    let vis = prev_frame.visual(old);
                    let x_delta = vis.x - coord(slot.x_px);
                    let w_delta = coord(vis.width_px) - coord(slot.width_px);
                    if x_delta != 0 || w_delta != 0 {
                        pending_slides.push((slot.tab_id, x_delta, w_delta));
                    }
                }
            }
        }

        self.slides.retain(|slide| {
            layout
                .visible_tabs
                .iter()
                .any(|slot| slot.tab_id == slide.id)
        });
        for (id, x_delta, w_delta) in pending_slides {
            self.slide(id, x_delta, w_delta, now);
        }

        // Smoothly glide the '+' new-tab button when tabs open/close/resize within the same viewport.
        let target_plus_x = layout.new_tab_button_x_px as f32;
        if !self.new_tab_x_seeded || !same_viewport {
            self.new_tab_x.snap(target_plus_x);
            self.new_tab_x_seeded = true;
        } else if previous.new_tab_button_x_px != layout.new_tab_button_x_px {
            self.new_tab_x.animate_to(
                target_plus_x,
                now,
                SLIDE_DURATION,
                EaseCurve::Standard,
                self.enabled,
            );
        }

        // Smooth active-tab pill highlight crossfade when switching tabs.
        if self.active_tab != next_active {
            if let Some(old_id) = self.active_tab
                && layout.visible_tabs.iter().any(|slot| slot.tab_id == old_id)
            {
                ensure_scalar_seeded(&mut self.active_levels, old_id, 1.0);
                set_scalar(
                    &mut self.active_levels,
                    old_id,
                    0.0,
                    now,
                    durations::FAST,
                    EaseCurve::Standard,
                    self.enabled,
                );
            }
            if let Some(new_id) = next_active {
                // Only crossfade if we had a prior active tab and this isn't a freshly opened tab
                // (newly opened tabs already have their own rise + alpha entrance).
                if self.active_tab.is_some() && opened != Some(new_id) {
                    ensure_scalar_seeded(&mut self.active_levels, new_id, 0.0);
                    set_scalar(
                        &mut self.active_levels,
                        new_id,
                        1.0,
                        now,
                        durations::FAST,
                        EaseCurve::OutExpo,
                        self.enabled,
                    );
                } else {
                    self.active_levels.retain(|s| s.id != new_id);
                }
            }
            self.active_tab = next_active;
        }

        self.hover_levels.retain(|entry| {
            layout
                .visible_tabs
                .iter()
                .any(|slot| slot.tab_id == entry.id)
        });
        self.active_levels.retain(|entry| {
            layout
                .visible_tabs
                .iter()
                .any(|slot| slot.tab_id == entry.id)
        });

        if let Some(id) = opened
            && layout.visible_tabs.iter().any(|slot| slot.tab_id == id)
        {
            self.opening.retain(|item| item.id != id);
            if self.opening.len() >= MAX_OPENING_TABS {
                self.opening.remove(0);
            }
            self.opening.push(OpeningTab { id, started: now });
        }
    }

    fn slide(&mut self, id: TabId, x_offset: i32, width_offset: i32, now: Instant) {
        self.slides.retain(|slide| slide.id != id);
        if x_offset != 0 || width_offset != 0 {
            self.slides.push(Slide {
                id,
                x_offset,
                width_offset,
                started: now,
            });
        }
    }

    pub(super) fn advance(&mut self, now: Instant) {
        self.favicons.advance(now);
        self.slides
            .retain(|slide| now.saturating_duration_since(slide.started) < SLIDE_DURATION);
        self.opening
            .retain(|item| now.saturating_duration_since(item.started) < OPEN_DURATION);
        self.closing
            .retain(|ghost| now.saturating_duration_since(ghost.started) < CLOSE_DURATION);
        if self
            .settling
            .is_some_and(|id| !self.slides.iter().any(|slide| slide.id == id))
        {
            self.settling = None;
        }
        self.new_tab_x.advance(now);
        for entry in &mut self.hover_levels {
            entry.anim.advance(now);
        }
        self.hover_levels
            .retain(|entry| entry.anim.is_active() || entry.anim.target() > 0.0);
        for entry in &mut self.blossom_levels {
            entry.anim.advance(now);
        }
        self.blossom_levels
            .retain(|entry| entry.anim.is_active() || entry.anim.target() > 0.0);
        for entry in &mut self.active_levels {
            entry.anim.advance(now);
        }
        self.active_levels.retain(|entry| entry.anim.is_active());
    }

    pub(super) fn has_frames(&self) -> bool {
        self.favicons.has_frames()
            || !self.opening.is_empty()
            || !self.closing.is_empty()
            || !self.slides.is_empty()
            || self.new_tab_x.is_active()
            || self.hover_levels.iter().any(|e| e.anim.is_active())
            || self.blossom_levels.iter().any(|e| e.anim.is_active())
            || self.active_levels.iter().any(|e| e.anim.is_active())
    }

    pub(super) fn clear_frames(&mut self) {
        self.favicons.clear();
        self.opening.clear();
        self.closing.clear();
        self.settling = None;
        self.slides.clear();
        self.new_tab_x.snap(self.new_tab_x.target());
        for entry in &mut self.hover_levels {
            entry.anim.snap(entry.anim.target());
        }
        self.hover_levels.retain(|entry| entry.anim.target() > 0.0);
        self.blossom_levels
            .retain(|entry| self.enabled && entry.anim.target() > 0.0);
        for entry in &mut self.blossom_levels {
            entry.anim.snap(entry.anim.target());
        }
        self.active_levels.clear();
    }
}

fn ensure_scalar_seeded(list: &mut Vec<TabScalar>, id: TabId, initial: f32) {
    if !list.iter().any(|entry| entry.id == id) {
        list.push(TabScalar {
            id,
            anim: AnimatedFloat::new(initial),
        });
    }
}

fn set_scalar(
    list: &mut Vec<TabScalar>,
    id: TabId,
    target: f32,
    now: Instant,
    duration: Duration,
    curve: EaseCurve,
    enabled: bool,
) {
    if let Some(entry) = list.iter_mut().find(|entry| entry.id == id) {
        entry.anim.animate_to(target, now, duration, curve, enabled);
    } else {
        let mut anim = AnimatedFloat::new(1.0 - target);
        anim.animate_to(target, now, duration, curve, enabled);
        list.push(TabScalar { id, anim });
    }
}

impl TabFrame<'_> {
    pub(super) fn paint_favicon(
        &self,
        canvas: &mut PixelCanvas<'_>,
        tab: &TabStripItem,
        position: (i32, i32),
    ) {
        let (spread, lift) = self.petal_blossom(tab.id);
        self.motion.favicons.paint(
            canvas,
            tab,
            position,
            FlowerPose::blossom(spread, lift),
            self.motion.enabled,
            self.now,
        );
    }

    pub(super) fn petal_blossom(&self, id: TabId) -> (f32, f32) {
        if !self.motion.enabled {
            let lift = if self.motion.blossom_hover == Some(id) {
                0.65
            } else {
                0.0
            };
            return (0.0, lift);
        }
        let spread = self
            .motion
            .blossom_levels
            .iter()
            .find(|entry| entry.id == id)
            .map_or(0.0, |entry| entry.anim.value(self.now));
        (spread, spread.min(1.0))
    }

    pub(super) fn hit_test(&self, x: u32, y: u32) -> Option<TabStripHit> {
        let base_hit = VirtualizedTabStrip::new().hit_test(self.layout, x, y);
        let foreground = self.foreground();
        if self.motion.slides.is_empty() && foreground.is_none() {
            return base_hit;
        }
        if x >= self.layout.viewport_width_px || matches!(base_hit, Some(TabStripHit::NewTabButton))
        {
            return base_hit;
        }
        let hit_slot = |slot: &VisibleTabSlot| {
            let vis = self.visual(slot);
            let mut effective = *slot;
            effective.width_px = vis.width_px;
            effective.hit_test(vis.x.unsigned_abs(), x, y)
        };
        self.layout
            .visible_tabs
            .iter()
            .find(|slot| Some(slot.tab_id) == foreground)
            .and_then(hit_slot)
            .or_else(|| self.layout.visible_tabs.iter().rev().find_map(hit_slot))
            .or(base_hit.filter(|hit| matches!(hit, TabStripHit::GroupPill(_))))
    }

    pub(super) fn foreground(&self) -> Option<TabId> {
        self.motion
            .drag
            .as_ref()
            .filter(|drag| drag.started)
            .map(|drag| drag.id)
            .or(self.motion.settling)
    }

    pub(super) fn is_dragging(&self, id: TabId) -> bool {
        self.motion
            .drag
            .as_ref()
            .is_some_and(|drag| drag.started && drag.id == id)
    }

    #[allow(clippy::cast_precision_loss)]
    pub(super) fn new_tab_button_x(&self) -> f32 {
        let max_x = self
            .layout
            .viewport_width_px
            .saturating_sub(NEW_TAB_BUTTON_WIDTH_PX) as f32;
        if self.motion.new_tab_x.is_active() {
            self.motion.new_tab_x.value(self.now).clamp(0.0, max_x)
        } else {
            self.layout.new_tab_button_x_px as f32
        }
    }

    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub(super) fn closing_ghosts(&self) -> Vec<ClosingGhostVisual> {
        let mut out = Vec::with_capacity(self.motion.closing.len());
        for ghost in &self.motion.closing {
            let p = progress(ghost.started, self.now, CLOSE_DURATION);
            if p >= 1.0 {
                continue;
            }
            let eased = EaseCurve::Exit.sample(p);
            let remain = 1.0 - eased;
            let width = (ghost.width as f32 * lerp_f32(1.0, 0.25, eased)).max(8.0);
            let alpha = ((if ghost.was_active { 190.0 } else { 145.0 }) * remain)
                .round()
                .clamp(0.0, 255.0) as u8;
            out.push(ClosingGhostVisual {
                x: ghost.x as f32,
                width,
                y_offset: eased * 3.0,
                alpha,
                was_active: ghost.was_active,
            });
        }
        out
    }

    #[allow(clippy::cast_sign_loss)]
    pub(super) fn visual(&self, slot: &VisibleTabSlot) -> TabVisual {
        let mut x = coord(slot.x_px);
        let mut width_px = slot.width_px;
        if let Some(drag) = &self.motion.drag
            && drag.started
            && drag.id == slot.tab_id
        {
            x = bounded_x(self.layout, slot, drag.x);
        } else if let Some(slide) = self
            .motion
            .slides
            .iter()
            .find(|slide| slide.id == slot.tab_id)
        {
            let left = if slot.is_pinned {
                0
            } else {
                coord(self.layout.pinned_zone_width_px)
            };
            let max_x = coord(self.layout.viewport_width_px);
            x = (x + ease_offset(slide.x_offset, slide.started, self.now, SLIDE_DURATION))
                .clamp(left, max_x);
            if slide.width_offset != 0 {
                let w_off =
                    ease_offset(slide.width_offset, slide.started, self.now, SLIDE_DURATION);
                width_px = (coord(width_px) + w_off).max(24) as u32;
            }
        }
        let (y_offset, fill_alpha) = self
            .motion
            .opening
            .iter()
            .find(|item| item.id == slot.tab_id)
            .map_or((0, 255), |item| {
                let y = ease_offset(5, item.started, self.now, OPEN_DURATION);
                let alpha = 255 - ease_offset(145, item.started, self.now, OPEN_DURATION);
                (y, u8::try_from(alpha).unwrap_or(255))
            });
        let hover_t = self
            .motion
            .hover_levels
            .iter()
            .find(|entry| entry.id == slot.tab_id)
            .map_or(0.0, |entry| entry.anim.value(self.now).clamp(0.0, 1.0));
        let active_t = self
            .motion
            .active_levels
            .iter()
            .find(|entry| entry.id == slot.tab_id)
            .map_or(if slot.is_active { 1.0 } else { 0.0 }, |entry| {
                entry.anim.value(self.now).clamp(0.0, 1.0)
            });
        TabVisual {
            x,
            width_px,
            y_offset,
            fill_alpha,
            hover_t,
            active_t,
        }
    }
}

fn bounded_x(layout: &TabStripLayout, slot: &VisibleTabSlot, x: i32) -> i32 {
    let left = if slot.is_pinned {
        0
    } else {
        layout.pinned_zone_width_px
    };
    let right = if slot.is_pinned {
        layout.pinned_zone_width_px.min(layout.new_tab_button_x_px)
    } else {
        layout.new_tab_button_x_px
    };
    let last_x = right.saturating_sub(slot.width_px).max(left);
    x.clamp(coord(left), coord(last_x))
}

fn coord(px: u32) -> i32 {
    i32::try_from(px).unwrap_or(i32::MAX)
}

#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn ease_offset(offset: i32, started: Instant, now: Instant, duration: Duration) -> i32 {
    let remaining = 1.0 - EaseCurve::Standard.sample(progress(started, now, duration));
    (offset as f32 * remaining).round() as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AudioState, TabStripItem};
    use petal_core::TabLifecycleState;

    fn layout_with_active(ids: &[u64], active_id: u64) -> TabStripLayout {
        let tabs: Vec<_> = ids
            .iter()
            .map(|&id| TabStripItem {
                id: TabId::new(id),
                title: String::new(),
                favicon_rgba_16x16: None,
                group_id: None,
                is_pinned: id == 1,
                is_active: id == active_id,
                is_loading: false,
                lifecycle_state: TabLifecycleState::Active,
                audio_state: AudioState::Silent,
                is_keep_active: false,
            })
            .collect();
        VirtualizedTabStrip::compute_layout(1200, 0, &tabs, &[])
    }

    fn layout(ids: &[u64]) -> TabStripLayout {
        layout_with_active(ids, ids.first().copied().unwrap_or(1))
    }

    #[test]
    fn drag_retargets_from_current_positions_and_settles() {
        let now = Instant::now();
        let original = layout(&[1, 2, 3]);
        let reordered = layout(&[1, 3, 2]);
        let source = &original.visible_tabs[1];
        let peer = &original.visible_tabs[2];
        let grip = 32;
        let press_at = coord(source.x_px) + grip;
        let mut motion = TabMotion::new(true);
        motion.press(source, press_at, coord(source.x_px));
        assert_eq!(motion.move_pointer(&original, press_at + 3), None);
        assert_eq!(motion.frame(&original, now).foreground(), None);
        assert_eq!(motion.move_pointer(&original, -100), None); // Pinned tabs stay put.
        assert_eq!(
            motion.move_pointer(&original, coord(peer.x_px) + grip + 10),
            Some((source.tab_id, 2))
        );
        motion.sync_layout(&original, &reordered, None, now);
        assert_eq!(
            motion
                .frame(&reordered, now)
                .visual(&reordered.visible_tabs[1])
                .x,
            coord(peer.x_px)
        );

        let midway = now + Duration::from_millis(32);
        let peer_x = motion
            .frame(&reordered, midway)
            .visual(&reordered.visible_tabs[1])
            .x;
        assert_eq!(
            motion.move_pointer(&reordered, press_at - 12),
            Some((source.tab_id, 1))
        );
        motion.sync_layout(&reordered, &original, None, midway);
        assert_eq!(motion.frame(&original, midway).visual(peer).x, peer_x);
        assert_eq!(motion.finish_drag(&original, midway), None);
        assert_eq!(motion.frame(&original, midway).foreground(), None);
        let done = midway + SLIDE_DURATION;
        motion.advance(done);
        assert_eq!(
            motion.frame(&original, done).visual(source).x,
            coord(source.x_px)
        );
        assert!(!motion.has_frames());

        motion.press(source, press_at, coord(source.x_px));
        assert_eq!(motion.move_pointer(&original, press_at + 30), None);
        assert_eq!(motion.finish_drag(&original, done), None);
        assert_eq!(
            motion.frame(&original, done).visual(source).x,
            coord(source.x_px) + 30
        );
        assert!(motion.has_frames());
    }

    #[test]
    fn only_new_tab_rises_and_motion_can_be_disabled() {
        let now = Instant::now();
        let previous = layout(&[1, 2]);
        let current = layout(&[1, 2, 3]);
        let opened = &current.visible_tabs[2];
        let mut motion = TabMotion::new(true);
        motion.sync_layout(&previous, &current, Some(opened.tab_id), now);
        let frame = motion.frame(&current, now);
        assert_eq!(frame.visual(&current.visible_tabs[1]).y_offset, 0);
        assert_eq!(frame.visual(opened).y_offset, 5);
        assert!(frame.visual(opened).fill_alpha < 255);
        let done = now + OPEN_DURATION;
        motion.advance(done);
        assert_eq!(motion.frame(&current, done).visual(opened).fill_alpha, 255);
        assert!(!motion.has_frames());

        motion.enabled = false;
        motion.sync_layout(&previous, &current, Some(opened.tab_id), now);
        assert_eq!(motion.frame(&current, now).visual(opened).y_offset, 0);
        assert!(!motion.has_frames());
    }

    #[test]
    fn closing_tab_spawns_ghost_and_slides_siblings_smoothly() {
        let now = Instant::now();
        let three = layout_with_active(&[1, 2, 3, 4], 3);
        let two = layout_with_active(&[1, 2, 4], 4);
        let mut motion = TabMotion::new(true);
        motion.sync_layout(&three, &three, None, now);

        // Close middle tab 3: tab 4 should smoothly slide left from its prior x, and ghost should fade out.
        let t1 = now + Duration::from_millis(10);
        let old_tab4_x = coord(three.visible_tabs[3].x_px);
        motion.sync_layout(&three, &two, None, t1);
        let frame = motion.frame(&two, t1);
        assert_eq!(frame.closing_ghosts().len(), 1);
        assert_eq!(frame.visual(&two.visible_tabs[2]).x, old_tab4_x);

        let done = t1 + CLOSE_DURATION + SLIDE_DURATION;
        motion.advance(done);
        assert!(motion.frame(&two, done).closing_ghosts().is_empty());
        assert_eq!(
            motion.frame(&two, done).visual(&two.visible_tabs[2]).x,
            coord(two.visible_tabs[2].x_px)
        );
        assert!(!motion.has_frames());
    }

    #[test]
    fn rapid_open_and_close_burst_remains_bounded_and_settles() {
        let mut t = Instant::now();
        let mut motion = TabMotion::new(true);
        let mut prev = layout(&[1, 2]);
        for n in 3..=12_u64 {
            let ids: Vec<u64> = (1..=n).collect();
            let next = layout_with_active(&ids, n);
            motion.sync_layout(&prev, &next, Some(TabId::new(n)), t);
            t += Duration::from_millis(20);
            prev = next;
        }
        assert!(motion.opening.len() <= MAX_OPENING_TABS);

        for n in (3..=12_u64).rev() {
            let ids: Vec<u64> = (1..n).collect();
            let next = layout_with_active(&ids, n - 1);
            motion.sync_layout(&prev, &next, None, t);
            t += Duration::from_millis(15);
            prev = next;
        }
        assert!(motion.closing.len() <= MAX_CLOSING_GHOSTS);

        let settled = t + Duration::from_secs(1);
        motion.advance(settled);
        assert!(!motion.has_frames());
    }
}
