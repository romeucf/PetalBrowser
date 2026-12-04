//! High-quality color-emoji text via DirectWrite + Direct2D **software** DC render target.
//!
//! GDI `DrawTextW` cannot render color emoji glyphs (they come out monochrome or as boxes).
//! Text that contains emoji is therefore routed through a CPU-only (`D2D1_RENDER_TARGET_TYPE_SOFTWARE`)
//! `ID2D1DCRenderTarget` bound to the chrome's memory DC, with `COLR`/`CBDT` color fonts
//! (Segoe UI Emoji) enabled. No GPU, wgpu, or `WebView` context is created; factories are built
//! lazily on the first emoji label and cached per UI thread.

use std::cell::RefCell;

use windows::Win32::Foundation::RECT as WinRect;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWriteCreateFactory, IDWriteFactory,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    GetClipBox, GetTextMetricsW, GetViewportOrgEx, HDC, PtVisible, TEXTMETRICW,
};
use windows::core::w;

/// Returns `true` when `text` contains at least one codepoint that is normally drawn as color emoji.
#[must_use]
pub(super) fn contains_emoji(text: &str) -> bool {
    text.chars().any(is_emoji_char)
}

fn is_emoji_char(c: char) -> bool {
    matches!(u32::from(c),
        0x203C | 0x2049 | 0x2139 | 0x24C2 | 0x3030 | 0x303D
        | 0x3297 | 0x3299
        | 0x200D | 0xFE0F | 0x20E3
        | 0x2194..=0x21AA
        | 0x231A..=0x23FF
        | 0x25AA..=0x25FE
        | 0x2600..=0x27BF
        | 0x2934 | 0x2935
        | 0x2B05..=0x2B55
        | 0x1F000..=0x1FAFF
        | 0xE0020..=0xE007F)
}

struct Dx {
    _d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    target: ID2D1DCRenderTarget,
}

thread_local! {
    static DX: RefCell<Option<Dx>> = const { RefCell::new(None) };
}

fn create_dx() -> windows::core::Result<Dx> {
    // SAFETY: Plain factory creation on the calling (UI) thread; COM is initialised by the
    // process before any window is created, and factories are released with the thread.
    unsafe {
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let target = d2d.CreateDCRenderTarget(&raw const props)?;
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        Ok(Dx {
            _d2d: d2d,
            dwrite,
            target,
        })
    }
}

/// Draws a single-line, vertically-centered, end-ellipsized `text` with color emoji into
/// `[left,right)×[top,bottom)` (logical DC coordinates) using the font currently selected in `dc`.
///
/// Returns `false` (caller should fall back to GDI) when DirectWrite is unavailable, or when the
/// rectangle is not fully visible through the DC's GDI clip region (D2D ignores GDI clipping).
#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
pub(super) fn draw_color_text(
    dc: *mut core::ffi::c_void,
    text: &str,
    rect: (i32, i32, i32, i32),
    colorref: u32,
) -> bool {
    let (left, top, right, bottom) = rect;
    if right <= left || bottom <= top {
        return true;
    }
    let hdc = HDC(dc);

    // SAFETY: `hdc` is the live chrome memory DC owned by the caller for the whole call.
    unsafe {
        // Every corner must be visible; otherwise GDI must handle clipping (drag overlap).
        for (x, y) in [
            (left, top),
            (right - 1, top),
            (left, bottom - 1),
            (right - 1, bottom - 1),
        ] {
            if !PtVisible(hdc, x, y).as_bool() {
                return false;
            }
        }

        // Clamp to the bitmap band currently exposed by the DC (logical coordinates).
        let mut clip = WinRect::default();
        let _ = GetClipBox(hdc, &raw mut clip);
        let l = left.max(clip.left);
        let t = top.max(clip.top);
        let r = right.min(clip.right);
        let b = bottom.min(clip.bottom);
        if r <= l || b <= t {
            return true;
        }

        let mut org = windows::Win32::Foundation::POINT::default();
        let _ = GetViewportOrgEx(hdc, &raw mut org);
        let bind = WinRect {
            left: l + org.x,
            top: t + org.y,
            right: r + org.x,
            bottom: b + org.y,
        };

        let mut tm = TEXTMETRICW::default();
        if !GetTextMetricsW(hdc, &raw mut tm).as_bool() {
            return false;
        }
        let em_px = (tm.tmHeight - tm.tmInternalLeading).max(1) as f32;
        let weight = DWRITE_FONT_WEIGHT(tm.tmWeight.max(100));

        DX.with(|cell| {
            let mut slot = cell.borrow_mut();
            if slot.is_none() {
                match create_dx() {
                    Ok(dx) => *slot = Some(dx),
                    Err(_) => return false,
                }
            }
            let Some(dx) = slot.as_ref() else {
                return false;
            };
            draw_with(
                dx,
                hdc,
                text,
                (left - l, top - t, right - l, bottom - t),
                bind,
                em_px,
                weight,
                colorref,
            )
            .is_ok()
        })
    }
}

#[allow(clippy::too_many_arguments, clippy::cast_precision_loss)]
unsafe fn draw_with(
    dx: &Dx,
    hdc: HDC,
    text: &str,
    layout: (i32, i32, i32, i32),
    bind: WinRect,
    em_px: f32,
    weight: DWRITE_FONT_WEIGHT,
    colorref: u32,
) -> windows::core::Result<()> {
    // SAFETY: All COM objects are valid for the duration of the call; `hdc` outlives it.
    unsafe {
        let format = dx.dwrite.CreateTextFormat(
            w!("Segoe UI"),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            em_px,
            w!(""),
        )?;
        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let sign = dx.dwrite.CreateEllipsisTrimmingSign(&format)?;
        format.SetTrimming(
            &DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            },
            &sign,
        )?;

        dx.target.BindDC(hdc, &raw const bind)?;
        let color = D2D1_COLOR_F {
            r: f32::from((colorref & 0xFF) as u8) / 255.0,
            g: f32::from(((colorref >> 8) & 0xFF) as u8) / 255.0,
            b: f32::from(((colorref >> 16) & 0xFF) as u8) / 255.0,
            a: 1.0,
        };
        let brush = dx.target.CreateSolidColorBrush(&raw const color, None)?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        let box_f = D2D_RECT_F {
            left: layout.0 as f32,
            top: layout.1 as f32,
            right: layout.2 as f32,
            bottom: layout.3 as f32,
        };
        dx.target.BeginDraw();
        dx.target.DrawText(
            &wide,
            &format,
            &raw const box_f,
            &brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            DWRITE_MEASURING_MODE_NATURAL,
        );
        dx.target.EndDraw(None, None)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::contains_emoji;

    #[test]
    fn detects_emoji_and_ignores_plain_text() {
        assert!(contains_emoji("hello 😔 world"));
        assert!(contains_emoji("👨‍👩‍👧 family"));
        assert!(contains_emoji("flag 🇧🇷"));
        assert!(contains_emoji("star ⭐"));
        assert!(!contains_emoji("Plain title - 123 © ™ text"[..11].trim()));
        assert!(!contains_emoji("Rust & Cargo Documentation"));
        assert!(!contains_emoji("日本語のタイトル"));
    }
}
