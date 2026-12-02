//! Friendly CPU-rendered native surface for detecting installed browsers and
//! importing passwords & logins (`petal://import`, `0` Blink renderers).

use std::ffi::c_void;
use std::mem::size_of;
use std::path::PathBuf;
use std::ptr;

use windows_sys::Win32::Foundation::{COLORREF, HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, DrawTextW, GdiFlush, HDC, RGBQUAD, SRCCOPY,
    SelectObject, SetBkMode, SetTextColor, SetViewportOrgEx, TRANSPARENT,
};
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY,
    OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};

use super::{
    DEFAULT_DPI, DT_LEFT_ELLIPSIS, SharedWindowState, chrome_logical_px, color_from_u32,
    scale_px_for_dpi, to_i32, to_wide_null,
};
use crate::UiCommand;
use crate::canvas::PixelCanvas;
use crate::icons;
use crate::import_layout::{ImportPageHit, ImportPageLayout};
use crate::native_home::{ImportStatusTone, NativeHomeModel};
use crate::theme::{RectPx, colors};

const DT_CENTER_VCENTER: u32 = 0x0000_0025;
const DT_CENTER_WORDBREAK_NOPREFIX: u32 = 0x0000_0811;
const DT_WORDBREAK_NOPREFIX: u32 = 0x0000_0810;

/// Opens a native Windows file dialog allowing the user to pick a CSV password export file.
pub fn pick_password_csv_file(owner_hwnd: isize) -> Option<PathBuf> {
    let mut file_buf = vec![0_u16; 4096];
    let filter: Vec<u16> = "Password CSV Files (*.csv)\0*.csv\0All Files (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title = to_wide_null("Import Passwords from CSV");
    let def_ext = to_wide_null("csv");

    let mut ofn = OPENFILENAMEW {
        lStructSize: u32::try_from(size_of::<OPENFILENAMEW>()).unwrap_or(0),
        hwndOwner: owner_hwnd as HWND,
        hInstance: ptr::null_mut(),
        lpstrFilter: filter.as_ptr(),
        lpstrCustomFilter: ptr::null_mut(),
        nMaxCustFilter: 0,
        nFilterIndex: 1,
        lpstrFile: file_buf.as_mut_ptr(),
        nMaxFile: u32::try_from(file_buf.len()).unwrap_or(4096),
        lpstrFileTitle: ptr::null_mut(),
        nMaxFileTitle: 0,
        lpstrInitialDir: ptr::null(),
        lpstrTitle: title.as_ptr(),
        Flags: OFN_EXPLORER
            | OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_HIDEREADONLY
            | OFN_NOCHANGEDIR,
        nFileOffset: 0,
        nFileExtension: 0,
        lpstrDefExt: def_ext.as_ptr(),
        lCustData: 0,
        lpfnHook: None,
        lpTemplateName: ptr::null(),
        pvReserved: ptr::null_mut(),
        dwReserved: 0,
        FlagsEx: 0,
    };

    // SAFETY: `ofn` points to live stack/vec buffers on this UI thread.
    let ok = unsafe { GetOpenFileNameW(&raw mut ofn) };
    if ok == 0 {
        return None;
    }
    let end = file_buf
        .iter()
        .position(|&ch| ch == 0)
        .unwrap_or(file_buf.len());
    let path_str = String::from_utf16_lossy(&file_buf[..end]);
    if path_str.trim().is_empty() {
        None
    } else {
        Some(PathBuf::from(path_str))
    }
}

