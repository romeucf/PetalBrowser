//! Thin-stroke CPU vector iconography for Petal Browser chrome.
//!
//! Replaces all legacy ASCII placeholders (`<`, `>`, `"R"`, `+`, `×`) with anti-aliased
//! vector primitives rendered directly onto [`PixelCanvas`].

#![forbid(unsafe_code)]
#![allow(clippy::cast_precision_loss)]

use crate::canvas::PixelCanvas;
use crate::theme::{RgbHex, colors};

/// Draws the monochrome/branded Petal emblem (`16x16` bounding box) centered at `(cx, cy)`.
pub fn draw_petal_favicon(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, accent: bool) {
    let ring = if accent {
        colors::ACCENT_INDIGO
    } else {
        colors::TEXT_SECONDARY
    };
    let core = if accent {
        colors::TEXT_PRIMARY
    } else {
        colors::TEXT_SECONDARY
    };
    // Four delicate petal lobes around a luminous center dot.
    canvas.fill_circle(cx, cy - 3.6, 2.1, ring, 210);
    canvas.fill_circle(cx + 3.6, cy, 2.1, ring, 190);
    canvas.fill_circle(cx, cy + 3.6, 2.1, ring, 210);
    canvas.fill_circle(cx - 3.6, cy, 2.1, ring, 190);
    canvas.fill_circle(cx, cy, 2.0, core, 255);
}

/// Draws a thin-stroke left chevron (`<`) for the Back button.
pub fn draw_chevron_left(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.draw_line_aa(cx + 2.5, cy - 5.0, cx - 2.5, cy, 1.4, color, 255);
    canvas.draw_line_aa(cx - 2.5, cy, cx + 2.5, cy + 5.0, 1.4, color, 255);
}

/// Draws a thin-stroke right chevron (`>`) for the Forward button.
pub fn draw_chevron_right(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.draw_line_aa(cx - 2.5, cy - 5.0, cx + 2.5, cy, 1.4, color, 255);
    canvas.draw_line_aa(cx + 2.5, cy, cx - 2.5, cy + 5.0, 1.4, color, 255);
}

/// Draws a compact downward chevron (`⌄`) for the tab-list button.
pub fn draw_chevron_down(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.draw_line_aa(cx - 4.0, cy - 1.5, cx, cy + 2.5, 1.35, color, 255);
    canvas.draw_line_aa(cx, cy + 2.5, cx + 4.0, cy - 1.5, 1.35, color, 255);
}

/// Draws a circular Reload (`↻`) icon with a crisp arrowhead.
pub fn draw_reload(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.draw_arc_aa(cx, cy, 5.2, -35.0, 265.0, 1.35, color);
    let ax = cx + 5.2 * (-35.0_f32).to_radians().cos();
    let ay = cy + 5.2 * (-35.0_f32).to_radians().sin();
    canvas.draw_line_aa(ax, ay, ax - 3.6, ay - 0.5, 1.3, color, 255);
    canvas.draw_line_aa(ax, ay, ax + 0.3, ay - 3.6, 1.3, color, 255);
}

/// Draws a thin-stroke `×` / `✕` cross icon.
pub fn draw_close(
    canvas: &mut PixelCanvas<'_>,
    cx: f32,
    cy: f32,
    half_extent: f32,
    stroke: f32,
    color: RgbHex,
) {
    canvas.draw_line_aa(
        cx - half_extent,
        cy - half_extent,
        cx + half_extent,
        cy + half_extent,
        stroke,
        color,
        255,
    );
    canvas.draw_line_aa(
        cx + half_extent,
        cy - half_extent,
        cx - half_extent,
        cy + half_extent,
        stroke,
        color,
        255,
    );
}

/// Draws a thin-stroke `+` icon for the New Tab button.
pub fn draw_plus(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, half_extent: f32, color: RgbHex) {
    canvas.draw_line_aa(cx - half_extent, cy, cx + half_extent, cy, 1.3, color, 255);
    canvas.draw_line_aa(cx, cy - half_extent, cx, cy + half_extent, 1.3, color, 255);
}

