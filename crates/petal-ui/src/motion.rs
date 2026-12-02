//! Centralized motion design system for Petal Browser's CPU-rendered native chrome.
//!
//! Provides unified timing tiers, easing curves, color/scalar interpolation, interruptible
//! retargetable scalar animations, and popup enter/exit lifecycles with automatic reduced-motion
//! support (`SPI_GETCLIENTAREAANIMATION` on Windows).
//!
//! Strictly `#![forbid(unsafe_code)]` with zero heap allocations on frame ticks.

#![forbid(unsafe_code)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap
)]

use std::time::{Duration, Instant};

use crate::theme::RgbHex;

/// Unified motion duration tokens shared across all Petal chrome surfaces.
pub mod durations {
    use std::time::Duration;

    /// `110 ms` — Tactile press recoil, micro-highlights, active indicator glide.
    pub const INSTANT: Duration = Duration::from_millis(110);
    /// `150 ms` — Hover fills, omnibox focus ring, tab redistribution, popover exits.
    pub const FAST: Duration = Duration::from_millis(150);
    /// `210 ms` — Tab open/close, bookmark star pop, popover entrances.
    pub const NORMAL: Duration = Duration::from_millis(210);
    /// `280 ms` — Mode/theme tints (e.g. Private mode accent), subtle surface reveals.
    pub const SLOW: Duration = Duration::from_millis(280);
    /// `460 ms` — One-shot reload icon rotation impulse.
    pub const SPIN: Duration = Duration::from_millis(460);
    /// `8 ms` — 120 Hz frame-pacing interval while animations are actively in flight.
    /// Disarmed immediately once all animations settle (0% idle CPU).
    pub const FRAME_INTERVAL_MS: u32 = 8;
}

/// Centralized easing curves matching Petal's web and native motion language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EaseCurve {
    /// Crisp exponential deceleration (`--ease-out-expo`). Ideal for entrances & focus rings.
    OutExpo,
    /// Subtle snappy spring with gentle overshoot (`--ease-spring-snappy`).
    /// Ideal for bookmark star pop, button release, and tactile accents.
    SpringSnappy,
    /// Fast-out, slow-in cubic (`--ease-standard`). Ideal for FLIP slides, hovers, and glides.
    Standard,
    /// Swift acceleration out (`--ease-exit`). Ideal for closing tabs and exiting popovers.
    Exit,
    /// Linear progress (used for continuous loading spinners).
    Linear,
}

impl EaseCurve {
    /// Evaluates this curve at normalized time `t` in `[0.0, 1.0]`.
    #[inline]
    pub fn sample(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.0 {
            return 0.0;
        }
        if t >= 1.0 {
            return 1.0;
        }
        match self {
            Self::OutExpo => {
                // Normalized 1 - 2^(-10t) so sample(1.0) == 1.0 smoothly.
                const NORM: f32 = 1.0 / (1.0 - 0.000_976_562_5);
                ((1.0 - (-10.0 * t).exp2()) * NORM).clamp(0.0, 1.0)
            }
            Self::SpringSnappy => {
                // Underdamped critically-tuned back-out curve (~4% gentle overshoot).
                const C1: f32 = 1.35;
                const C3: f32 = C1 + 1.0;
                let u = t - 1.0;
                1.0 + C3 * u * u * u + C1 * u * u
            }
            Self::Standard => {
                // Cubic ease-out matching modern native browser chrome feel.
                let inv = 1.0 - t;
                1.0 - inv * inv * inv
            }
            Self::Exit => t * t,
            Self::Linear => t,
        }
    }
}

/// Linearly interpolates between `a` and `b` using progress `t`.
#[inline]
pub fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Linearly interpolates between two `u8` values with rounding.
#[inline]
pub fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    let t = t.clamp(0.0, 1.0);
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t)
        .round()
        .clamp(0.0, 255.0) as u8
}

/// Linearly interpolates between two packed `0xRRGGBB` colors.
#[inline]
pub fn lerp_rgb(from: RgbHex, to: RgbHex, t: f32) -> RgbHex {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 {
        return from;
    }
    if t >= 1.0 {
        return to;
    }
    let fr = ((from >> 16) & 0xFF) as u8;
    let fg = ((from >> 8) & 0xFF) as u8;
    let fb = (from & 0xFF) as u8;
    let tr = ((to >> 16) & 0xFF) as u8;
    let tg = ((to >> 8) & 0xFF) as u8;
    let tb = (to & 0xFF) as u8;
    let r = u32::from(lerp_u8(fr, tr, t));
    let g = u32::from(lerp_u8(fg, tg, t));
    let b = u32::from(lerp_u8(fb, tb, t));
    (r << 16) | (g << 8) | b
}