/// Opens a native Windows Save dialog allowing the user to save all passwords as a `.csv` file.
pub fn pick_password_csv_save_file(owner_hwnd: isize) -> Option<PathBuf> {
    let mut file_buf = vec![0_u16; 4096];
    let default_name: Vec<u16> = "petal-passwords.csv".encode_utf16().collect();
    file_buf[..default_name.len()].copy_from_slice(&default_name);
    let filter: Vec<u16> = "Password CSV Files (*.csv)\0*.csv\0All Files (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title = to_wide_null("Export Passwords to CSV");
    let def_ext = to_wide_null("csv");

    let mut ofn = OPENFILENAMEW {
        lStructSize: u32::try_from(size_of::<OPENFILENAMEW>()).unwrap_or(0),
        hwndOwner: owner_hwnd as HWND,
        hInstance: ptr::null_mut(),
        lpstrFilter: filter.as_ptr(),
        lpstrCustomFilter: ptr::null_mut(),
        nMaxCustFilter: 0,
        nFilterIndex: 1,
        lpstrFile: file_buf.as_mut_ptr(),
        nMaxFile: u32::try_from(file_buf.len()).unwrap_or(4096),
        lpstrFileTitle: ptr::null_mut(),
        nMaxFileTitle: 0,
        lpstrInitialDir: ptr::null(),
        lpstrTitle: title.as_ptr(),
        Flags: OFN_EXPLORER
            | OFN_PATHMUSTEXIST
            | OFN_OVERWRITEPROMPT
            | OFN_HIDEREADONLY
            | OFN_NOCHANGEDIR,
        nFileOffset: 0,
        nFileExtension: 0,
        lpstrDefExt: def_ext.as_ptr(),
        lCustData: 0,
        lpfnHook: None,
        lpTemplateName: ptr::null(),
        pvReserved: ptr::null_mut(),
        dwReserved: 0,
        FlagsEx: 0,
    };

    // SAFETY: `ofn` points to live stack/vec buffers on this UI thread.
    let ok = unsafe { GetSaveFileNameW(&raw mut ofn) };
    if ok == 0 {
        return None;
    }
    let end = file_buf
        .iter()
        .position(|&ch| ch == 0)
        .unwrap_or(file_buf.len());
    let path_str = String::from_utf16_lossy(&file_buf[..end]);
    if path_str.trim().is_empty() {
        None
    } else {
        Some(PathBuf::from(path_str))
    }
}

pub(super) fn build_import_home_model(state: &SharedWindowState) -> NativeHomeModel {
    NativeHomeModel {
        detected_browsers: state.detected_browsers.clone(),
        selected_browser_index: state.selected_browser_index,
        import_feedback: state.import_feedback.clone(),
        saved_passwords: state.saved_passwords.clone(),
        reveal_passwords: state.reveal_passwords,
        show_import_passwords_view: true,
        ..NativeHomeModel::default()
    }
}

pub(super) fn handle_import_page_click(
    state: &mut SharedWindowState,
    x: u32,
    y: u32,
    chrome_top: u32,
) {
    let model = build_import_home_model(state);
    let layout = ImportPageLayout::compute(state.chrome_width(), chrome_top, &model);
    let Some(hit) = layout.hit_test(
        x,
        y,
        chrome_top,
        state.import_scroll_y,
        state.selected_browser_index,
    ) else {
        return;
    };
    match hit {
        ImportPageHit::RescanBrowsers => {
            state.commands.push_back(UiCommand::RefreshDetectedBrowsers);
        }
        ImportPageHit::BrowserCard(idx) => {
            state.selected_browser_index = Some(idx);
            state
                .commands
                .push_back(UiCommand::SelectImportBrowser(idx));
        }
        ImportPageHit::ImportSelectedBrowser(idx) => {
            state
                .commands
                .push_back(UiCommand::ImportPasswordsFromBrowser(idx));
        }
        ImportPageHit::ImportCsv => {
            state.commands.push_back(UiCommand::ImportPasswordsFromCsv);
        }
        ImportPageHit::ToggleRevealPasswords => {
            state.commands.push_back(UiCommand::ToggleShowPasswords);
        }
        ImportPageHit::ClearAllPasswords => {
            state.commands.push_back(UiCommand::ClearSavedPasswords);
        }
        ImportPageHit::DeletePassword(id) => {
            state.commands.push_back(UiCommand::DeleteSavedPassword(id));
        }
    }
}

pub(super) fn hit_test_import_page(
    state: &SharedWindowState,
    x: u32,
    y: u32,
    chrome_top: u32,
) -> Option<ImportPageHit> {
    let model = build_import_home_model(state);
    let layout = ImportPageLayout::compute(state.chrome_width(), chrome_top, &model);
    layout.hit_test(
        x,
        y,
        chrome_top,
        state.import_scroll_y,
        state.selected_browser_index,
    )
}

