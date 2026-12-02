//! Unified micro-interaction controller for Petal's top chrome strip.
//!
//! Coordinates hover fades, tactile button presses, omnibox focus-ring expansion,
//! reload icon spin, bookmark star spring pop, smooth top-chrome page loading progress
//! bar + active-tab spinner, and Private/Incognito accent tinting.

use std::time::Instant;

use super::ChromeHover;
use crate::motion::{AnimatedFloat, EaseCurve, PulseAnim, durations, lerp_u8};

struct HoverEntry {
    target: ChromeHover,
    anim: AnimatedFloat,
}

/// Paint-time visual snapshot of the loading progress bar.
#[derive(Debug, Clone, Copy)]
pub(super) struct LoadBarVisual {
    /// Progress fraction in `[0.0, 1.0]`.
    pub(super) fraction: f32,
    /// Bar opacity in `0..=255`.
    pub(super) alpha: u8,
    /// Active spinner angle in degrees (`0..360`) when actively loading.
    pub(super) spinner_deg: Option<f32>,
}

pub(super) struct ChromeMotion {
    pub(super) enabled: bool,
    hovered: Option<ChromeHover>,
    hovers: Vec<HoverEntry>,
    pressed: Option<ChromeHover>,
    press_level: AnimatedFloat,
    omnibox_focus: AnimatedFloat,
    reload_spin: PulseAnim,
    back_nav_pulse: PulseAnim,
    forward_nav_pulse: PulseAnim,
    star_pop: PulseAnim,
    star_color: AnimatedFloat,
    last_bookmarked: Option<bool>,
    is_loading: bool,
    load_started: Option<Instant>,
    load_finish_progress: AnimatedFloat,
    load_bar_alpha: AnimatedFloat,
    private_tint: AnimatedFloat,
    last_private: Option<bool>,
}

impl ChromeMotion {
    pub(super) const fn new(enabled: bool) -> Self {
        Self {
            enabled,
            hovered: None,
            hovers: Vec::new(),
            pressed: None,
            press_level: AnimatedFloat::new(0.0),
            omnibox_focus: AnimatedFloat::new(0.0),
            reload_spin: PulseAnim::new(),
            back_nav_pulse: PulseAnim::new(),
            forward_nav_pulse: PulseAnim::new(),
            star_pop: PulseAnim::new(),
            star_color: AnimatedFloat::new(0.0),
            last_bookmarked: None,
            is_loading: false,
            load_started: None,
            load_finish_progress: AnimatedFloat::new(0.0),
            load_bar_alpha: AnimatedFloat::new(0.0),
            private_tint: AnimatedFloat::new(0.0),
            last_private: None,
        }
    }

    pub(super) fn set_hovered(&mut self, next: Option<ChromeHover>, now: Instant) {
        if self.hovered == next {
            return;
        }
        let prev = self.hovered;
        self.hovered = next;
        if let Some(target) = prev {
            self.set_hover_target(target, 0.0, now, durations::FAST, EaseCurve::Standard);
        }
        if let Some(target) = next {
            self.set_hover_target(target, 1.0, now, durations::INSTANT, EaseCurve::OutExpo);
        }
    }

    fn set_hover_target(
        &mut self,
        target: ChromeHover,
        value: f32,
        now: Instant,
        duration: std::time::Duration,
        curve: EaseCurve,
    ) {
        if let Some(entry) = self.hovers.iter_mut().find(|e| e.target == target) {
            entry
                .anim
                .animate_to(value, now, duration, curve, self.enabled);
        } else {
            let mut anim = AnimatedFloat::new(1.0 - value);
            anim.animate_to(value, now, duration, curve, self.enabled);
            self.hovers.push(HoverEntry { target, anim });
        }
    }

    pub(super) fn press(&mut self, target: ChromeHover, now: Instant) {
        self.pressed = Some(target);
        self.press_level.animate_to(
            1.0,
            now,
            durations::INSTANT,
            EaseCurve::OutExpo,
            self.enabled,
        );
    }

