use windows_sys::Win32::{
    Foundation::HINSTANCE,
    UI::WindowsAndMessaging::{
        GetSystemMetrics, HICON, IMAGE_ICON, LR_SHARED, LoadImageW, SM_CXICON, SM_CXSMICON,
        SM_CYICON, SM_CYSMICON,
    },
};

use crate::canvas::PixelCanvas;
use crate::motion::lerp_rgb;
use crate::theme::{RectPx, RgbHex, colors};

const ICON_RESOURCE_ID: u16 = 101;
pub(super) const LOGO_SRC_WIDTH: u32 = 336;
pub(super) const LOGO_SRC_HEIGHT: u32 = 156;
const HOME_LOGO_LA: &[u8; (LOGO_SRC_WIDTH as usize) * (LOGO_SRC_HEIGHT as usize) * 2] =
    include_bytes!("../../../../../assets/windows/home-logo.la");

/// Refined Obsidian monochrome ink for flower outer petals (`#D2D2DC`).
const LOGO_PETAL_INK: RgbHex = 0xD2_D2_DC;
/// Subtle cool slate ink for the inner organic pistil center (`#9696A6`).
const LOGO_CENTER_INK: RgbHex = 0x96_96_A6;

pub(super) fn window_icon(instance: HINSTANCE, small: bool) -> HICON {
    let (horizontal, vertical) = if small {
        (SM_CXSMICON, SM_CYSMICON)
    } else {
        (SM_CXICON, SM_CYICON)
    };
    // SAFETY: The integer resource ID is encoded as MAKEINTRESOURCEW. The shared icon
    // belongs to the executable module and stays valid for the lifetime of its window class.
    unsafe {
        LoadImageW(
            instance,
            usize::from(ICON_RESOURCE_ID) as *const u16,
            IMAGE_ICON,
            GetSystemMetrics(horizontal),
            GetSystemMetrics(vertical),
            LR_SHARED,
        )
    }
}

/// Maps source luminance from `Petal_logo.png` (`0` wordmark, `84` petals, `116` center)
/// onto a crisp light-monochrome ramp tailored for Petal's dark Obsidian canvas.
fn tint_logo_luma(luma: u8) -> RgbHex {
    if luma <= 84 {
        let t = f32::from(luma) / 84.0;
        lerp_rgb(colors::TEXT_PRIMARY, LOGO_PETAL_INK, t)
    } else {
        let t = (f32::from(luma - 84) / 32.0).clamp(0.0, 1.0);
        lerp_rgb(LOGO_PETAL_INK, LOGO_CENTER_INK, t)
    }
}

/// Composites the symmetrically padded, alpha-blended Petal brand lockup directly onto `canvas`
/// inside `rect` with zero opaque background box.
pub(super) fn paint_home_logo_canvas(canvas: &mut PixelCanvas<'_>, rect: RectPx) {
    let Ok(dst_x) = i32::try_from(rect.x1) else {
        return;
    };
    let Ok(dst_y) = i32::try_from(rect.y1) else {
        return;
    };
    canvas.blit_luma_alpha(
        dst_x,
        dst_y,
        rect.width(),
        rect.height(),
        LOGO_SRC_WIDTH,
        LOGO_SRC_HEIGHT,
        HOME_LOGO_LA,
        tint_logo_luma,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_brand_lockup_has_clean_padding_and_zero_white_box() {
        // Verify all 4 outer perimeter rows/columns of the baked asset are fully transparent.
        for x in 0..LOGO_SRC_WIDTH {
            assert_eq!(
                HOME_LOGO_LA[(x as usize) * 2 + 1],
                0,
                "top edge must be transparent"
            );
            let bot_idx = (((LOGO_SRC_HEIGHT - 1) * LOGO_SRC_WIDTH + x) as usize) * 2 + 1;
            assert_eq!(HOME_LOGO_LA[bot_idx], 0, "bottom edge must be transparent");
        }
        for y in 0..LOGO_SRC_HEIGHT {
            let left_idx = ((y * LOGO_SRC_WIDTH) as usize) * 2 + 1;
            let right_idx = ((y * LOGO_SRC_WIDTH + (LOGO_SRC_WIDTH - 1)) as usize) * 2 + 1;
            assert_eq!(HOME_LOGO_LA[left_idx], 0, "left edge must be transparent");
            assert_eq!(
                HOME_LOGO_LA[right_idx], 0,
                "right edge must be transparent (no 'l' clipping)"
            );
        }

        // Composite onto dark #0C0C0F canvas and verify zero #FFFFFF box corners and visible ink.
        let mut bits = vec![0_u8; 240 * 120 * 4];
        let mut canvas = PixelCanvas::new(&mut bits, 240, 120);
        canvas.clear(colors::NATIVE_HOME_BG);
        paint_home_logo_canvas(&mut canvas, RectPx::new(15, 11, 225, 109));

        // Top-left corner inside the logo rect must stay #0C0C0F (BGRA = 0x0F, 0x0C, 0x0C).
        let corner_idx = (12 * 240 + 16) * 4;
        assert_eq!(&bits[corner_idx..corner_idx + 3], &[0x0F, 0x0C, 0x0C]);

        // Zero pure-white (#FFFFFF) pixels anywhere in the buffer.
        let pure_white_count = bits
            .chunks_exact(4)
            .filter(|px| px[0] == 255 && px[1] == 255 && px[2] == 255)
            .count();
        assert_eq!(
            pure_white_count, 0,
            "no opaque white box artifacts permitted"
        );

        // Logo foreground ink pixels must be visibly rendered on the dark canvas.
        let bright_ink_count = bits
            .chunks_exact(4)
            .filter(|px| px[2] >= 0xC0 && px[1] >= 0xC0 && px[0] >= 0xC8)
            .count();
        assert!(
            bright_ink_count > 1000,
            "expected crisp light-monochrome Petal brand ink pixels, found {bright_ink_count}"
        );
    }
}