#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
pub(super) fn paint_native_import_passwords_cpu(
    hdc: HDC,
    state: &SharedWindowState,
    top: i32,
    w: i32,
    h: i32,
) {
    let body_w = w.max(1);
    let body_h = (h - top).max(1);
    let Ok(w_u32) = u32::try_from(body_w) else {
        return;
    };
    let Ok(h_u32) = u32::try_from(body_h) else {
        return;
    };

    // SAFETY: Transient off-screen 32bpp DIB for flicker-free CPU rendering; cleaned up below.
    unsafe {
        let mem_dc = CreateCompatibleDC(ptr::null_mut());
        if mem_dc.is_null() {
            return;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
                biWidth: body_w,
                biHeight: -body_h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD {
                rgbBlue: 0,
                rgbGreen: 0,
                rgbRed: 0,
                rgbReserved: 0,
            }],
        };
        let mut bits_ptr: *mut c_void = ptr::null_mut();
        let bitmap = CreateDIBSection(
            mem_dc,
            &raw const bmi,
            DIB_RGB_COLORS,
            &raw mut bits_ptr,
            ptr::null_mut(),
            0,
        );
        if bitmap.is_null() || bits_ptr.is_null() {
            if !bitmap.is_null() {
                DeleteObject(bitmap.cast());
            }
            DeleteDC(mem_dc);
            return;
        }
        let old_bmp = SelectObject(mem_dc, bitmap.cast());
        let byte_len = (w_u32 as usize)
            .saturating_mul(h_u32 as usize)
            .saturating_mul(4);
        let bits = std::slice::from_raw_parts_mut(bits_ptr.cast::<u8>(), byte_len);

        let dpi = state.chrome_scale_dpi.max(DEFAULT_DPI);
        let scale = dpi as f32 / DEFAULT_DPI as f32;
        let model = build_import_home_model(state);
        let layout = ImportPageLayout::compute(state.chrome_width(), 0, &model);
        let view_h_logical = chrome_logical_px(h_u32, dpi);
        let scroll_y = state.import_scroll_y;
        let scroll_phys = to_i32(scale_px_for_dpi(scroll_y, dpi)).unwrap_or(0);

        {
            let mut canvas = PixelCanvas::new(bits, w_u32, h_u32);
            canvas.set_transform(scale, scroll_phys);
            paint_import_shapes(
                &mut canvas,
                state,
                &model,
                &layout,
                scroll_y,
                view_h_logical,
            );
        }
        GdiFlush();
        SetViewportOrgEx(mem_dc, 0, -scroll_phys, ptr::null_mut());
        paint_import_texts(
            mem_dc,
            state,
            &model,
            &layout,
            dpi,
            scroll_y,
            view_h_logical,
        );
        SetViewportOrgEx(mem_dc, 0, 0, ptr::null_mut());

        BitBlt(hdc, 0, top, body_w, body_h, mem_dc, 0, 0, SRCCOPY);

        SelectObject(mem_dc, old_bmp);
        DeleteObject(bitmap.cast());
        DeleteDC(mem_dc);
    }
}

fn is_visible(y1: u32, y2: u32, scroll_y: u32, view_h: u32) -> bool {
    y2 > scroll_y && y1 < scroll_y.saturating_add(view_h)
}

