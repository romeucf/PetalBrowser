//! Pure CPU anti-aliased 32bpp BGRA pixel canvas for Petal Browser chrome.
//!
//! Operates in-place over the pre-allocated top-down DIB/ARGB framebuffer with zero
//! heap allocations and zero GPU dependencies.

#![forbid(unsafe_code)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap
)]

use crate::theme::RgbHex;
use crate::{
    motion::lerp_rgb,
    ntp_state::{GradientEffect, HomeGradient},
    theme::colors,
};

/// In-place software rasterizer over a top-down 32bpp BGRA pixel slice.
pub struct PixelCanvas<'a> {
    bits: &'a mut [u8],
    width: i32,
    height: i32,
    scale: f32,
    y_offset: f32,
    clip_y1: i32,
    clip_y2: i32,
}

impl<'a> PixelCanvas<'a> {
    /// Wraps a top-down 32bpp BGRA pixel buffer of size `width * height * 4`.
    pub fn new(bits: &'a mut [u8], width: u32, height: u32) -> Self {
        let height = i32::try_from(height).unwrap_or(0);
        Self {
            bits,
            width: i32::try_from(width).unwrap_or(0),
            height,
            scale: 1.0,
            y_offset: 0.0,
            clip_y1: 0,
            clip_y2: height,
        }
    }

    // Each band renders the same logical coordinates, clipped to its portion of the bitmap.
    #[cfg(windows)]
    pub(crate) fn set_transform(&mut self, scale: f32, band_top: i32) {
        self.scale = scale;
        self.y_offset = -(band_top as f32);
    }

    /// Restricts vertical rasterization to physical device rows `[y1, y2)`.
    #[cfg(windows)]
    pub(crate) fn set_clip_y(&mut self, y1: i32, y2: i32) {
        self.clip_y1 = y1.clamp(0, self.height);
        self.clip_y2 = y2.clamp(self.clip_y1, self.height);
    }

    /// Clears any vertical clip restriction back to the full canvas height.
    #[cfg(windows)]
    pub(crate) fn clear_clip_y(&mut self) {
        self.clip_y1 = 0;
        self.clip_y2 = self.height;
    }

    /// Fills a closed polygon using subpixel coverage for antialiased edges.
    pub(crate) fn fill_polygon_aa<const N: usize>(
        &mut self,
        points: &[(f32, f32); N],
        rgb: RgbHex,
    ) {
        let points = points.map(|(x, y)| (x * self.scale, y * self.scale + self.y_offset));
        let (mut left, mut top, mut right, mut bottom) = (
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        );
        for (x, y) in points {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
        }
        let (r, g, b) = unpack_rgb(rgb);
        for y in (top.floor() as i32).max(0)..(bottom.ceil() as i32).min(self.height) {
            for x in (left.floor() as i32).max(0)..(right.ceil() as i32).min(self.width) {
                let mut covered = 0_u8;
                for dy in [0.125, 0.375, 0.625, 0.875] {
                    let sy = y as f32 + dy;
                    for dx in [0.125, 0.375, 0.625, 0.875] {
                        let sx = x as f32 + dx;
                        // Each edge crossing flips the sample's inside/outside state.
                        let mut inside = false;
                        for (&(x0, y0), &(x1, y1)) in
                            points.iter().zip(points.iter().cycle().skip(1))
                        {
                            if (y0 > sy) != (y1 > sy) && sx < x0 + (sy - y0) * (x1 - x0) / (y1 - y0)
                            {
                                inside = !inside;
                            }
                        }
                        covered += u8::from(inside);
                    }
                }
                if covered > 0 {
                    let alpha = ((u16::from(covered) * 255 + 8) / 16) as u8;
                    self.blend_pixel(x, y, r, g, b, alpha);
                }
            }
        }
    }

    /// Fills the entire canvas with an opaque `0xRRGGBB` color.
    pub fn clear(&mut self, rgb: RgbHex) {
        self.fill_device_rect(0, 0, self.width, self.height, rgb);
    }