    pub(super) fn release_press(&mut self, now: Instant) {
        if self.pressed.is_some() || self.press_level.target() > 0.0 {
            self.press_level.animate_to(
                0.0,
                now,
                durations::INSTANT,
                EaseCurve::SpringSnappy,
                self.enabled,
            );
            if !self.enabled {
                self.pressed = None;
            }
        }
    }

    pub(super) fn trigger_reload_spin(&mut self, now: Instant) {
        self.reload_spin
            .trigger(now, durations::SPIN, EaseCurve::OutExpo, self.enabled);
    }

    pub(super) fn trigger_nav_pulse(&mut self, forward: bool, now: Instant) {
        if forward {
            self.forward_nav_pulse.trigger(
                now,
                durations::NORMAL,
                EaseCurve::OutExpo,
                self.enabled,
            );
        } else {
            self.back_nav_pulse
                .trigger(now, durations::NORMAL, EaseCurve::OutExpo, self.enabled);
        }
    }

    pub(super) fn set_omnibox_focused(&mut self, focused: bool, now: Instant) {
        let target = if focused { 1.0 } else { 0.0 };
        let curve = if focused {
            EaseCurve::OutExpo
        } else {
            EaseCurve::Standard
        };
        self.omnibox_focus
            .animate_to(target, now, durations::FAST, curve, self.enabled);
    }

    pub(super) fn sync_model_state(
        &mut self,
        bookmarked: bool,
        is_loading: bool,
        is_private: bool,
        now: Instant,
    ) {
        // Bookmark star spring pop + smooth color blend.
        match self.last_bookmarked {
            None => {
                self.star_color.snap(if bookmarked { 1.0 } else { 0.0 });
            }
            Some(prev) if prev != bookmarked => {
                let target = if bookmarked { 1.0 } else { 0.0 };
                self.star_color.animate_to(
                    target,
                    now,
                    durations::FAST,
                    EaseCurve::OutExpo,
                    self.enabled,
                );
                if bookmarked {
                    self.star_pop.trigger(
                        now,
                        durations::NORMAL,
                        EaseCurve::SpringSnappy,
                        self.enabled,
                    );
                }
            }
            Some(_) => {}
        }
        self.last_bookmarked = Some(bookmarked);

        // Page loading progress bar & spinner lifecycle.
        if is_loading != self.is_loading {
            self.is_loading = is_loading;
            if is_loading {
                self.load_started = Some(now);
                self.load_finish_progress.snap(0.08);
                self.load_bar_alpha.animate_to(
                    1.0,
                    now,
                    durations::INSTANT,
                    EaseCurve::OutExpo,
                    self.enabled,
                );
            } else {
                let current_frac = self.active_loading_fraction(now);
                self.load_started = None;
                self.load_finish_progress.snap(current_frac);
                self.load_finish_progress.animate_to(
                    1.0,
                    now,
                    durations::FAST,
                    EaseCurve::OutExpo,
                    self.enabled,
                );
                self.load_bar_alpha.animate_to(
                    0.0,
                    now,
                    durations::NORMAL,
                    EaseCurve::Exit,
                    self.enabled,
                );
            }
        }

        // Private / Incognito subtle obsidian-violet accent transition.
        match self.last_private {
            None => {
                self.private_tint.snap(if is_private { 1.0 } else { 0.0 });
            }
            Some(prev) if prev != is_private => {
                self.private_tint.animate_to(
                    if is_private { 1.0 } else { 0.0 },
                    now,
                    durations::SLOW,
                    EaseCurve::Standard,
                    self.enabled,
                );
            }
            Some(_) => {}
        }
        self.last_private = Some(is_private);
    }

