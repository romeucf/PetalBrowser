use windows_sys::Win32::{
    Foundation::HINSTANCE,
    UI::WindowsAndMessaging::{
        GetSystemMetrics, HICON, IMAGE_ICON, LR_SHARED, LoadImageW, SM_CXICON, SM_CXSMICON,
        SM_CYICON, SM_CYSMICON,
    },
};

use crate::canvas::PixelCanvas;
use crate::theme::{RectPx, RgbHex, colors};

const ICON_RESOURCE_ID: u16 = 101;
pub(super) const LOGO_SRC_WIDTH: u32 = 336;
pub(super) const LOGO_SRC_HEIGHT: u32 = 156;
const HOME_LOGO_LA: &[u8; (LOGO_SRC_WIDTH as usize) * (LOGO_SRC_HEIGHT as usize) * 2] =
    include_bytes!("../../../../../assets/windows/home-logo.la");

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

/// Preserves the root logo's gray flower and renders the marked wordmark in white.
fn tint_logo_luma(luma: u8) -> RgbHex {
    if luma == u8::MAX {
        colors::TEXT_PRIMARY
    } else {
        u32::from(luma) * 0x01_01_01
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

        let pixels = || bits.chunks_exact(4);
        assert!(pixels().any(|px| px[..3] == [0x54; 3]), "original petals");
        assert!(pixels().any(|px| px[..3] == [0x74; 3]), "original center");
        assert!(
            pixels().any(|px| px[..3] == [0xF5, 0xF0, 0xF0]),
            "white wordmark"
        );
    }
}