    /// Draws a Home theme into the existing BGRA buffer.
    pub fn fill_home_gradient(&mut self, theme: HomeGradient) {
        if self.width <= 0 || self.height <= 0 {
            return;
        }
        let dim = f32::from(theme.dim_pct.min(85)) / 100.0;
        let [start, middle, end] = theme
            .colors
            .map(|rgb| lerp_rgb(rgb, colors::NATIVE_HOME_BG, dim));
        if theme.effect == GradientEffect::Solid {
            self.clear(start);
            return;
        }
        let ramp: [[u8; 4]; 256] = std::array::from_fn(|index| {
            let t = index as f32 / 255.0;
            let rgb = if !theme.middle {
                lerp_rgb(start, end, t)
            } else if t < 0.5 {
                lerp_rgb(start, middle, t * 2.0)
            } else {
                lerp_rgb(middle, end, (t - 0.5) * 2.0)
            };
            let (r, g, b) = unpack_rgb(rgb);
            [b, g, r, 255]
        });
        let angle = f32::from(theme.direction % 8) * std::f32::consts::FRAC_PI_4;
        let (dy, dx) = angle.sin_cos();
        let step_x = 2.0 / (self.width - 1).max(1) as f32;
        let step_y = 2.0 / (self.height - 1).max(1) as f32;
        let linear_x = dx * self.width as f32;
        let linear_y = dy * self.height as f32;
        let linear_scale = 0.5 / (linear_x.abs() + linear_y.abs()).max(1.0);
        let stride = self.width as usize * 4;
        for (row, bytes) in self
            .bits
            .chunks_exact_mut(stride)
            .take(self.height as usize)
            .enumerate()
        {
            let y = row as f32 * step_y - 1.0;
            for (col, pixel) in bytes.chunks_exact_mut(4).enumerate() {
                let x = col as f32 * step_x - 1.0;
                let t = match theme.effect {
                    GradientEffect::Solid => 0.0,
                    GradientEffect::Linear => 0.5 + (x * linear_x + y * linear_y) * linear_scale,
                    GradientEffect::Radial => {
                        let horizontal = x + 0.48 * dx;
                        let vertical = y + 0.48 * dy;
                        (horizontal * horizontal + vertical * vertical) * 0.46
                    }
                    GradientEffect::Aurora => {
                        let along = x * dx + y * dy;
                        let across = -x * dy + y * dx;
                        let band = across + 0.50 * (along * along - 0.42) + 0.18 * along;
                        0.5 + band * 0.53
                    }
                };
                pixel.copy_from_slice(&ramp[(t.clamp(0.0, 1.0) * 255.0).round() as usize]);
            }
        }
    }

    /// Fills an opaque axis-aligned rectangle `[x1, x2) x [y1, y2)`.
    pub fn fill_rect(&mut self, x1: i32, y1: i32, x2: i32, y2: i32, rgb: RgbHex) {
        self.fill_device_rect(
            (x1 as f32 * self.scale).round() as i32,
            (y1 as f32 * self.scale + self.y_offset).round() as i32,
            (x2 as f32 * self.scale).round() as i32,
            (y2 as f32 * self.scale + self.y_offset).round() as i32,
            rgb,
        );
    }

    fn fill_device_rect(&mut self, x1: i32, y1: i32, x2: i32, y2: i32, rgb: RgbHex) {
        let sx1 = x1.max(0);
        let sy1 = y1.max(self.clip_y1);
        let sx2 = x2.min(self.width);
        let sy2 = y2.min(self.clip_y2);
        if sx1 >= sx2 || sy1 >= sy2 {
            return;
        }
        let (r, g, b) = unpack_rgb(rgb);
        let stride = self.width as usize;
        for y in sy1..sy2 {
            let row_start = (y as usize) * stride;
            for x in sx1..sx2 {
                let idx = (row_start + (x as usize)) * 4;
                if let Some(px) = self.bits.get_mut(idx..idx + 4) {
                    px[0] = b;
                    px[1] = g;
                    px[2] = r;
                    px[3] = 0xFF;
                }
            }
        }
    }

    /// Draws a 1px horizontal line `[x1, x2)` at `y`.
    pub fn h_line(&mut self, x1: i32, y: i32, x2: i32, rgb: RgbHex) {
        self.fill_rect(x1, y, x2, y + 1, rgb);
    }

    /// Draws a 1px vertical line `[y1, y2)` at `x`.
    pub fn v_line(&mut self, x: i32, y1: i32, y2: i32, rgb: RgbHex) {
        self.fill_rect(x, y1, x + 1, y2, rgb);
    }

    /// Alpha-blends a single pixel at `(px_x, px_y)` using `0..=255` coverage/alpha.
    #[inline]
    pub fn blend_pixel(&mut self, px_x: i32, px_y: i32, red: u8, green: u8, blue: u8, alpha: u8) {
        if alpha == 0
            || px_x < 0
            || px_y < self.clip_y1
            || px_x >= self.width
            || px_y >= self.clip_y2
        {
            return;
        }
        let idx = ((px_y as usize) * (self.width as usize) + (px_x as usize)) * 4;
        let Some(px) = self.bits.get_mut(idx..idx + 4) else {
            return;
        };
        if alpha == 255 {
            px[0] = blue;
            px[1] = green;
            px[2] = red;
            px[3] = 0xFF;
            return;
        }
        let alpha_u16 = u16::from(alpha);
        let inv = 255 - alpha_u16;
        px[0] = ((u16::from(blue) * alpha_u16 + u16::from(px[0]) * inv + 127) / 255) as u8;
        px[1] = ((u16::from(green) * alpha_u16 + u16::from(px[1]) * inv + 127) / 255) as u8;
        px[2] = ((u16::from(red) * alpha_u16 + u16::from(px[2]) * inv + 127) / 255) as u8;
        px[3] = 0xFF;
    }