#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
fn paint_import_shapes(
    canvas: &mut PixelCanvas<'_>,
    state: &SharedWindowState,
    model: &NativeHomeModel,
    layout: &ImportPageLayout,
    scroll_y: u32,
    view_h: u32,
) {
    canvas.clear(colors::NATIVE_HOME_BG);

    // Hero welcome card.
    paint_rect_rounded(canvas, layout.hero_rect, 14.0, 0x0013_1522, 255);
    stroke_rect_rounded(canvas, layout.hero_rect, 14.0, 1.0, 0x002B_304C, 255);
    let hero_x = (layout.hero_rect.x1 + 40) as f32;
    let hero_y = (layout.hero_rect.y1 + 42) as f32;
    canvas.fill_circle(hero_x, hero_y, 20.0, colors::ACCENT_INDIGO, 38);
    canvas.stroke_circle(hero_x, hero_y, 20.0, 1.2, colors::ACCENT_INDIGO, 150);
    icons::draw_key_import(canvas, hero_x, hero_y, colors::ACCENT_INDIGO);

    // Rescan button.
    let rescan_hover = state.import_hovered == Some(ImportPageHit::RescanBrowsers);
    paint_rect_rounded(
        canvas,
        layout.rescan_btn,
        8.0,
        if rescan_hover {
            0x0027_2A3F
        } else {
            0x001C_1E2E
        },
        255,
    );
    stroke_rect_rounded(canvas, layout.rescan_btn, 8.0, 1.0, 0x0035_3852, 255);

    // Feedback banner.
    if let (Some(fb_rect), Some(fb)) = (layout.feedback_rect, &model.import_feedback) {
        let (bg, border, accent) = match fb.tone {
            ImportStatusTone::Success => (0x0010_221C, 0x001D_4E3B, colors::AUDIO_PLAYING),
            ImportStatusTone::Warning => (0x0022_1C10, 0x0057_421A, 0x00F5_9E0B),
            ImportStatusTone::Error => (0x0024_1316, 0x005E_242B, colors::AUDIO_MUTED),
            ImportStatusTone::Info => (0x0014_1728, 0x002E_355C, colors::ACCENT_INDIGO),
        };
        paint_rect_rounded(canvas, fb_rect, 12.0, bg, 255);
        stroke_rect_rounded(canvas, fb_rect, 12.0, 1.0, border, 255);
        let ic_x = (fb_rect.x1 + 26) as f32;
        let ic_y = fb_rect.center_y() as f32;
        canvas.fill_circle(ic_x, ic_y, 12.0, accent, 42);
        if fb.tone == ImportStatusTone::Success {
            icons::draw_check(canvas, ic_x, ic_y, 1.0, accent);
        } else {
            canvas.fill_circle(ic_x, ic_y, 4.0, accent, 255);
        }
    }

    // Empty browser notice or browser card grid.
    if let Some(empty_rect) = layout.empty_browsers_rect {
        paint_rect_rounded(canvas, empty_rect, 12.0, 0x0014_1419, 255);
        stroke_rect_rounded(canvas, empty_rect, 12.0, 1.0, 0x0026_2632, 255);
    }

    for &(idx, card) in &layout.browser_cards {
        let Some(browser) = model.detected_browsers.get(idx) else {
            continue;
        };
        let selected = model.selected_browser_index == Some(idx);
        let hovered = state.import_hovered == Some(ImportPageHit::BrowserCard(idx));
        let fill = if selected {
            0x0018_1B2D
        } else if hovered {
            0x001A_1B24
        } else {
            0x0014_1419
        };
        let (border_w, border_col) = if selected {
            (1.75, colors::ACCENT_INDIGO)
        } else if hovered {
            (1.0, 0x003A_3C4E)
        } else {
            (1.0, 0x0025_2530)
        };
        paint_rect_rounded(canvas, card, 12.0, fill, 255);
        stroke_rect_rounded(canvas, card, 12.0, border_w, border_col, 255);

        // Browser icon circle.
        let badge_x = (card.x1 + 32) as f32;
        let badge_y = card.center_y() as f32;
        canvas.fill_circle(badge_x, badge_y, 18.0, browser.accent_rgb, 44);
        canvas.stroke_circle(badge_x, badge_y, 18.0, 1.2, browser.accent_rgb, 190);

        // Selection checkmark pill in top-right corner.
        if selected {
            let chk_x = (card.x2.saturating_sub(18)) as f32;
            let chk_y = (card.y1 + 18) as f32;
            canvas.fill_circle(chk_x, chk_y, 9.0, colors::ACCENT_INDIGO, 255);
            icons::draw_check(canvas, chk_x, chk_y, 0.85, colors::WHITE);
        }
    }

    // Primary "Import from ..." button.
    let imp_hover = layout.import_btn_enabled
        && matches!(
            state.import_hovered,
            Some(ImportPageHit::ImportSelectedBrowser(_))
        );
    let imp_fill = if !layout.import_btn_enabled {
        0x001B_1C24
    } else if imp_hover {
        0x007D_89F8
    } else {
        colors::ACCENT_INDIGO
    };
    paint_rect_rounded(canvas, layout.import_btn, 10.0, imp_fill, 255);
    if layout.import_btn_enabled {
        icons::draw_key_import(
            canvas,
            (layout.import_btn.x1 + 24) as f32,
            layout.import_btn.center_y() as f32,
            colors::WHITE,
        );
    } else {
        stroke_rect_rounded(canvas, layout.import_btn, 10.0, 1.0, 0x002B_2C38, 255);
    }

    // Secondary "Import from CSV File..." button.
    let csv_hover = state.import_hovered == Some(ImportPageHit::ImportCsv);
    paint_rect_rounded(
        canvas,
        layout.csv_btn,
        10.0,
        if csv_hover { 0x0025_2634 } else { 0x001A_1B24 },
        255,
    );
    stroke_rect_rounded(canvas, layout.csv_btn, 10.0, 1.0, 0x0033_3547, 255);
    icons::draw_upload_file(
        canvas,
        (layout.csv_btn.x1 + 22) as f32,
        layout.csv_btn.center_y() as f32,
        colors::TEXT_SECONDARY,
    );

    // Saved passwords header controls.
    let reveal_hover = state.import_hovered == Some(ImportPageHit::ToggleRevealPasswords);
    paint_rect_rounded(
        canvas,
        layout.toggle_reveal_btn,
        8.0,
        if reveal_hover {
            0x0025_2634
        } else {
            0x0018_1820
        },
        255,
    );
    stroke_rect_rounded(canvas, layout.toggle_reveal_btn, 8.0, 1.0, 0x002C_2D3A, 255);
    icons::draw_eye(
        canvas,
        (layout.toggle_reveal_btn.x1 + 18) as f32,
        layout.toggle_reveal_btn.center_y() as f32,
        model.reveal_passwords,
        colors::TEXT_SECONDARY,
    );

    if let Some(clear_rect) = layout.clear_btn {
        let clear_hover = state.import_hovered == Some(ImportPageHit::ClearAllPasswords);
        paint_rect_rounded(
            canvas,
            clear_rect,
            8.0,
            if clear_hover {
                0x002E_1D21
            } else {
                0x001C_181C
            },
            255,
        );
        stroke_rect_rounded(canvas, clear_rect, 8.0, 1.0, 0x003D_282D, 255);
    }

    if model.saved_passwords.is_empty() {
        let empty_y1 = if layout.content_w < 440 {
            layout.toggle_reveal_btn.y2.saturating_add(12)
        } else {
            layout.saved_heading_y.saturating_add(36)
        };
        let empty_saved = RectPx::new(
            layout.left,
            empty_y1,
            layout.right,
            empty_y1.saturating_add(64),
        );
        paint_rect_rounded(canvas, empty_saved, 10.0, 0x0012_1217, 255);
        stroke_rect_rounded(canvas, empty_saved, 10.0, 1.0, 0x0023_232C, 255);
    } else {
        for &(id, row_rect, del_rect) in &layout.password_rows {
            if !is_visible(row_rect.y1, row_rect.y2, scroll_y, view_h) {
                continue;
            }
            paint_rect_rounded(canvas, row_rect, 10.0, 0x0013_1419, 255);
            stroke_rect_rounded(canvas, row_rect, 10.0, 1.0, 0x0023_242E, 255);
            let del_hover = state.import_hovered == Some(ImportPageHit::DeletePassword(id));
            if del_hover {
                canvas.fill_circle(
                    del_rect.center_x() as f32,
                    del_rect.center_y() as f32,
                    11.0,
                    colors::WHITE,
                    colors::CLOSE_TAB_HOVER_ALPHA,
                );
            }
            icons::draw_close(
                canvas,
                del_rect.center_x() as f32,
                del_rect.center_y() as f32,
                4.2,
                1.35,
                if del_hover {
                    colors::TEXT_PRIMARY
                } else {
                    colors::ICON_MUTED
                },
            );
        }
    }
}