/// Computes normalized progress `[0.0, 1.0]` for an elapsed interval.
#[inline]
pub fn progress(started: Instant, now: Instant, duration: Duration) -> f32 {
    if duration.is_zero() {
        return 1.0;
    }
    (now.saturating_duration_since(started).as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0)
}

/// Interruptible, retargetable scalar animation primitive.
///
/// Retargeting mid-flight starts smoothly from the exact current interpolated value,
/// guaranteeing zero snapping, zero flickering, and deterministic completion.
#[derive(Debug, Clone, Copy)]
pub struct AnimatedFloat {
    from: f32,
    target: f32,
    started: Option<Instant>,
    duration: Duration,
    curve: EaseCurve,
}

impl AnimatedFloat {
    /// Creates a settled animation initialized at `value`.
    #[inline]
    pub const fn new(value: f32) -> Self {
        Self {
            from: value,
            target: value,
            started: None,
            duration: durations::FAST,
            curve: EaseCurve::Standard,
        }
    }

    /// Snaps immediately to `value` and clears any active transition.
    #[inline]
    pub fn snap(&mut self, value: f32) {
        self.from = value;
        self.target = value;
        self.started = None;
    }

    /// Retargets smoothly toward `target` starting from the current sampled value at `now`.
    ///
    /// When `enabled` is `false` (reduced motion), snaps immediately to `target`.
    pub fn animate_to(
        &mut self,
        target: f32,
        now: Instant,
        duration: Duration,
        curve: EaseCurve,
        enabled: bool,
    ) {
        if !enabled || duration.is_zero() {
            self.snap(target);
            return;
        }
        if (self.target - target).abs() < 1e-4 {
            return;
        }
        let current = self.value(now);
        if (current - target).abs() < 1e-4 {
            self.snap(target);
            return;
        }
        self.from = current;
        self.target = target;
        self.started = Some(now);
        self.duration = duration;
        self.curve = curve;
    }

    /// Returns the interpolated value at `now`.
    #[inline]
    pub fn value(&self, now: Instant) -> f32 {
        let Some(started) = self.started else {
            return self.target;
        };
        let p = progress(started, now, self.duration);
        if p >= 1.0 {
            return self.target;
        }
        lerp_f32(self.from, self.target, self.curve.sample(p))
    }

    /// Returns the target value.
    #[inline]
    pub const fn target(&self) -> f32 {
        self.target
    }

    /// Returns `true` while the animation is actively interpolating.
    #[inline]
    pub const fn is_active(&self) -> bool {
        self.started.is_some()
    }

    /// Advances completion bookkeeping at `now`. Returns `true` if still active.
    pub fn advance(&mut self, now: Instant) -> bool {
        if let Some(started) = self.started
            && progress(started, now, self.duration) >= 1.0
        {
            self.from = self.target;
            self.started = None;
        }
        self.started.is_some()
    }
}

/// One-shot triggered pulse animation (e.g., reload icon spin or bookmark star spring pop).
#[derive(Debug, Clone, Copy, Default)]
pub struct PulseAnim {
    started: Option<Instant>,
    duration: Duration,
    curve: Option<EaseCurve>,
}

impl PulseAnim {
    /// Creates an idle pulse animation.
    #[inline]
    pub const fn new() -> Self {
        Self {
            started: None,
            duration: Duration::ZERO,
            curve: None,
        }
    }

    /// Triggers (or restarts cleanly) the pulse at `now`.
    pub fn trigger(&mut self, now: Instant, duration: Duration, curve: EaseCurve, enabled: bool) {
        if !enabled || duration.is_zero() {
            self.started = None;
            return;
        }
        self.started = Some(now);
        self.duration = duration;
        self.curve = Some(curve);
    }

    /// Cancels any running pulse immediately.
    pub fn clear(&mut self) {
        self.started = None;
    }

    /// Returns the eased progress in `[0.0, 1.0]` while active, or `None` when idle/finished.
    #[inline]
    pub fn sample(&self, now: Instant) -> Option<f32> {
        let started = self.started?;
        let p = progress(started, now, self.duration);
        if p >= 1.0 {
            return None;
        }
        Some(self.curve.unwrap_or(EaseCurve::Standard).sample(p))
    }