    /// Draws an anti-aliased filled rounded rectangle `[x1, x2) x [y1, y2)`.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_rect(
        &mut self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        radius: f32,
        rgb: RgbHex,
        alpha: u8,
    ) {
        let (x1, x2) = (x1 * self.scale, x2 * self.scale);
        let (y1, y2) = (
            y1 * self.scale + self.y_offset,
            y2 * self.scale + self.y_offset,
        );
        let radius = radius * self.scale;
        if x2 <= x1 || y2 <= y1 || alpha == 0 {
            return;
        }
        let (r, g, b) = unpack_rgb(rgb);
        let half_w = (x2 - x1) * 0.5;
        let half_h = (y2 - y1) * 0.5;
        let rad = radius.min(half_w).min(half_h).max(0.0);
        let cx = (x1 + x2) * 0.5;
        let cy = (y1 + y2) * 0.5;

        let ix1 = (x1.floor() as i32).max(0);
        let iy1 = (y1.floor() as i32).max(0);
        let ix2 = (x2.ceil() as i32).min(self.width);
        let iy2 = (y2.ceil() as i32).min(self.height);

        let inner_w = half_w - rad;
        let inner_h = half_h - rad;
        let base_a = f32::from(alpha);

        for py in iy1..iy2 {
            let dy = ((py as f32 + 0.5) - cy).abs() - inner_h;
            for px in ix1..ix2 {
                let dx = ((px as f32 + 0.5) - cx).abs() - inner_w;
                let dist = rounded_box_sdf(dx, dy, rad);
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let a = (cov * base_a + 0.5) as u8;
                    self.blend_pixel(px, py, r, g, b, a);
                }
            }
        }
    }

    /// Draws an anti-aliased rounded rectangle outline (stroke centered on the inner edge).
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_rect(
        &mut self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        radius: f32,
        stroke_width: f32,
        rgb: RgbHex,
        alpha: u8,
    ) {
        let (x1, x2) = (x1 * self.scale, x2 * self.scale);
        let (y1, y2) = (
            y1 * self.scale + self.y_offset,
            y2 * self.scale + self.y_offset,
        );
        let radius = radius * self.scale;
        let stroke_width = stroke_width * self.scale;
        if x2 <= x1 || y2 <= y1 || stroke_width <= 0.0 || alpha == 0 {
            return;
        }
        let (r, g, b) = unpack_rgb(rgb);
        let half_w = (x2 - x1) * 0.5;
        let half_h = (y2 - y1) * 0.5;
        let rad = radius.min(half_w).min(half_h).max(0.0);
        let cx = (x1 + x2) * 0.5;
        let cy = (y1 + y2) * 0.5;

        let margin = 1.5;
        let ix1 = ((x1 - margin).floor() as i32).max(0);
        let iy1 = ((y1 - margin).floor() as i32).max(0);
        let ix2 = ((x2 + margin).ceil() as i32).min(self.width);
        let iy2 = ((y2 + margin).ceil() as i32).min(self.height);

        let inner_w = half_w - rad;
        let inner_h = half_h - rad;
        let half_stroke = stroke_width * 0.5;
        let base_a = f32::from(alpha);

        for py in iy1..iy2 {
            let dy = ((py as f32 + 0.5) - cy).abs() - inner_h;
            for px in ix1..ix2 {
                let dx = ((px as f32 + 0.5) - cx).abs() - inner_w;
                let dist = rounded_box_sdf(dx, dy, rad);
                // Center the stroke just inside the outer boundary so edges never clip.
                let ring_dist = (dist + half_stroke).abs() - half_stroke;
                let cov = (0.5 - ring_dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let a = (cov * base_a + 0.5) as u8;
                    self.blend_pixel(px, py, r, g, b, a);
                }
            }
        }
    }

    /// Draws an anti-aliased filled circle centered at `(cx, cy)`.
    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, rgb: RgbHex, alpha: u8) {
        let cx = cx * self.scale;
        let cy = cy * self.scale + self.y_offset;
        let radius = radius * self.scale;
        if radius <= 0.0 || alpha == 0 {
            return;
        }
        let (r, g, b) = unpack_rgb(rgb);
        let ix1 = ((cx - radius - 1.0).floor() as i32).max(0);
        let iy1 = ((cy - radius - 1.0).floor() as i32).max(0);
        let ix2 = ((cx + radius + 1.0).ceil() as i32).min(self.width);
        let iy2 = ((cy + radius + 1.0).ceil() as i32).min(self.height);
        let base_a = f32::from(alpha);

        for py in iy1..iy2 {
            let dy = (py as f32 + 0.5) - cy;
            for px in ix1..ix2 {
                let dx = (px as f32 + 0.5) - cx;
                let dist = (dx * dx + dy * dy).sqrt() - radius;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_pixel(px, py, r, g, b, (cov * base_a + 0.5) as u8);
                }
            }
        }
    }

    /// Draws an anti-aliased circle outline centered at `(cx, cy)`.
    pub fn stroke_circle(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        stroke_width: f32,
        rgb: RgbHex,
        alpha: u8,
    ) {
        let cx = cx * self.scale;
        let cy = cy * self.scale + self.y_offset;
        let radius = radius * self.scale;
        let stroke_width = stroke_width * self.scale;
        if radius <= 0.0 || stroke_width <= 0.0 || alpha == 0 {
            return;
        }
        let (r, g, b) = unpack_rgb(rgb);
        let half_s = stroke_width * 0.5;
        let outer = radius + half_s + 1.0;
        let ix1 = ((cx - outer).floor() as i32).max(0);
        let iy1 = ((cy - outer).floor() as i32).max(0);
        let ix2 = ((cx + outer).ceil() as i32).min(self.width);
        let iy2 = ((cy + outer).ceil() as i32).min(self.height);
        let base_a = f32::from(alpha);

        for py in iy1..iy2 {
            let dy = (py as f32 + 0.5) - cy;
            for px in ix1..ix2 {
                let dx = (px as f32 + 0.5) - cx;
                let dist = ((dx * dx + dy * dy).sqrt() - radius).abs() - half_s;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_pixel(px, py, r, g, b, (cov * base_a + 0.5) as u8);
                }
            }
        }
    }

    /// Draws an anti-aliased line segment with round caps from `(x0, y0)` to `(x1, y1)`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_line_aa(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stroke_width: f32,
        rgb: RgbHex,
        alpha: u8,
    ) {
        let (x0, x1) = (x0 * self.scale, x1 * self.scale);
        let (y0, y1) = (
            y0 * self.scale + self.y_offset,
            y1 * self.scale + self.y_offset,
        );
        let stroke_width = stroke_width * self.scale;
        if stroke_width <= 0.0 || alpha == 0 {
            return;
        }
        let (r, g, b) = unpack_rgb(rgb);
        let half_s = stroke_width * 0.5;
        let pad = half_s + 1.25;
        let ix1 = ((x0.min(x1) - pad).floor() as i32).max(0);
        let iy1 = ((y0.min(y1) - pad).floor() as i32).max(0);
        let ix2 = ((x0.max(x1) + pad).ceil() as i32).min(self.width);
        let iy2 = ((y0.max(y1) + pad).ceil() as i32).min(self.height);

        let vx = x1 - x0;
        let vy = y1 - y0;
        let len_sq = vx * vx + vy * vy;
        let base_a = f32::from(alpha);

        for py in iy1..iy2 {
            let p_y = py as f32 + 0.5;
            for px in ix1..ix2 {
                let p_x = px as f32 + 0.5;
                let t = if len_sq > 1e-6 {
                    (((p_x - x0) * vx + (p_y - y0) * vy) / len_sq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let dx = p_x - (x0 + t * vx);
                let dy = p_y - (y0 + t * vy);
                let dist = (dx * dx + dy * dy).sqrt() - half_s;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_pixel(px, py, r, g, b, (cov * base_a + 0.5) as u8);
                }
            }
        }
    }

    /// Draws an anti-aliased circular arc from `start_deg` to `end_deg` (clockwise from +X).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_arc_aa(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        start_deg: f32,
        end_deg: f32,
        stroke_width: f32,
        rgb: RgbHex,
    ) {
        let steps = 18;
        let s_rad = start_deg.to_radians();
        let e_rad = end_deg.to_radians();
        let step_rad = (e_rad - s_rad) / (steps as f32);
        let mut prev_x = cx + radius * s_rad.cos();
        let mut prev_y = cy + radius * s_rad.sin();
        for i in 1..=steps {
            let ang = s_rad + (i as f32) * step_rad;
            let nx = cx + radius * ang.cos();
            let ny = cy + radius * ang.sin();
            self.draw_line_aa(prev_x, prev_y, nx, ny, stroke_width, rgb, 255);
            prev_x = nx;
            prev_y = ny;
        }
    }

    /// Alpha-blends a 16x16 `RGBA8` favicon buffer (`1024` bytes) at `(dst_x, dst_y)`
    /// using premultiplied-alpha bilinear filtering when scaled.
    pub fn blit_rgba_16x16(&mut self, dst_x: i32, dst_y: i32, rgba: &[u8; 1024]) {
        self.blit_rgba_16x16_opacity(dst_x, dst_y, rgba, 255);
    }

    pub(crate) fn blit_rgba_16x16_opacity(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        rgba: &[u8; 1024],
        opacity: u8,
    ) {
        if opacity == 0 {
            return;
        }
        let left = (dst_x as f32 * self.scale).round() as i32;
        let top = (dst_y as f32 * self.scale + self.y_offset).round() as i32;
        let side = (16.0 * self.scale).round().max(1.0) as i32;
        if side == 16 {
            for row in 0..16 {
                for col in 0..16 {
                    let src_idx = ((row * 16 + col) * 4) as usize;
                    self.blend_pixel(
                        left + col,
                        top + row,
                        rgba[src_idx],
                        rgba[src_idx + 1],
                        rgba[src_idx + 2],
                        ((u16::from(rgba[src_idx + 3]) * u16::from(opacity) + 127) / 255) as u8,
                    );
                }
            }
            return;
        }
        let inv_scale = 16.0 / (side as f32);
        let texel = |tx: i32, ty: i32| -> (f32, f32, f32, f32) {
            let idx = ((ty * 16 + tx) * 4) as usize;
            let a = f32::from(rgba[idx + 3]) / 255.0;
            (
                f32::from(rgba[idx]) * a,
                f32::from(rgba[idx + 1]) * a,
                f32::from(rgba[idx + 2]) * a,
                a,
            )
        };
        for row in 0..side {
            let sy = ((row as f32 + 0.5) * inv_scale - 0.5).clamp(0.0, 15.0);
            let y0 = sy.floor() as i32;
            let y1 = (y0 + 1).min(15);
            let fy = sy - (y0 as f32);
            for col in 0..side {
                let sx = ((col as f32 + 0.5) * inv_scale - 0.5).clamp(0.0, 15.0);
                let x0 = sx.floor() as i32;
                let x1 = (x0 + 1).min(15);
                let fx = sx - (x0 as f32);

                let (r00, g00, b00, a00) = texel(x0, y0);
                let (r10, g10, b10, a10) = texel(x1, y0);
                let (r01, g01, b01, a01) = texel(x0, y1);
                let (r11, g11, b11, a11) = texel(x1, y1);

                let w00 = (1.0 - fx) * (1.0 - fy);
                let w10 = fx * (1.0 - fy);
                let w01 = (1.0 - fx) * fy;
                let w11 = fx * fy;

                let pr = r00 * w00 + r10 * w10 + r01 * w01 + r11 * w11;
                let pg = g00 * w00 + g10 * w10 + g01 * w01 + g11 * w11;
                let pb = b00 * w00 + b10 * w10 + b01 * w01 + b11 * w11;
                let pa = a00 * w00 + a10 * w10 + a01 * w01 + a11 * w11;
                if pa > 0.0 {
                    let inv_a = 1.0 / pa;
                    self.blend_pixel(
                        left + col,
                        top + row,
                        (pr * inv_a).round().clamp(0.0, 255.0) as u8,
                        (pg * inv_a).round().clamp(0.0, 255.0) as u8,
                        (pb * inv_a).round().clamp(0.0, 255.0) as u8,
                        (pa * f32::from(opacity)).round().clamp(0.0, 255.0) as u8,
                    );
                }
            }
        }
    }

    /// Alpha-blends a 2-channel `(luma, alpha)` image into logical rectangle
    /// `[dst_x, dst_x + dst_w) x [dst_y, dst_y + dst_h)` using premultiplied-alpha
    /// bilinear filtering, mapping each sampled luminance value through `tint`.
    #[allow(clippy::too_many_arguments, clippy::similar_names)]
    pub fn blit_luma_alpha<F>(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        dst_w: u32,
        dst_h: u32,
        src_w: u32,
        src_h: u32,
        src_la: &[u8],
        tint: F,
    ) where
        F: Fn(u8) -> RgbHex,
    {
        if dst_w == 0 || dst_h == 0 || src_w == 0 || src_h == 0 {
            return;
        }
        let expected = (src_w as usize)
            .saturating_mul(src_h as usize)
            .saturating_mul(2);
        if src_la.len() < expected {
            return;
        }
        let left = (dst_x as f32 * self.scale).round() as i32;
        let top = (dst_y as f32 * self.scale + self.y_offset).round() as i32;
        let out_w = ((dst_w as f32) * self.scale).round().max(1.0) as i32;
        let out_h = ((dst_h as f32) * self.scale).round().max(1.0) as i32;

        let sx_step = (src_w as f32) / (out_w as f32);
        let sy_step = (src_h as f32) / (out_h as f32);
        let max_sx = (src_w - 1) as i32;
        let max_sy = (src_h - 1) as i32;
        let stride = src_w as i32;

        let sample = |tx: i32, ty: i32| -> (f32, f32) {
            let idx = ((ty * stride + tx) as usize) * 2;
            let luma = f32::from(src_la[idx]);
            let a = f32::from(src_la[idx + 1]) / 255.0;
            (luma * a, a)
        };

        let row_start = (-top).max(0);
        let row_end = out_h.min(self.height - top);
        let col_start = (-left).max(0);
        let col_end = out_w.min(self.width - left);
        if row_start >= row_end || col_start >= col_end {
            return;
        }

        for row in row_start..row_end {
            let sy = ((row as f32 + 0.5) * sy_step - 0.5).clamp(0.0, max_sy as f32);
            let y0 = sy.floor() as i32;
            let y1 = (y0 + 1).min(max_sy);
            let fy = sy - (y0 as f32);

            for col in col_start..col_end {
                let sx = ((col as f32 + 0.5) * sx_step - 0.5).clamp(0.0, max_sx as f32);
                let x0 = sx.floor() as i32;
                let x1 = (x0 + 1).min(max_sx);
                let fx = sx - (x0 as f32);

                let (l00, a00) = sample(x0, y0);
                let (l10, a10) = sample(x1, y0);
                let (l01, a01) = sample(x0, y1);
                let (l11, a11) = sample(x1, y1);

                let w00 = (1.0 - fx) * (1.0 - fy);
                let w10 = fx * (1.0 - fy);
                let w01 = (1.0 - fx) * fy;
                let w11 = fx * fy;

                let pa = a00 * w00 + a10 * w10 + a01 * w01 + a11 * w11;
                if pa > 0.002 {
                    let pl = l00 * w00 + l10 * w10 + l01 * w01 + l11 * w11;
                    let luma = (pl / pa).round().clamp(0.0, 255.0) as u8;
                    let alpha = (pa * 255.0).round().clamp(0.0, 255.0) as u8;
                    let (r, g, b) = unpack_rgb(tint(luma));
                    self.blend_pixel(left + col, top + row, r, g, b, alpha);
                }
            }
        }
    }

    /// Paints a dark base color with two soft radial ambient glows (pure CPU, zero GPU).
    #[allow(clippy::too_many_arguments, clippy::similar_names)]
    pub fn fill_ambient_gradient(
        &mut self,
        base_rgb: RgbHex,
        glow_a_rgb: RgbHex,
        glow_a_strength: f32,
        glow_b_rgb: RgbHex,
        glow_b_strength: f32,
    ) {
        if self.width <= 0 || self.height <= 0 {
            return;
        }
        let (br, bg, bb) = unpack_rgb(base_rgb);
        let (ar, ag, ab) = unpack_rgb(glow_a_rgb);
        let (cr, cg, cb) = unpack_rgb(glow_b_rgb);

        let wf = self.width as f32;
        let hf = self.height as f32;
        let ax = wf * 0.22;
        let ay = hf * 0.06;
        let arx = (wf * 0.58).max(180.0);
        let ary = (hf * 0.55).max(160.0);

        let bx = wf * 0.84;
        let by = hf * 0.16;
        let brx = (wf * 0.48).max(160.0);
        let bry = (hf * 0.48).max(150.0);

        let inv_arx2 = 1.0 / (arx * arx);
        let inv_ary2 = 1.0 / (ary * ary);
        let inv_brx2 = 1.0 / (brx * brx);
        let inv_bry2 = 1.0 / (bry * bry);

        let stride = self.width as usize;
        for y in 0..self.height {
            let yf = y as f32;
            let dya = yf - ay;
            let dyb = yf - by;
            let tya = dya * dya * inv_ary2;
            let tyb = dyb * dyb * inv_bry2;
            let row_start = (y as usize) * stride;
            for x in 0..self.width {
                let xf = x as f32;
                let dxa = xf - ax;
                let dxb = xf - bx;
                let da = (dxa * dxa * inv_arx2 + tya).min(1.0);
                let db = (dxb * dxb * inv_brx2 + tyb).min(1.0);
                let wa = (1.0 - da) * (1.0 - da) * glow_a_strength;
                let wb = (1.0 - db) * (1.0 - db) * glow_b_strength;

                let r = (f32::from(br)
                    + (f32::from(ar) - f32::from(br)) * wa
                    + (f32::from(cr) - f32::from(br)) * wb)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let g = (f32::from(bg)
                    + (f32::from(ag) - f32::from(bg)) * wa
                    + (f32::from(cg) - f32::from(bg)) * wb)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let b = (f32::from(bb)
                    + (f32::from(ab) - f32::from(bb)) * wa
                    + (f32::from(cb) - f32::from(bb)) * wb)
                    .round()
                    .clamp(0.0, 255.0) as u8;

                let idx = (row_start + (x as usize)) * 4;
                if let Some(px) = self.bits.get_mut(idx..idx + 4) {
                    px[0] = b;
                    px[1] = g;
                    px[2] = r;
                    px[3] = 0xFF;
                }
            }
        }
    }

    /// Paints a cover-fit `BGRA8` wallpaper buffer across the entire canvas with a dark
    /// overlay scrim (`scrim_opacity_pct` clamped to `20..=85`) so foreground UI remains readable.
    #[allow(clippy::similar_names)]
    pub fn blit_bgra_cover_scrim(
        &mut self,
        src_w: u32,
        src_h: u32,
        src_bgra: &[u8],
        scrim_rgb: RgbHex,
        scrim_opacity_pct: u8,
    ) {
        if self.width <= 0 || self.height <= 0 || src_w == 0 || src_h == 0 {
            return;
        }
        let expected = (src_w as usize)
            .saturating_mul(src_h as usize)
            .saturating_mul(4);
        if src_bgra.len() < expected {
            return;
        }
        let (sr, sg, sb) = unpack_rgb(scrim_rgb);
        let scrim_a = u16::from(scrim_opacity_pct.clamp(20, 85)) * 255 / 100;
        let inv_scrim = 255 - scrim_a;
        let sr_term = u16::from(sr) * scrim_a;
        let sg_term = u16::from(sg) * scrim_a;
        let sb_term = u16::from(sb) * scrim_a;

        let dw = self.width as f32;
        let dh = self.height as f32;
        let sw = src_w as f32;
        let sh = src_h as f32;
        // Aspect-preserving cover-fit crop centered inside source.
        let scale = (dw / sw).max(dh / sh);
        let vis_sw = dw / scale;
        let vis_sh = dh / scale;
        let off_x = (sw - vis_sw) * 0.5;
        let off_y = (sh - vis_sh) * 0.5;
        let max_x = (src_w - 1) as usize;
        let max_y = (src_h - 1) as usize;
        let src_stride = src_w as usize;
        let dst_stride = self.width as usize;

        for y in 0..self.height {
            let sy = ((off_y + (y as f32 + 0.5) / scale).floor().max(0.0) as usize).min(max_y);
            let src_row = sy * src_stride;
            let dst_row = (y as usize) * dst_stride;
            for x in 0..self.width {
                let sx = ((off_x + (x as f32 + 0.5) / scale).floor().max(0.0) as usize).min(max_x);
                let sidx = (src_row + sx) * 4;
                let didx = (dst_row + (x as usize)) * 4;
                if let (Some(src_px), Some(dst_px)) = (
                    src_bgra.get(sidx..sidx + 4),
                    self.bits.get_mut(didx..didx + 4),
                ) {
                    dst_px[0] = ((u16::from(src_px[0]) * inv_scrim + sb_term + 127) / 255) as u8;
                    dst_px[1] = ((u16::from(src_px[1]) * inv_scrim + sg_term + 127) / 255) as u8;
                    dst_px[2] = ((u16::from(src_px[2]) * inv_scrim + sr_term + 127) / 255) as u8;
                    dst_px[3] = 0xFF;
                }
            }
        }
    }

    /// Alpha-blends a solid scrim rectangle `[x1, x2) x [y1, y2)` in logical pixels.
    pub fn fill_rect_alpha(&mut self, x1: i32, y1: i32, x2: i32, y2: i32, rgb: RgbHex, alpha: u8) {
        if alpha == 0 {
            return;
        }
        let sx1 = ((x1 as f32 * self.scale).round() as i32).max(0);
        let sy1 = ((y1 as f32 * self.scale + self.y_offset).round() as i32).max(0);
        let sx2 = ((x2 as f32 * self.scale).round() as i32).min(self.width);
        let sy2 = ((y2 as f32 * self.scale + self.y_offset).round() as i32).min(self.height);
        if sx1 >= sx2 || sy1 >= sy2 {
            return;
        }
        let (r, g, b) = unpack_rgb(rgb);
        for py in sy1..sy2 {
            for px in sx1..sx2 {
                self.blend_pixel(px, py, r, g, b, alpha);
            }
        }
    }
}