/// Draws the window Minimize (`—`) stroke.
pub fn draw_minimize(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.draw_line_aa(cx - 5.0, cy + 0.5, cx + 5.0, cy + 0.5, 1.15, color, 255);
}

/// Draws the window Maximize (`□`) or Restore (`❐`) icon.
pub fn draw_maximize(
    canvas: &mut PixelCanvas<'_>,
    cx: f32,
    cy: f32,
    is_maximized: bool,
    color: RgbHex,
) {
    if is_maximized {
        canvas.stroke_rounded_rect(cx - 4.5, cy - 2.5, cx + 2.5, cy + 4.5, 1.0, 1.1, color, 255);
        canvas.draw_line_aa(cx - 2.0, cy - 4.5, cx + 4.5, cy - 4.5, 1.1, color, 255);
        canvas.draw_line_aa(cx + 4.5, cy - 4.5, cx + 4.5, cy + 2.0, 1.1, color, 255);
    } else {
        canvas.stroke_rounded_rect(
            cx - 4.5,
            cy - 4.5,
            cx + 4.5,
            cy + 4.5,
            1.2,
            1.15,
            color,
            255,
        );
    }
}

/// Draws a 5-point bookmark star outline (or filled accent star).
pub fn draw_star(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, filled: bool, color: RgbHex) {
    let outer = 5.8_f32;
    let inner = 2.4_f32;
    let mut pts = [(0.0_f32, 0.0_f32); 10];
    for (i, slot) in pts.iter_mut().enumerate() {
        let ang = (-90.0 + (i as f32) * 36.0).to_radians();
        let rad = if i % 2 == 0 { outer } else { inner };
        *slot = (cx + rad * ang.cos(), cy + rad * ang.sin());
    }
    for i in 0..10 {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[(i + 1) % 10];
        canvas.draw_line_aa(x0, y0, x1, y1, 1.2, color, 255);
    }
    if filled {
        canvas.fill_circle(cx, cy + 0.2, 2.2, color, 220);
    }
}

/// Draws a compact magnifying glass search icon for the omnibox inner-left slot.
pub fn draw_search(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.stroke_circle(cx - 1.2, cy - 1.2, 3.8, 1.25, color, 255);
    canvas.draw_line_aa(cx + 1.5, cy + 1.5, cx + 5.0, cy + 5.0, 1.35, color, 255);
}

/// Draws a compact padlock (`secure = true`) or globe (`secure = false`) icon.
pub fn draw_lock(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, secure: bool, color: RgbHex) {
    if secure {
        canvas.stroke_rounded_rect(cx - 4.0, cy - 0.5, cx + 4.0, cy + 5.5, 1.5, 1.2, color, 255);
        canvas.draw_arc_aa(cx, cy - 0.5, 2.6, 180.0, 360.0, 1.2, color);
    } else {
        canvas.stroke_circle(cx, cy, 4.8, 1.15, color, 255);
        canvas.draw_line_aa(cx - 4.5, cy, cx + 4.5, cy, 1.0, color, 220);
        canvas.draw_line_aa(cx, cy - 4.5, cx, cy + 4.5, 1.0, color, 220);
    }
}

