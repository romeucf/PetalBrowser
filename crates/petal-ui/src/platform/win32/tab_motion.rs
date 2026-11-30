//! Paint-only tab motion, using the same layout the browser uses for tab order.

use std::time::{Duration, Instant};

use petal_core::TabId;

use crate::tab_strip::{TabStripHit, TabStripLayout, VirtualizedTabStrip, VisibleTabSlot};

const DRAG_THRESHOLD_PX: u32 = 5;
const SLIDE_DURATION: Duration = Duration::from_millis(140);
const OPEN_DURATION: Duration = Duration::from_millis(160);

pub(super) struct TabMotion {
    pub(super) enabled: bool,
    pub(super) drag: Option<TabDrag>,
    opening: Option<(TabId, Instant)>,
    settling: Option<TabId>,
    slides: Vec<Slide>,
}

struct Slide {
    id: TabId,
    offset: i32,
    started: Instant,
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
    pub(super) y_offset: i32,
    pub(super) fill_alpha: u8,
}

impl TabMotion {
    pub(super) const fn new(enabled: bool) -> Self {
        Self {
            enabled,
            drag: None,
            opening: None,
            settling: None,
            slides: Vec::new(),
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
            self.opening = self.opening.filter(|(id, _)| *id != drag.id);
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
                self.slide(drag.id, offset, now);
            }
            None
        } else {
            Some(drag.id)
        }
    }

    pub(super) fn sync_layout(
        &mut self,
        previous: &TabStripLayout,
        layout: &TabStripLayout,
        opened: Option<TabId>,
        now: Instant,
    ) {
        if !self.enabled {
            return;
        }
        self.advance(now);
        self.slides.retain(|slide| {
            layout
                .visible_tabs
                .iter()
                .any(|slot| slot.tab_id == slide.id)
        });
        let drag_id = self
            .drag
            .as_ref()
            .filter(|drag| drag.started)
            .map(|drag| drag.id);
        if (drag_id.is_some() || self.settling.is_some())
            && previous.viewport_width_px == layout.viewport_width_px
            && previous.clamped_scroll_offset_px == layout.clamped_scroll_offset_px
        {
            for slot in &layout.visible_tabs {
                if Some(slot.tab_id) == drag_id {
                    continue;
                }
                if let Some(old) = previous
                    .visible_tabs
                    .iter()
                    .find(|old| old.tab_id == slot.tab_id)
                    && old.x_px != slot.x_px
                {
                    let drawn = self.frame(previous, now).visual(old).x;
                    self.slide(slot.tab_id, drawn - coord(slot.x_px), now);
                }
            }
        }
        if let Some(id) = opened
            && layout.visible_tabs.iter().any(|slot| slot.tab_id == id)
        {
            self.opening = Some((id, now));
        }
    }

    fn slide(&mut self, id: TabId, offset: i32, now: Instant) {
        self.slides.retain(|slide| slide.id != id);
        if offset != 0 {
            self.slides.push(Slide {
                id,
                offset,
                started: now,
            });
        }
    }

    pub(super) fn advance(&mut self, now: Instant) {
        self.slides
            .retain(|slide| now.duration_since(slide.started) < SLIDE_DURATION);
        if self
            .opening
            .is_some_and(|(_, started)| now.duration_since(started) >= OPEN_DURATION)
        {
            self.opening = None;
        }
        if self
            .settling
            .is_some_and(|id| !self.slides.iter().any(|slide| slide.id == id))
        {
            self.settling = None;
        }
    }

    pub(super) fn has_frames(&self) -> bool {
        self.opening.is_some() || !self.slides.is_empty()
    }

    pub(super) fn clear_frames(&mut self) {
        self.opening = None;
        self.settling = None;
        self.slides.clear();
    }
}

impl TabFrame<'_> {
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
        let hit_slot =
            |slot: &VisibleTabSlot| slot.hit_test(self.visual(slot).x.unsigned_abs(), x, y);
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

    pub(super) fn visual(&self, slot: &VisibleTabSlot) -> TabVisual {
        let mut x = coord(slot.x_px);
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
            x = bounded_x(
                self.layout,
                slot,
                x + ease_offset(slide.offset, slide.started, self.now, SLIDE_DURATION),
            );
        }
        let (y_offset, fill_alpha) = self
            .motion
            .opening
            .filter(|(id, _)| *id == slot.tab_id)
            .map_or((0, 255), |(_, started)| {
                let y = ease_offset(5, started, self.now, OPEN_DURATION);
                let alpha = 255 - ease_offset(145, started, self.now, OPEN_DURATION);
                (y, u8::try_from(alpha).unwrap_or(255))
            });
        TabVisual {
            x,
            y_offset,
            fill_alpha,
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
    let remaining =
        1.0 - (now.duration_since(started).as_secs_f32() / duration.as_secs_f32()).min(1.0);
    (offset as f32 * remaining.powi(3)).round() as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AudioState, TabStripItem};
    use petal_core::TabLifecycleState;

    fn layout(ids: &[u64]) -> TabStripLayout {
        let tabs: Vec<_> = ids
            .iter()
            .map(|&id| TabStripItem {
                id: TabId::new(id),
                title: String::new(),
                favicon_rgba_16x16: None,
                group_id: None,
                is_pinned: id == 1,
                is_active: true,
                lifecycle_state: TabLifecycleState::Active,
                audio_state: AudioState::Silent,
                is_keep_active: false,
            })
            .collect();
        VirtualizedTabStrip::compute_layout(1200, 0, &tabs, &[])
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
}