#[inline]
fn rounded_box_sdf(dx: f32, dy: f32, radius: f32) -> f32 {
    let qx = dx.max(0.0);
    let qy = dy.max(0.0);
    (qx * qx + qy * qy).sqrt() + dx.max(dy).min(0.0) - radius
}

/// Unpacks a `0xRRGGBB` hex integer into `(r, g, b)`.
#[inline]
pub const fn unpack_rgb(rgb: RgbHex) -> (u8, u8, u8) {
    (
        ((rgb >> 16) & 0xFF) as u8,
        ((rgb >> 8) & 0xFF) as u8,
        (rgb & 0xFF) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blit_luma_alpha_respects_transparency_and_tint() {
        let mut bits = vec![0_u8; 8 * 8 * 4];
        let mut canvas = PixelCanvas::new(&mut bits, 8, 8);
        canvas.clear(0x0C_0C_0F);
        // 2x2 source: top-left transparent, bottom-right opaque luma=0.
        let src = [0, 0, 0, 0, 0, 0, 0, 255];
        canvas.blit_luma_alpha(2, 2, 4, 4, 2, 2, &src, |luma| {
            if luma == 0 { 0xF0_F0_F5 } else { 0x80_80_80 }
        });
        // Top-left quadrant inside dst stays #0C0C0F (BGRA: 0x0F, 0x0C, 0x0C).
        let tl = (2 * 8 + 2) * 4;
        assert_eq!(&bits[tl..tl + 3], &[0x0F, 0x0C, 0x0C]);
        // Bottom-right quadrant inside dst blends toward #F0F0F5.
        let br = (5 * 8 + 5) * 4;
        assert_eq!(&bits[br..br + 3], &[0xF5, 0xF0, 0xF0]);
    }

    #[test]
    fn blit_bgra_cover_scrim_clamps_opacity_and_darkens_bright_wallpaper() {
        let mut bits = vec![0_u8; 16 * 8 * 4];
        // Solid bright white 4x4 wallpaper.
        let src = vec![0xFF_u8; 4 * 4 * 4];
        // Passing 0% must clamp to minimum 20% scrim so text always stays readable.
        {
            let mut canvas = PixelCanvas::new(&mut bits, 16, 8);
            canvas.blit_bgra_cover_scrim(4, 4, &src, 0x05_05_08, 0);
        }
        let px = &bits[0..3];
        assert!(
            px[2] <= 210 && px[2] >= 195,
            "expected ~80% brightness after 20% scrim, got {px:?}"
        );

        // Passing 100% must clamp to maximum 85% scrim.
        {
            let mut canvas = PixelCanvas::new(&mut bits, 16, 8);
            canvas.blit_bgra_cover_scrim(4, 4, &src, 0x05_05_08, 100);
        }
        let px_dark = &bits[0..3];
        assert!(
            px_dark[2] <= 50 && px_dark[2] >= 35,
            "expected ~15% brightness after 85% scrim, got {px_dark:?}"
        );
    }

    #[test]
    fn home_gradient_uses_direction_and_preserves_opaque_color() {
        use crate::ntp_state::{GradientEffect, HomeGradient};

        let mut pixels = [0; 3 * 2 * 4];
        let mut theme = HomeGradient {
            effect: GradientEffect::Linear,
            colors: [0xFF_00_00, 0x00_FF_00, 0x00_00_FF],
            direction: 0,
            middle: false,
            dim_pct: 0,
        };
        PixelCanvas::new(&mut pixels, 3, 2).fill_home_gradient(theme);
        assert_eq!(&pixels[..4], &[0, 0, 255, 255]);
        assert_eq!(&pixels[8..12], &[255, 0, 0, 255]);

        theme.direction = 4;
        PixelCanvas::new(&mut pixels, 3, 2).fill_home_gradient(theme);
        assert_eq!(&pixels[..4], &[255, 0, 0, 255]);
        assert_eq!(&pixels[8..12], &[0, 0, 255, 255]);

        theme.effect = GradientEffect::Solid;
        PixelCanvas::new(&mut pixels, 3, 2).fill_home_gradient(theme);
        assert!(
            pixels
                .chunks_exact(4)
                .all(|pixel| pixel == [0, 0, 255, 255])
        );
    }

    #[test]
    fn fill_ambient_gradient_produces_subtle_dark_glow_over_obsidian() {
        let mut bits = vec![0_u8; 64 * 32 * 4];
        let mut canvas = PixelCanvas::new(&mut bits, 64, 32);
        canvas.fill_ambient_gradient(0x0C_0C_0F, 0x6E_7B_F2, 0.22, 0x10_B9_81, 0.08);
        // Near upper-left glow center should have more blue than far bottom-left corner.
        let glow_px = (2 * 64 + 14) * 4;
        let corner_px = (31 * 64) * 4;
        assert!(bits[glow_px] > bits[corner_px]);
        assert!(
            bits[glow_px] < 0x60,
            "ambient glow must remain subtle and dark"
        );
    }
}