/// Draws a compact Petal Shield icon for the omnibox inner-right slot.
pub fn draw_shield(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, active: bool, color: RgbHex) {
    let top_y = cy - 5.5;
    let mid_y = cy + 0.5;
    let bot_y = cy + 6.0;
    let half_w = 4.6;
    canvas.draw_line_aa(cx, top_y, cx + half_w, top_y + 1.8, 1.25, color, 255);
    canvas.draw_line_aa(
        cx + half_w,
        top_y + 1.8,
        cx + half_w - 0.6,
        mid_y,
        1.25,
        color,
        255,
    );
    canvas.draw_line_aa(cx + half_w - 0.6, mid_y, cx, bot_y, 1.25, color, 255);
    canvas.draw_line_aa(cx, bot_y, cx - half_w + 0.6, mid_y, 1.25, color, 255);
    canvas.draw_line_aa(
        cx - half_w + 0.6,
        mid_y,
        cx - half_w,
        top_y + 1.8,
        1.25,
        color,
        255,
    );
    canvas.draw_line_aa(cx - half_w, top_y + 1.8, cx, top_y, 1.25, color, 255);
    if active {
        canvas.fill_circle(cx, cy, 1.6, color, 240);
    }
}

/// Draws a minimalist extensions / plugin icon (`28x28` cluster).
pub fn draw_extensions(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.stroke_rounded_rect(cx - 4.5, cy - 3.5, cx + 3.5, cy + 4.5, 1.5, 1.2, color, 255);
    canvas.stroke_circle(cx - 0.5, cy - 4.5, 1.6, 1.1, color, 255);
    canvas.stroke_circle(cx + 4.5, cy + 0.5, 1.6, 1.1, color, 255);
}

/// Draws a minimalist downloads / tray-arrow icon (`28x28` cluster).
pub fn draw_downloads(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.draw_line_aa(cx, cy - 5.0, cx, cy + 2.2, 1.3, color, 255);
    canvas.draw_line_aa(cx - 3.2, cy - 0.8, cx, cy + 2.5, 1.3, color, 255);
    canvas.draw_line_aa(cx + 3.2, cy - 0.8, cx, cy + 2.5, 1.3, color, 255);
    canvas.draw_line_aa(cx - 4.8, cy + 5.0, cx + 4.8, cy + 5.0, 1.3, color, 255);
}

/// Draws a minimalist 3-line hamburger menu (`≡`) icon.
pub fn draw_hamburger(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.draw_line_aa(cx - 5.5, cy - 3.8, cx + 5.5, cy - 3.8, 1.3, color, 255);
    canvas.draw_line_aa(cx - 5.5, cy, cx + 5.5, cy, 1.3, color, 255);
    canvas.draw_line_aa(cx - 5.5, cy + 3.8, cx + 5.5, cy + 3.8, 1.3, color, 255);
}

/// Draws a `2x2` rounded grid / apps icon for the bookmarks bar.
pub fn draw_apps_grid(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    for (dx, dy) in [(-3.0_f32, -3.0_f32), (3.0, -3.0), (-3.0, 3.0), (3.0, 3.0)] {
        canvas.fill_rounded_rect(
            cx + dx - 1.8,
            cy + dy - 1.8,
            cx + dx + 1.8,
            cy + dy + 1.8,
            0.9,
            color,
            255,
        );
    }
}

/// Draws a compact speaker / muted audio badge for a tab slot.
pub fn draw_audio_badge(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, muted: bool) {
    let color = if muted {
        colors::AUDIO_MUTED
    } else {
        colors::AUDIO_PLAYING
    };
    canvas.fill_rounded_rect(cx - 3.5, cy - 1.8, cx - 1.0, cy + 1.8, 0.5, color, 255);
    canvas.draw_line_aa(cx - 1.0, cy - 1.8, cx + 1.8, cy - 3.6, 1.2, color, 255);
    canvas.draw_line_aa(cx + 1.8, cy - 3.6, cx + 1.8, cy + 3.6, 1.2, color, 255);
    canvas.draw_line_aa(cx + 1.8, cy + 3.6, cx - 1.0, cy + 1.8, 1.2, color, 255);
    if muted {
        canvas.draw_line_aa(cx - 3.5, cy + 3.5, cx + 4.0, cy - 3.5, 1.3, color, 255);
    } else {
        canvas.draw_arc_aa(cx + 2.0, cy, 2.8, -50.0, 50.0, 1.15, color);
    }
}