#[allow(clippy::too_many_lines)]
fn paint_import_texts(
    dc: HDC,
    state: &SharedWindowState,
    model: &NativeHomeModel,
    layout: &ImportPageLayout,
    dpi: u32,
    scroll_y: u32,
    view_h: u32,
) {
    let sc = |v: u32| to_i32(scale_px_for_dpi(v, dpi)).unwrap_or(0);
    let old_font = if state.ui_font.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `state.ui_font` is valid for the window lifetime.
        unsafe { SelectObject(dc, state.ui_font.cast()) }
    };

    // Hero text.
    let narrow = layout.content_w < 540;
    draw_text_rect(
        dc,
        "Bring your passwords & logins to Petal",
        sc(layout.hero_rect.x1 + 74),
        sc(layout.hero_rect.y1 + 16),
        sc(layout.rescan_btn.x1.saturating_sub(12)),
        sc(layout.hero_rect.y1 + 42),
        color_from_u32(colors::TEXT_PRIMARY),
        DT_LEFT_ELLIPSIS,
    );
    if !state.small_font.is_null() {
        unsafe { SelectObject(dc, state.small_font.cast()) };
    }
    let subtitle_top = if narrow {
        layout.hero_rect.y1 + 54
    } else {
        layout.hero_rect.y1 + 44
    };
    let subtitle_right = if narrow {
        layout.hero_rect.x2.saturating_sub(18)
    } else {
        layout.rescan_btn.x1.saturating_sub(12)
    };
    draw_text_rect(
        dc,
        "Pick a browser installed on this computer to import saved logins. Everything stays offline on your device.",
        sc(layout.hero_rect.x1 + 74),
        sc(subtitle_top),
        sc(subtitle_right),
        sc(layout.hero_rect.y2.saturating_sub(10)),
        color_from_u32(colors::TEXT_SECONDARY),
        DT_WORDBREAK_NOPREFIX,
    );
    draw_text_rect(
        dc,
        "Rescan",
        sc(layout.rescan_btn.x1),
        sc(layout.rescan_btn.y1),
        sc(layout.rescan_btn.x2),
        sc(layout.rescan_btn.y2),
        color_from_u32(colors::TEXT_PRIMARY),
        DT_CENTER_VCENTER,
    );

    // Feedback banner text.
    if let (Some(fb_rect), Some(fb)) = (layout.feedback_rect, &model.import_feedback) {
        if !state.ui_font.is_null() {
            unsafe { SelectObject(dc, state.ui_font.cast()) };
        }
        draw_text_rect(
            dc,
            &fb.title,
            sc(fb_rect.x1 + 48),
            sc(fb_rect.y1 + 10),
            sc(fb_rect.x2.saturating_sub(16)),
            sc(fb_rect.y1 + 34),
            color_from_u32(colors::TEXT_PRIMARY),
            DT_LEFT_ELLIPSIS,
        );
        if !state.small_font.is_null() {
            unsafe { SelectObject(dc, state.small_font.cast()) };
        }
        draw_text_rect(
            dc,
            &fb.detail,
            sc(fb_rect.x1 + 48),
            sc(fb_rect.y1 + 34),
            sc(fb_rect.x2.saturating_sub(16)),
            sc(fb_rect.y2.saturating_sub(8)),
            color_from_u32(colors::TEXT_SECONDARY),
            DT_WORDBREAK_NOPREFIX,
        );
    }

    // Section heading: Detected browsers.
    if !state.ui_font.is_null() {
        unsafe { SelectObject(dc, state.ui_font.cast()) };
    }
    let browsers_title = if model.detected_browsers.is_empty() {
        "Detected browsers on your computer".to_owned()
    } else {
        format!(
            "Step 1 · Choose a browser ({} detected)",
            model.detected_browsers.len()
        )
    };
    draw_text_rect(
        dc,
        &browsers_title,
        sc(layout.left),
        sc(layout.browsers_heading_y),
        sc(layout.right),
        sc(layout.browsers_heading_y + 24),
        color_from_u32(colors::TEXT_PRIMARY),
        DT_LEFT_ELLIPSIS,
    );

    if let Some(empty_rect) = layout.empty_browsers_rect {
        if !state.small_font.is_null() {
            unsafe { SelectObject(dc, state.small_font.cast()) };
        }
        draw_text_rect(
            dc,
            "No other browsers with saved logins were found automatically. You can still import any Chrome, Edge, Firefox, or password manager CSV file below!",
            sc(empty_rect.x1 + 18),
            sc(empty_rect.y1 + 12),
            sc(empty_rect.x2.saturating_sub(18)),
            sc(empty_rect.y2.saturating_sub(12)),
            color_from_u32(colors::TEXT_SECONDARY),
            DT_WORDBREAK_NOPREFIX,
        );
    }

    // Browser card labels.
    for &(idx, card) in &layout.browser_cards {
        let Some(browser) = model.detected_browsers.get(idx) else {
            continue;
        };
        if !state.ui_font.is_null() {
            unsafe { SelectObject(dc, state.ui_font.cast()) };
        }
        // Monogram letter inside badge circle.
        draw_text_rect(
            dc,
            browser.kind.badge_letter(),
            sc(card.x1 + 14),
            sc(card.y1 + 16),
            sc(card.x1 + 50),
            sc(card.y2.saturating_sub(16)),
            color_from_u32(browser.accent_rgb),
            DT_CENTER_VCENTER,
        );

        let text_left = sc(card.x1 + 58);
        let text_right = sc(card.x2.saturating_sub(32));
        draw_text_rect(
            dc,
            &browser.name,
            text_left,
            sc(card.y1 + 14),
            text_right,
            sc(card.y1 + 36),
            color_from_u32(colors::TEXT_PRIMARY),
            DT_LEFT_ELLIPSIS,
        );
        if !state.small_font.is_null() {
            unsafe { SelectObject(dc, state.small_font.cast()) };
        }
        let profile_line = if browser.profile_label.is_empty() {
            browser.status_hint.clone()
        } else {
            format!("{} · {}", browser.profile_label, browser.status_hint)
        };
        let hint_color = if browser.detected_logins_hint.is_some_and(|n| n > 0) {
            colors::AUDIO_PLAYING
        } else {
            colors::TEXT_SECONDARY
        };
        draw_text_rect(
            dc,
            &profile_line,
            text_left,
            sc(card.y1 + 40),
            sc(card.x2.saturating_sub(12)),
            sc(card.y1 + 66),
            color_from_u32(hint_color),
            DT_LEFT_ELLIPSIS,
        );
    }

    // Action button labels.
    if !state.ui_font.is_null() {
        unsafe { SelectObject(dc, state.ui_font.cast()) };
    }
    let cta_label = model
        .selected_browser_index
        .and_then(|idx| model.detected_browsers.get(idx))
        .map_or_else(
            || "Select a browser above".to_owned(),
            |b| format!("Import from {}", b.name),
        );
    draw_text_rect(
        dc,
        &cta_label,
        sc(if layout.import_btn_enabled {
            layout.import_btn.x1 + 40
        } else {
            layout.import_btn.x1 + 14
        }),
        sc(layout.import_btn.y1),
        sc(layout.import_btn.x2.saturating_sub(14)),
        sc(layout.import_btn.y2),
        color_from_u32(if layout.import_btn_enabled {
            colors::WHITE
        } else {
            colors::ICON_MUTED
        }),
        if layout.import_btn_enabled {
            DT_LEFT_ELLIPSIS
        } else {
            DT_CENTER_VCENTER
        },
    );
    draw_text_rect(
        dc,
        "Import from CSV File...",
        sc(layout.csv_btn.x1 + 38),
        sc(layout.csv_btn.y1),
        sc(layout.csv_btn.x2.saturating_sub(12)),
        sc(layout.csv_btn.y2),
        color_from_u32(colors::TEXT_PRIMARY),
        DT_LEFT_ELLIPSIS,
    );

    // Saved passwords section header & buttons.
    let saved_heading = format!("Saved Logins ({})", model.saved_passwords.len());
    let heading_right = if layout.content_w < 440 {
        layout.right
    } else {
        layout.toggle_reveal_btn.x1.saturating_sub(12)
    };
    draw_text_rect(
        dc,
        &saved_heading,
        sc(layout.left),
        sc(layout.saved_heading_y),
        sc(heading_right),
        sc(layout.saved_heading_y + 26),
        color_from_u32(colors::TEXT_PRIMARY),
        DT_LEFT_ELLIPSIS,
    );
    if !state.small_font.is_null() {
        unsafe { SelectObject(dc, state.small_font.cast()) };
    }
    draw_text_rect(
        dc,
        if model.reveal_passwords {
            "Hide Passwords"
        } else {
            "Show Passwords"
        },
        sc(layout.toggle_reveal_btn.x1 + 30),
        sc(layout.toggle_reveal_btn.y1),
        sc(layout.toggle_reveal_btn.x2.saturating_sub(8)),
        sc(layout.toggle_reveal_btn.y2),
        color_from_u32(colors::TEXT_SECONDARY),
        DT_LEFT_ELLIPSIS,
    );
    if let Some(clear_rect) = layout.clear_btn {
        draw_text_rect(
            dc,
            "Clear All",
            sc(clear_rect.x1),
            sc(clear_rect.y1),
            sc(clear_rect.x2),
            sc(clear_rect.y2),
            color_from_u32(colors::TEXT_SECONDARY),
            DT_CENTER_VCENTER,
        );
    }

    if model.saved_passwords.is_empty() {
        let empty_y1 = if layout.content_w < 440 {
            layout.toggle_reveal_btn.y2.saturating_add(12)
        } else {
            layout.saved_heading_y.saturating_add(36)
        };
        draw_text_rect(
            dc,
            "No saved logins in Petal yet — select a browser above or import a CSV file to get started.",
            sc(layout.left + 16),
            sc(empty_y1 + 12),
            sc(layout.right.saturating_sub(16)),
            sc(empty_y1 + 58),
            color_from_u32(colors::TEXT_SECONDARY),
            DT_CENTER_WORDBREAK_NOPREFIX,
        );
    } else {
        for (idx, &(_, row_rect, del_rect)) in layout.password_rows.iter().enumerate() {
            if !is_visible(row_rect.y1, row_rect.y2, scroll_y, view_h) {
                continue;
            }
            let Some(item) = model.saved_passwords.get(idx) else {
                continue;
            };
            let host = petal_core::extract_host_from_url(&item.origin_url);
            let site_label = if host.is_empty() {
                item.origin_url.as_str()
            } else {
                host.as_str()
            };
            if !state.ui_font.is_null() {
                unsafe { SelectObject(dc, state.ui_font.cast()) };
            }
            draw_text_rect(
                dc,
                site_label,
                sc(row_rect.x1 + 14),
                sc(row_rect.y1 + 6),
                sc(del_rect.x1.saturating_sub(12)),
                sc(row_rect.y1 + 28),
                color_from_u32(colors::TEXT_PRIMARY),
                DT_LEFT_ELLIPSIS,
            );
            if !state.small_font.is_null() {
                unsafe { SelectObject(dc, state.small_font.cast()) };
            }
            let secret_display = if model.reveal_passwords {
                item.password.as_str()
            } else {
                "••••••••"
            };
            let user_display = if item.username.is_empty() {
                "(no username)"
            } else {
                item.username.as_str()
            };
            let detail = format!(
                "{user_display}  ·  {secret_display}  ·  from {}",
                item.source_browser
            );
            draw_text_rect(
                dc,
                &detail,
                sc(row_rect.x1 + 14),
                sc(row_rect.y1 + 29),
                sc(del_rect.x1.saturating_sub(12)),
                sc(row_rect.y1 + 50),
                color_from_u32(colors::TEXT_SECONDARY),
                DT_LEFT_ELLIPSIS,
            );
        }
    }

    if !old_font.is_null() {
        // SAFETY: Restore previous font on `dc`.
        unsafe { SelectObject(dc, old_font) };
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_rect_rounded(
    canvas: &mut PixelCanvas<'_>,
    rect: RectPx,
    radius: f32,
    rgb: u32,
    alpha: u8,
) {
    canvas.fill_rounded_rect(
        rect.x1 as f32,
        rect.y1 as f32,
        rect.x2 as f32,
        rect.y2 as f32,
        radius,
        rgb,
        alpha,
    );
}

#[allow(clippy::cast_precision_loss)]
fn stroke_rect_rounded(
    canvas: &mut PixelCanvas<'_>,
    rect: RectPx,
    radius: f32,
    stroke_w: f32,
    rgb: u32,
    alpha: u8,
) {
    canvas.stroke_rounded_rect(
        rect.x1 as f32,
        rect.y1 as f32,
        rect.x2 as f32,
        rect.y2 as f32,
        radius,
        stroke_w,
        rgb,
        alpha,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_text_rect(
    dc: HDC,
    text: &str,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    color: COLORREF,
    flags: u32,
) {
    if right <= left || bottom <= top || text.is_empty() {
        return;
    }
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut rect = RECT {
        left,
        top,
        right,
        bottom,
    };
    let len = i32::try_from(wide.len()).unwrap_or(i32::MAX);
    // SAFETY: `wide` is valid UTF-16 for `len` code units and `rect` is a valid stack `RECT`.
    unsafe {
        SetBkMode(dc, i32::from_ne_bytes(TRANSPARENT.to_ne_bytes()));
        SetTextColor(dc, color);
        DrawTextW(dc, wide.as_mut_ptr(), len, &raw mut rect, flags);
    }
}