    /// Returns raw normalized time `[0.0, 1.0]` while active, or `None` when idle/finished.
    #[inline]
    pub fn raw_progress(&self, now: Instant) -> Option<f32> {
        let started = self.started?;
        let p = progress(started, now, self.duration);
        (p < 1.0).then_some(p)
    }

    /// Returns `true` while the pulse is active.
    #[inline]
    pub const fn is_active(&self) -> bool {
        self.started.is_some()
    }

    /// Retires the pulse once its duration has elapsed.
    pub fn advance(&mut self, now: Instant) -> bool {
        if let Some(started) = self.started
            && progress(started, now, self.duration) >= 1.0
        {
            self.started = None;
        }
        self.started.is_some()
    }
}

/// Lifecycle phase of an animated floating popup/popover window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupPhase {
    /// Completely hidden (`SW_HIDE`).
    Hidden,
    /// Entering (fading in + subtle slide toward anchor).
    Entering,
    /// Fully visible and settled.
    Visible,
    /// Exiting (fading out + subtle retreat before `SW_HIDE`).
    Exiting,
}

/// Computed per-frame visual state for a floating popup window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PopupFrame {
    /// Layered window opacity (`0..=255`).
    pub alpha: u8,
    /// Vertical pixel offset relative to resting anchor position.
    pub y_offset_px: i32,
    /// Current lifecycle phase.
    pub phase: PopupPhase,
}

/// Interruptible enter/exit state machine for Win32 layered popovers.
///
/// Guarantees smooth entrance AND smooth exit before hiding, and seamlessly
/// reverses mid-flight if reopened during an exit or dismissed during an entrance.
#[derive(Debug, Clone, Copy)]
pub struct PopupTransition {
    phase: PopupPhase,
    progress: AnimatedFloat,
    slide_px: i32,
}

impl PopupTransition {
    /// Creates a hidden popup transition with a vertical slide distance of `slide_px`
    /// (e.g., `-6` slides downward from 6 px above its resting anchor).
    pub const fn new(slide_px: i32) -> Self {
        Self {
            phase: PopupPhase::Hidden,
            progress: AnimatedFloat::new(0.0),
            slide_px,
        }
    }

    /// Begins or continues showing the popup. Reverses smoothly if currently exiting.
    pub fn show(&mut self, now: Instant, enabled: bool) {
        if !enabled {
            self.phase = PopupPhase::Visible;
            self.progress.snap(1.0);
            return;
        }
        if matches!(self.phase, PopupPhase::Visible | PopupPhase::Entering) {
            return;
        }
        self.phase = PopupPhase::Entering;
        self.progress
            .animate_to(1.0, now, durations::NORMAL, EaseCurve::OutExpo, true);
    }

    /// Begins hiding the popup with a swift exit animation.
    ///
    /// Returns `true` if the window should be hidden immediately (e.g., reduced motion or already hidden).
    pub fn hide(&mut self, now: Instant, enabled: bool) -> bool {
        if self.phase == PopupPhase::Hidden {
            return true;
        }
        if !enabled {
            self.phase = PopupPhase::Hidden;
            self.progress.snap(0.0);
            return true;
        }
        if self.phase == PopupPhase::Exiting {
            return false;
        }
        self.phase = PopupPhase::Exiting;
        self.progress
            .animate_to(0.0, now, durations::FAST, EaseCurve::Exit, true);
        false
    }

    /// Immediately resets to the hidden state without running an exit animation.
    pub fn hide_immediate(&mut self) {
        self.phase = PopupPhase::Hidden;
        self.progress.snap(0.0);
    }

    /// Advances the state machine at `now`.
    ///
    /// Returns `true` on the exact tick when an exit animation completes and the host
    /// should call `ShowWindow(hwnd, SW_HIDE)`.
    pub fn advance(&mut self, now: Instant) -> bool {
        let active = self.progress.advance(now);
        if !active {
            match self.phase {
                PopupPhase::Entering => self.phase = PopupPhase::Visible,
                PopupPhase::Exiting => {
                    self.phase = PopupPhase::Hidden;
                    return true;
                }
                PopupPhase::Hidden | PopupPhase::Visible => {}
            }
        }
        false
    }

    /// Samples the current layered alpha and vertical offset at `now`.
    pub fn sample(&self, now: Instant) -> PopupFrame {
        let p = self.progress.value(now).clamp(0.0, 1.0);
        let alpha = (p * 255.0).round().clamp(0.0, 255.0) as u8;
        let y_offset_px = ((1.0 - p) * (self.slide_px as f32)).round() as i32;
        PopupFrame {
            alpha,
            y_offset_px,
            phase: self.phase,
        }
    }

