//! Paint-time loading wave and favicon handoff for visible tab slots.

use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use petal_core::TabId;

use crate::canvas::PixelCanvas;
use crate::icons::{FlowerPose, PetalLobe, draw_petal_favicon_pose};
use crate::model::{FAVICON_RGBA_BYTES, TabStripItem};
use crate::motion::{AnimatedFloat, EaseCurve, durations, lerp_f32, lerp_u8};
use crate::tab_strip::TabStripLayout;

const WAVE_PERIOD: Duration = Duration::from_millis(1100);
const ORBIT_PERIOD: Duration = Duration::from_millis(3200);
const REDUCED_PULSE_PERIOD: Duration = Duration::from_millis(1800);
const HANDOFF: Duration = Duration::from_millis(180);

type Favicon = [u8; FAVICON_RGBA_BYTES];

pub(super) struct TabFaviconMotion {
    entries: Vec<IconMotion>,
}

struct IconMotion {
    id: TabId,
    started: Instant,
    stopped: Option<Instant>,
    cardinal_turn: u8,
    wave: AnimatedFloat,
    site: AnimatedFloat,
    outgoing: Option<OutgoingFavicon>,
}

struct OutgoingFavicon {
    pixels: Box<Favicon>,
    alpha: AnimatedFloat,
}

impl TabFaviconMotion {
    pub(super) const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub(super) fn sync(
        &mut self,
        layout: &TabStripLayout,
        previous: &[TabStripItem],
        tabs: &[TabStripItem],
        now: Instant,
    ) {
        self.advance(now);
        self.entries.retain(|entry| {
            layout
                .visible_tabs
                .iter()
                .any(|slot| slot.tab_id == entry.id)
        });
        for slot in &layout.visible_tabs {
            let Some(tab) = tabs.get(slot.tab_index) else {
                continue;
            };
            let old = previous
                .get(slot.tab_index)
                .filter(|old| old.id == tab.id)
                .or_else(|| previous.iter().find(|old| old.id == tab.id));
            if let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == tab.id) {
                entry.sync(tab, old, now);
                continue;
            }
            let resolved = tab.favicon_rgba_16x16.is_some()
                && old.is_some_and(|old| old.favicon_rgba_16x16.is_none());
            if tab.is_loading || resolved {
                let mut entry = IconMotion {
                    id: tab.id,
                    started: now,
                    stopped: Some(now),
                    cardinal_turn: 0,
                    wave: AnimatedFloat::new(0.0),
                    site: AnimatedFloat::new(
                        if tab.is_loading
                            && old.is_some_and(|old| {
                                !old.is_loading && old.favicon_rgba_16x16.is_some()
                            })
                        {
                            1.0
                        } else {
                            0.0
                        },
                    ),
                    outgoing: None,
                };
                entry.sync(tab, old, now);
                self.entries.push(entry);
            }
        }
    }

    pub(super) fn advance(&mut self, now: Instant) {
        self.entries.retain_mut(|entry| {
            entry.wave.advance(now);
            entry.site.advance(now);
            if let Some(outgoing) = &mut entry.outgoing
                && !outgoing.alpha.advance(now)
            {
                entry.outgoing = None;
            }
            entry.stopped.is_none()
                || entry.wave.is_active()
                || entry.site.is_active()
                || entry.outgoing.is_some()
        });
    }

    pub(super) fn has_frames(&self) -> bool {
        !self.entries.is_empty()
    }

    pub(super) fn is_transitioning(&self, id: TabId) -> bool {
        self.entries.iter().any(|entry| entry.id == id)
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    #[allow(clippy::too_many_arguments, clippy::cast_precision_loss)]
    pub(super) fn paint(
        &self,
        canvas: &mut PixelCanvas<'_>,
        tab: &TabStripItem,
        (x, y): (i32, i32),
        hover: FlowerPose,
        motion: bool,
        now: Instant,
    ) {
        let Some(entry) = self.entries.iter().find(|entry| entry.id == tab.id) else {
            if let Some(favicon) = &tab.favicon_rgba_16x16
                && !tab.is_loading
            {
                canvas.blit_rgba_16x16(x, y, favicon);
            } else {
                draw_petal_favicon_pose(
                    canvas,
                    (x + 8) as f32,
                    (y + 8) as f32,
                    tab.is_active,
                    hover,
                    1.0,
                );
            }
            return;
        };
        let (pose, site, outgoing) = entry.frame(hover, motion, now);
        let flower_alpha = 1.0 - (site + outgoing).min(1.0);
        if flower_alpha > 0.0 {
            draw_petal_favicon_pose(
                canvas,
                (x + 8) as f32,
                (y + 8) as f32,
                tab.is_active,
                pose,
                flower_alpha,
            );
        }
        if let Some(icon) = &entry.outgoing {
            canvas.blit_rgba_16x16_opacity(x, y, &icon.pixels, lerp_u8(0, 255, outgoing));
        }
        if let Some(icon) = &tab.favicon_rgba_16x16 {
            canvas.blit_rgba_16x16_opacity(x, y, icon, lerp_u8(0, 255, site));
        }
    }
}