    pub(super) fn advance(&mut self, now: Instant) {
        for entry in &mut self.hovers {
            entry.anim.advance(now);
        }
        self.hovers
            .retain(|entry| entry.anim.is_active() || entry.anim.target() > 0.0);

        if !self.press_level.advance(now) && self.press_level.target() <= 0.0 {
            self.pressed = None;
        }
        self.omnibox_focus.advance(now);
        self.reload_spin.advance(now);
        self.back_nav_pulse.advance(now);
        self.forward_nav_pulse.advance(now);
        self.star_pop.advance(now);
        self.star_color.advance(now);
        self.load_finish_progress.advance(now);
        self.load_bar_alpha.advance(now);
        self.private_tint.advance(now);
    }

    pub(super) fn has_frames(&self) -> bool {
        (self.enabled && self.is_loading)
            || self.hovers.iter().any(|e| e.anim.is_active())
            || self.press_level.is_active()
            || self.omnibox_focus.is_active()
            || self.reload_spin.is_active()
            || self.back_nav_pulse.is_active()
            || self.forward_nav_pulse.is_active()
            || self.star_pop.is_active()
            || self.star_color.is_active()
            || self.load_finish_progress.is_active()
            || self.load_bar_alpha.is_active()
            || self.private_tint.is_active()
    }

    pub(super) fn clear_frames(&mut self) {
        for entry in &mut self.hovers {
            entry.anim.snap(entry.anim.target());
        }
        self.hovers.retain(|entry| entry.anim.target() > 0.0);
        self.pressed = None;
        self.press_level.snap(0.0);
        self.omnibox_focus.snap(self.omnibox_focus.target());
        self.reload_spin.clear();
        self.back_nav_pulse.clear();
        self.forward_nav_pulse.clear();
        self.star_pop.clear();
        self.star_color.snap(self.star_color.target());
        self.load_finish_progress
            .snap(self.load_finish_progress.target());
        self.load_bar_alpha
            .snap(if self.is_loading { 1.0 } else { 0.0 });
        self.private_tint.snap(self.private_tint.target());
    }

    /// Returns interpolated hover progress `[0.0, 1.0]` for `target`.
    pub(super) fn hover_t(
        &self,
        target: ChromeHover,
        raw_hovered: Option<ChromeHover>,
        now: Instant,
    ) -> f32 {
        if let Some(entry) = self.hovers.iter().find(|e| e.target == target) {
            entry.anim.value(now).clamp(0.0, 1.0)
        } else if raw_hovered == Some(target) {
            1.0
        } else {
            0.0
        }
    }

    /// Returns tactile press scale factor (`0.92..=1.0`) for `target`.
    pub(super) fn press_scale(&self, target: ChromeHover, now: Instant) -> f32 {
        if self.pressed == Some(target) {
            1.0 - 0.08 * self.press_level.value(now).clamp(0.0, 1.0)
        } else {
            1.0
        }
    }

