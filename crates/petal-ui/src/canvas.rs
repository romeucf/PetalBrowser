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

/// In-place software rasterizer over a top-down 32bpp BGRA pixel slice.
pub struct PixelCanvas<'a> {
    bits: &'a mut [u8],
    width: i32,
    height: i32,
    scale: f32,
    y_offset: f32,
}

impl<'a> PixelCanvas<'a> {
    /// Wraps a top-down 32bpp BGRA pixel buffer of size `width * height * 4`.
    pub fn new(bits: &'a mut [u8], width: u32, height: u32) -> Self {
        Self {
            bits,
            width: i32::try_from(width).unwrap_or(0),
            height: i32::try_from(height).unwrap_or(0),
            scale: 1.0,
            y_offset: 0.0,
        }
    }

    // Each band renders the same logical coordinates, clipped to its portion of the bitmap.
    #[cfg(windows)]
    pub(crate) fn set_transform(&mut self, scale: f32, band_top: i32) {
        self.scale = scale;
        self.y_offset = -(band_top as f32);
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
        let sy1 = y1.max(0);
        let sx2 = x2.min(self.width);
        let sy2 = y2.min(self.height);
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
        if alpha == 0 || px_x < 0 || px_y < 0 || px_x >= self.width || px_y >= self.height {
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
                        rgba[src_idx + 3],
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
                        (pa * 255.0).round().clamp(0.0, 255.0) as u8,
                    );
                }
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
