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
    canvas.draw_line_aa(cx + 3.5, cy - 6.5, cx - 3.5, cy, 1.6, color, 255);
    canvas.draw_line_aa(cx - 3.5, cy, cx + 3.5, cy + 6.5, 1.6, color, 255);
}

/// Draws a thin-stroke right chevron (`>`) for the Forward button.
pub fn draw_chevron_right(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.draw_line_aa(cx - 3.5, cy - 6.5, cx + 3.5, cy, 1.6, color, 255);
    canvas.draw_line_aa(cx + 3.5, cy, cx - 3.5, cy + 6.5, 1.6, color, 255);
}

/// Draws a compact downward chevron (`⌄`) for the tab-list button.
pub fn draw_chevron_down(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.draw_line_aa(cx - 5.0, cy - 1.5, cx, cy + 3.0, 1.5, color, 255);
    canvas.draw_line_aa(cx, cy + 3.0, cx + 5.0, cy - 1.5, 1.5, color, 255);
}

/// Draws a circular Reload (`↻`) icon with a crisp arrowhead.
pub fn draw_reload(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    draw_reload_rotated(canvas, cx, cy, 0.0, 1.0, color);
}

/// Draws a circular Reload (`↻`) icon rotated clockwise by `angle_deg` and scaled by `scale`.
pub fn draw_reload_rotated(
    canvas: &mut PixelCanvas<'_>,
    cx: f32,
    cy: f32,
    angle_deg: f32,
    scale: f32,
    color: RgbHex,
) {
    let radius = 6.5 * scale;
    let start_angle = 25.0 + angle_deg;
    let tip_angle = 325.0_f32 + angle_deg;
    let stroke = 1.5 * scale.clamp(0.85, 1.15);
    canvas.draw_arc_aa(cx, cy, radius, start_angle, tip_angle, stroke, color);
    let tip_rad = tip_angle.to_radians();
    let (sin_a, cos_a) = tip_rad.sin_cos();
    let tip_x = cx + radius * cos_a;
    let tip_y = cy + radius * sin_a;
    // Rotate the two 4 px arrowhead wings together with `angle_deg`.
    let rot_rad = angle_deg.to_radians();
    let (sr, cr) = rot_rad.sin_cos();
    let wing = 4.0 * scale;
    let (w1x, w1y) = (-wing * cr, -wing * sr);
    let (w2x, w2y) = (wing * sr, -wing * cr);
    canvas.draw_line_aa(tip_x + w1x, tip_y + w1y, tip_x, tip_y, stroke, color, 255);
    canvas.draw_line_aa(tip_x + w2x, tip_y + w2y, tip_x, tip_y, stroke, color, 255);
}