    /// Returns `true` while an enter or exit animation requires frame ticks.
    #[inline]
    pub const fn is_animating(&self) -> bool {
        matches!(self.phase, PopupPhase::Entering | PopupPhase::Exiting)
    }

    /// Returns `true` when the popup is logically open (entering or visible, not exiting/hidden).
    #[inline]
    pub const fn is_logically_open(&self) -> bool {
        matches!(self.phase, PopupPhase::Entering | PopupPhase::Visible)
    }

    /// Returns `true` when the Win32 window should remain shown on screen.
    #[inline]
    pub const fn is_window_shown(&self) -> bool {
        !matches!(self.phase, PopupPhase::Hidden)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing_curves_hit_exact_endpoints() {
        for curve in [
            EaseCurve::OutExpo,
            EaseCurve::SpringSnappy,
            EaseCurve::Standard,
            EaseCurve::Exit,
            EaseCurve::Linear,
        ] {
            assert!((curve.sample(0.0) - 0.0).abs() < 1e-5);
            assert!((curve.sample(1.0) - 1.0).abs() < 1e-5);
        }
        assert!(EaseCurve::SpringSnappy.sample(0.65) > 1.0);
        assert!(EaseCurve::OutExpo.sample(0.5) > 0.9);
        assert!(EaseCurve::Exit.sample(0.5) < 0.3);
    }

    #[test]
    fn animated_float_retargets_mid_flight_without_jump() {
        let t0 = Instant::now();
        let mut anim = AnimatedFloat::new(0.0);
        anim.animate_to(100.0, t0, durations::FAST, EaseCurve::Standard, true);
        let mid = t0 + Duration::from_millis(50);
        let mid_val = anim.value(mid);
        assert!(mid_val > 10.0 && mid_val < 95.0);

        // Retarget back to 0 mid-flight — must start exactly from `mid_val`.
        anim.animate_to(0.0, mid, durations::FAST, EaseCurve::Standard, true);
        assert!((anim.value(mid) - mid_val).abs() < 1e-3);
        let end = mid + durations::FAST;
        assert!(!anim.advance(end));
        assert!((anim.value(end) - 0.0).abs() < 1e-5);
    }

    #[test]
    fn popup_transition_handles_enter_exit_and_reopen_interruption() {
        let t0 = Instant::now();
        let mut pop = PopupTransition::new(-6);
        assert!(!pop.is_window_shown());

        pop.show(t0, true);
        assert!(pop.is_animating());
        assert!(pop.is_logically_open());
        assert_eq!(pop.sample(t0).alpha, 0);
        assert_eq!(pop.sample(t0).y_offset_px, -6);

        let settled = t0 + durations::NORMAL;
        assert!(!pop.advance(settled));
        assert!(!pop.is_animating());
        assert_eq!(pop.sample(settled).alpha, 255);
        assert_eq!(pop.sample(settled).y_offset_px, 0);

        // Start exit, then interrupt mid-exit with show() -> no jump to 0!
        assert!(!pop.hide(settled, true));
        assert!(pop.is_animating());
        assert!(!pop.is_logically_open());
        let mid_exit = settled + Duration::from_millis(60);
        let mid_alpha = pop.sample(mid_exit).alpha;
        assert!(mid_alpha > 20 && mid_alpha < 245);

        pop.show(mid_exit, true);
        assert!(pop.is_logically_open());
        assert_eq!(pop.sample(mid_exit).alpha, mid_alpha);

        // Now complete an exit cleanly.
        let t_hide = mid_exit + durations::NORMAL;
        pop.advance(t_hide);
        assert!(!pop.hide(t_hide, true));
        assert!(pop.advance(t_hide + durations::FAST));
        assert!(!pop.is_window_shown());
    }

    #[test]
    fn reduced_motion_snaps_immediately() {
        let t0 = Instant::now();
        let mut anim = AnimatedFloat::new(0.0);
        anim.animate_to(1.0, t0, durations::NORMAL, EaseCurve::OutExpo, false);
        assert!(!anim.is_active());
        assert!((anim.value(t0) - 1.0).abs() < 1e-5);

        let mut pop = PopupTransition::new(-6);
        pop.show(t0, false);
        assert!(!pop.is_animating());
        assert_eq!(pop.sample(t0).alpha, 255);
        assert!(pop.hide(t0, false));
        assert!(!pop.is_window_shown());
    }
}