    /// Returns extra press background intensity `[0.0, 1.0]` for `target`.
    pub(super) fn press_t(&self, target: ChromeHover, now: Instant) -> f32 {
        if self.pressed == Some(target) {
            self.press_level.value(now).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// Returns interpolated omnibox focus intensity `[0.0, 1.0]`.
    ///
    /// Falls back cleanly to `raw_focused` when no focus transition is active so direct
    /// state mutations in headless unit tests remain exact.
    pub(super) fn omnibox_focus_t(&self, raw_focused: bool, now: Instant) -> f32 {
        if self.omnibox_focus.is_active() {
            self.omnibox_focus.value(now).clamp(0.0, 1.0)
        } else if raw_focused {
            1.0
        } else {
            0.0
        }
    }

    /// Returns clockwise reload icon rotation in degrees (`0.0..360.0`).
    pub(super) fn reload_angle_deg(&self, now: Instant) -> f32 {
        self.reload_spin.sample(now).map_or(0.0, |t| t * 360.0)
    }

    /// Returns navigation pulse intensity `[0.0, 1.0]` for Back (`forward == false`) or Forward.
    pub(super) fn nav_pulse_t(&self, forward: bool, now: Instant) -> f32 {
        let anim = if forward {
            &self.forward_nav_pulse
        } else {
            &self.back_nav_pulse
        };
        anim.raw_progress(now).map_or(0.0, |p| {
            ((p * std::f32::consts::PI).sin() * (1.0 - 0.35 * p)).clamp(0.0, 1.0)
        })
    }

    /// Returns `(scale, color_t)` for the bookmark star icon.
    pub(super) fn star_visual(&self, raw_bookmarked: bool, now: Instant) -> (f32, f32) {
        let scale = self.star_pop.raw_progress(now).map_or(1.0, |p| {
            // Crisp spring pop: slight dip -> overshoot to 1.22 -> settle at 1.0.
            let s = (p * std::f32::consts::PI).sin();
            1.0 + 0.22 * s * (1.0 - 0.35 * p)
        });
        let color_t = if self.star_color.is_active() {
            self.star_color.value(now).clamp(0.0, 1.0)
        } else if raw_bookmarked {
            1.0
        } else {
            0.0
        };
        (scale, color_t)
    }

    /// Returns private/incognito accent tint intensity `[0.0, 1.0]`.
    pub(super) fn private_tint_t(&self, raw_private: bool, now: Instant) -> f32 {
        if self.private_tint.is_active() {
            self.private_tint.value(now).clamp(0.0, 1.0)
        } else if raw_private {
            1.0
        } else {
            0.0
        }
    }

    /// Returns loading progress bar and spinner state when visible or actively loading.
    pub(super) fn load_bar(&self, now: Instant) -> Option<LoadBarVisual> {
        let alpha_t = self.load_bar_alpha.value(now).clamp(0.0, 1.0);
        if !self.is_loading && alpha_t <= 0.005 {
            return None;
        }
        let fraction = if self.is_loading {
            self.active_loading_fraction(now)
        } else {
            self.load_finish_progress.value(now).clamp(0.0, 1.0)
        };
        let spinner_deg = if self.is_loading {
            let elapsed = self
                .load_started
                .map_or(0.0, |s| now.saturating_duration_since(s).as_secs_f32());
            Some((elapsed * 390.0) % 360.0)
        } else {
            None
        };
        Some(LoadBarVisual {
            fraction,
            alpha: lerp_u8(0, 235, alpha_t),
            spinner_deg,
        })
    }

    fn active_loading_fraction(&self, now: Instant) -> f32 {
        let Some(started) = self.load_started else {
            return 0.0;
        };
        let secs = now.saturating_duration_since(started).as_secs_f32();
        // Smooth asymptotic progress: launches promptly to ~18%, decelerates cleanly toward 88%.
        (0.12 + 0.76 * (1.0 - (-secs * 1.15).exp())).clamp(0.08, 0.88)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn hover_press_focus_star_and_loading_settle_cleanly() {
        let t0 = Instant::now();
        let mut cm = ChromeMotion::new(true);

        cm.set_hovered(Some(ChromeHover::ReloadButton), t0);
        cm.press(ChromeHover::ReloadButton, t0);
        cm.trigger_reload_spin(t0);
        cm.set_omnibox_focused(true, t0);
        cm.sync_model_state(false, true, false, t0);
        cm.sync_model_state(true, true, true, t0 + Duration::from_millis(16));
        assert!(cm.has_frames());

        let t1 = t0 + Duration::from_millis(50);
        assert!(cm.press_scale(ChromeHover::ReloadButton, t1) < 1.0);
        assert!(cm.reload_angle_deg(t1) > 0.0);
        assert!(cm.omnibox_focus_t(true, t1) > 0.0);
        assert!(cm.load_bar(t1).is_some());

        cm.release_press(t1);
        cm.set_hovered(None, t1);
        cm.sync_model_state(true, false, true, t1);

        let settled = t1 + Duration::from_secs(1);
        cm.advance(settled);
        assert!(!cm.has_frames());
        assert!(cm.load_bar(settled).is_none());
        assert!((cm.omnibox_focus_t(true, settled) - 1.0).abs() < 1e-4);
        assert!((cm.private_tint_t(true, settled) - 1.0).abs() < 1e-4);
    }
}