/// Draws a smooth rotating loading arc spinner centered at `(cx, cy)`.
pub fn draw_loading_spinner(
    canvas: &mut PixelCanvas<'_>,
    cx: f32,
    cy: f32,
    radius: f32,
    angle_deg: f32,
    color: RgbHex,
) {
    canvas.stroke_circle(cx, cy, radius, 1.5, color, 56);
    canvas.draw_arc_aa(cx, cy, radius, angle_deg, angle_deg + 108.0, 1.7, color);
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

/// Draws a rounded-cap `+` icon for the New Tab button.
pub fn draw_plus(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, half_extent: f32, color: RgbHex) {
    canvas.draw_line_aa(cx - half_extent, cy, cx + half_extent, cy, 2.0, color, 255);
    canvas.draw_line_aa(cx, cy - half_extent, cx, cy + half_extent, 2.0, color, 255);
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
    draw_star_scaled(canvas, cx, cy, 1.0, filled, color);
}

/// Draws a scaled 5-point bookmark star outline (or filled accent star) for spring-pop motion.
pub fn draw_star_scaled(
    canvas: &mut PixelCanvas<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    filled: bool,
    color: RgbHex,
) {
    let outer = 7.2_f32 * scale;
    let inner = 3.0_f32 * scale;
    let mut pts = [(0.0_f32, 0.0_f32); 10];
    for (i, slot) in pts.iter_mut().enumerate() {
        let ang = (-90.0 + (i as f32) * 36.0).to_radians();
        let rad = if i % 2 == 0 { outer } else { inner };
        *slot = (cx + rad * ang.cos(), cy + rad * ang.sin());
    }
    if filled {
        canvas.fill_polygon_aa(&pts, color);
        return;
    }
    for i in 0..10 {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[(i + 1) % 10];
        canvas.draw_line_aa(x0, y0, x1, y1, 1.4, color, 255);
    }
}

/// Draws a compact magnifying glass search icon for the omnibox inner-left slot.
pub fn draw_search(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.stroke_circle(cx - 1.5, cy - 1.5, 4.7, 1.45, color, 255);
    canvas.draw_line_aa(cx + 2.0, cy + 2.0, cx + 6.3, cy + 6.3, 1.5, color, 255);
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

/// Draws a minimalist downloads / tray-arrow icon (`32x32` cluster).
pub fn draw_downloads(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.draw_line_aa(cx, cy - 6.5, cx, cy + 3.0, 1.5, color, 255);
    canvas.draw_line_aa(cx - 4.0, cy - 0.8, cx, cy + 3.3, 1.5, color, 255);
    canvas.draw_line_aa(cx + 4.0, cy - 0.8, cx, cy + 3.3, 1.5, color, 255);
    canvas.draw_line_aa(cx - 6.0, cy + 6.5, cx + 6.0, cy + 6.5, 1.5, color, 255);
}

/// Draws a minimalist 3-line hamburger menu (`≡`) icon.
pub fn draw_hamburger(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.draw_line_aa(cx - 7.0, cy - 4.6, cx + 7.0, cy - 4.6, 1.5, color, 255);
    canvas.draw_line_aa(cx - 7.0, cy, cx + 7.0, cy, 1.5, color, 255);
    canvas.draw_line_aa(cx - 7.0, cy + 4.6, cx + 7.0, cy + 4.6, 1.5, color, 255);
}

/// Draws a compact speaker / muted audio badge for a tab slot.
pub fn draw_audio_badge(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, muted: bool) {
    let color = colors::WHITE;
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

/// Draws a minimalist key icon for the Import Passwords & Logins button in the toolbar.
pub fn draw_key_import(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    // Key bow (ring) on the left + shaft + two teeth on the right.
    canvas.stroke_circle(cx - 3.6, cy, 3.6, 1.5, color, 255);
    canvas.draw_line_aa(cx, cy, cx + 7.2, cy, 1.5, color, 255);
    canvas.draw_line_aa(cx + 4.4, cy, cx + 4.4, cy + 3.0, 1.5, color, 255);
    canvas.draw_line_aa(cx + 7.0, cy, cx + 7.0, cy + 3.6, 1.5, color, 255);
}

/// Draws a crisp anti-aliased checkmark centered at `(cx, cy)`.
pub fn draw_check(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, scale: f32, color: RgbHex) {
    canvas.draw_line_aa(
        cx - 3.6 * scale,
        cy + 0.2 * scale,
        cx - 0.8 * scale,
        cy + 3.0 * scale,
        1.7 * scale.clamp(0.8, 1.4),
        color,
        255,
    );
    canvas.draw_line_aa(
        cx - 0.8 * scale,
        cy + 3.0 * scale,
        cx + 4.2 * scale,
        cy - 2.6 * scale,
        1.7 * scale.clamp(0.8, 1.4),
        color,
        255,
    );
}

/// Draws a compact document/upload icon for the CSV import button.
pub fn draw_upload_file(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.draw_line_aa(cx, cy + 4.5, cx, cy - 4.5, 1.5, color, 255);
    canvas.draw_line_aa(cx - 3.6, cy - 1.2, cx, cy - 4.8, 1.5, color, 255);
    canvas.draw_line_aa(cx + 3.6, cy - 1.2, cx, cy - 4.8, 1.5, color, 255);
    canvas.draw_line_aa(cx - 5.5, cy + 6.0, cx + 5.5, cy + 6.0, 1.5, color, 255);
}

/// Draws a compact eye icon for toggling password visibility.
pub fn draw_eye(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, revealed: bool, color: RgbHex) {
    canvas.draw_arc_aa(cx, cy + 3.2, 6.4, 225.0, 315.0, 1.35, color);
    canvas.draw_arc_aa(cx, cy - 3.2, 6.4, 45.0, 135.0, 1.35, color);
    canvas.fill_circle(cx, cy, 1.9, color, 255);
    if !revealed {
        canvas.draw_line_aa(cx - 5.2, cy + 4.2, cx + 5.2, cy - 4.2, 1.4, color, 255);
    }
}

/// Draws a minimalist globe icon for history entries without a domain initial or favicon.
pub fn draw_globe(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.stroke_circle(cx, cy, 6.0, 1.25, color, 255);
    canvas.draw_line_aa(cx - 5.6, cy, cx + 5.6, cy, 1.05, color, 210);
    canvas.draw_line_aa(cx, cy - 5.6, cx, cy + 5.6, 1.05, color, 210);
    canvas.draw_arc_aa(cx - 4.8, cy, 7.0, -48.0, 48.0, 1.0, color);
    canvas.draw_arc_aa(cx + 4.8, cy, 7.0, 132.0, 228.0, 1.0, color);
}

/// Draws a minimalist clock icon for the empty browsing history state.
pub fn draw_history_clock(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.stroke_circle(cx, cy, 8.2, 1.5, color, 255);
    canvas.draw_line_aa(cx, cy, cx, cy - 4.4, 1.5, color, 255);
    canvas.draw_line_aa(cx, cy, cx + 3.4, cy + 2.2, 1.5, color, 255);
}

/// Draws a compact three-dot horizontal overflow (`⋯`) icon for Speed Dial tile actions.
pub fn draw_more_dots(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.fill_circle(cx - 4.2, cy, 1.25, color, 255);
    canvas.fill_circle(cx, cy, 1.25, color, 255);
    canvas.fill_circle(cx + 4.2, cy, 1.25, color, 255);
}

/// Draws a minimalist horizontal sliders icon for the Customize button.
pub fn draw_sliders(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.draw_line_aa(cx - 6.0, cy - 3.6, cx + 6.0, cy - 3.6, 1.35, color, 255);
    canvas.draw_line_aa(cx - 6.0, cy + 3.6, cx + 6.0, cy + 3.6, 1.35, color, 255);
    canvas.fill_circle(cx - 2.0, cy - 3.6, 2.2, color, 255);
    canvas.fill_circle(cx + 2.4, cy + 3.6, 2.2, color, 255);
}

/// Draws a minimalist pushpin icon for pinning a Most Visited suggestion into Speed Dial.
pub fn draw_pin(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.draw_line_aa(cx - 3.0, cy - 4.0, cx + 3.0, cy - 4.0, 1.4, color, 255);
    canvas.draw_line_aa(cx, cy - 4.0, cx, cy + 1.0, 1.4, color, 255);
    canvas.draw_line_aa(cx - 4.0, cy + 1.0, cx + 4.0, cy + 1.0, 1.4, color, 255);
    canvas.draw_line_aa(cx, cy + 1.0, cx, cy + 5.0, 1.3, color, 255);
}

/// Draws a compact bookmark ribbon outline icon for Quick Access.
pub fn draw_bookmark_ribbon(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.draw_line_aa(cx - 4.0, cy - 5.5, cx + 4.0, cy - 5.5, 1.35, color, 255);
    canvas.draw_line_aa(cx - 4.0, cy - 5.5, cx - 4.0, cy + 5.5, 1.35, color, 255);
    canvas.draw_line_aa(cx + 4.0, cy - 5.5, cx + 4.0, cy + 5.5, 1.35, color, 255);
    canvas.draw_line_aa(cx - 4.0, cy + 5.5, cx, cy + 2.2, 1.35, color, 255);
    canvas.draw_line_aa(cx + 4.0, cy + 5.5, cx, cy + 2.2, 1.35, color, 255);
}

/// Draws a compact image frame icon for custom wallpaper selection.
pub fn draw_image_frame(canvas: &mut PixelCanvas<'_>, cx: f32, cy: f32, color: RgbHex) {
    canvas.stroke_rounded_rect(
        cx - 6.5,
        cy - 5.0,
        cx + 6.5,
        cy + 5.0,
        1.8,
        1.25,
        color,
        255,
    );
    canvas.fill_circle(cx - 2.6, cy - 1.8, 1.3, color, 255);
    canvas.draw_line_aa(cx - 4.8, cy + 3.6, cx - 0.8, cy + 0.2, 1.2, color, 255);
    canvas.draw_line_aa(cx - 0.8, cy + 0.2, cx + 1.6, cy + 2.4, 1.2, color, 255);
    canvas.draw_line_aa(cx + 1.6, cy + 2.4, cx + 4.8, cy - 0.6, 1.2, color, 255);
}