impl IconMotion {
    fn sync(&mut self, tab: &TabStripItem, old: Option<&TabStripItem>, now: Instant) {
        if tab.is_loading {
            if let Some(stopped) = self.stopped.take() {
                // Resume an interrupted handoff at the phase that was visible when it stopped.
                self.started += now.saturating_duration_since(stopped);
                let alpha = self.site.value(now);
                if alpha > 0.0
                    && let Some(pixels) = old.and_then(|old| old.favicon_rgba_16x16.clone())
                {
                    let mut fade = AnimatedFloat::new(alpha);
                    fade.animate_to(0.0, now, durations::INSTANT, EaseCurve::Standard, true);
                    self.outgoing = Some(OutgoingFavicon {
                        pixels,
                        alpha: fade,
                    });
                }
                self.site.snap(0.0);
                self.wave
                    .animate_to(1.0, now, durations::INSTANT, EaseCurve::Standard, true);
            }
            return;
        }

        if self.stopped.is_none() {
            let elapsed = now.saturating_duration_since(self.started);
            if self.wave.value(now) >= 1.0 {
                self.cardinal_turn = nearest_cardinal(orbit(elapsed));
            }
            self.stopped = Some(now);
            self.wave
                .animate_to(0.0, now, HANDOFF, EaseCurve::Standard, true);
        }
        if tab.favicon_rgba_16x16.is_some() {
            self.site
                .animate_to(1.0, now, HANDOFF, EaseCurve::Standard, true);
        } else {
            self.site.snap(0.0);
        }
    }

    fn frame(&self, hover: FlowerPose, motion: bool, now: Instant) -> (FlowerPose, f32, f32) {
        let elapsed = self
            .stopped
            .unwrap_or(now)
            .saturating_duration_since(self.started);
        let weight = self.wave.value(now);
        let pose = if weight > 0.0 {
            // Once fully loaded, changing the cardinal reference only relabels the four lobes.
            let turn = if weight >= 1.0 {
                nearest_cardinal(orbit(elapsed))
            } else {
                self.cardinal_turn
            };
            let loading = loading_pose(elapsed, turn, motion);
            if weight >= 1.0 {
                loading
            } else {
                hover.mix(loading, weight)
            }
        } else {
            hover
        };
        let outgoing = self
            .outgoing
            .as_ref()
            .map_or(0.0, |icon| icon.alpha.value(now));
        (pose, self.site.value(now), outgoing)
    }
}

#[allow(clippy::cast_precision_loss)]
fn cycle(elapsed: Duration, period: Duration) -> f32 {
    let period = period.as_micros();
    (elapsed.as_micros() % period) as f32 / period as f32
}

fn orbit(elapsed: Duration) -> f32 {
    cycle(elapsed, ORBIT_PERIOD) * 360.0
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn nearest_cardinal(angle: f32) -> u8 {
    (angle / 90.0).round() as u8 % 4
}

fn pulse(cosine: f32) -> f32 {
    (1.0 + cosine) * 0.5
}

fn loading_pose(elapsed: Duration, turn: u8, motion: bool) -> FlowerPose {
    if !motion {
        let glow = pulse((TAU * cycle(elapsed, REDUCED_PULSE_PERIOD)).cos());
        let mut pose = FlowerPose::blossom(0.0, 0.35 * glow);
        for petal in &mut pose.petals {
            petal.alpha = lerp_u8(petal.alpha - 20, petal.alpha + 5, glow);
        }
        pose.core_alpha = lerp_u8(234, 255, glow);
        return pose;
    }
    let (sin, cos) = (TAU * cycle(elapsed, WAVE_PERIOD)).sin_cos();
    let phases = [cos, sin, -cos, -sin];
    let core = pulse(cos);
    let rotation = (orbit(elapsed) - f32::from(turn) * 90.0 + 180.0).rem_euclid(360.0) - 180.0;
    FlowerPose {
        petals: [0_u8, 1, 2, 3].map(|i| {
            let original = usize::from((i + 4 - turn) % 4);
            let wave = pulse(phases[original]).powi(2);
            PetalLobe {
                offset: 1.35 * wave,
                scale: lerp_f32(1.0, 1.10, wave),
                alpha: lerp_u8(115, 255, wave),
                lift: wave,
            }
        }),
        rotation,
        core_scale: lerp_f32(0.96, 1.05, core),
        core_alpha: lerp_u8(220, 255, core),
        core_lift: core,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loading_wave_peaks_clockwise_and_reduced_pulse_keeps_the_resting_geometry() {
        for i in 0_u8..4 {
            let elapsed = WAVE_PERIOD * u32::from(i) / 4;
            let pose = loading_pose(elapsed, 0, true);
            let lobe = pose.petals[usize::from(i)];
            assert_eq!(lobe.alpha, 255);
            assert!((lobe.offset - 1.35).abs() < f32::EPSILON);
            assert!(
                pose.petals
                    .iter()
                    .enumerate()
                    .all(|(j, other)| { j == usize::from(i) || other.alpha < lobe.alpha })
            );
        }
        assert!((orbit(ORBIT_PERIOD / 4) - 90.0).abs() < f32::EPSILON);
        assert!(orbit(ORBIT_PERIOD).abs() < f32::EPSILON);

        let bright = loading_pose(Duration::ZERO, 0, false);
        let dim = loading_pose(REDUCED_PULSE_PERIOD / 2, 0, false);
        assert!(bright.core_alpha > dim.core_alpha);
        assert!(bright.rotation.abs() < f32::EPSILON);
        assert!((bright.core_scale - 1.0).abs() < f32::EPSILON);
        for petal in bright.petals {
            assert!(petal.offset.abs() < f32::EPSILON);
            assert!((petal.scale - 1.0).abs() < f32::EPSILON);
        }
    }
}
