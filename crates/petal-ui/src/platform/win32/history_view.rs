//! Flicker-free CPU-rendered native Browsing History surface (`petal://history`, `Ctrl+H`,
//! `0` Blink renderers) matching the Ultra-Dark Obsidian design language of the Password Manager.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr;
use std::time::{SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{COLORREF, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, DrawTextW, GdiFlush, HDC, IntersectClipRect, RGBQUAD,
    RestoreDC, SRCCOPY, SaveDC, SelectObject, SetBkMode, SetTextColor, SetViewportOrgEx,
    TRANSPARENT,
};
use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

use super::{
    ClickAction, DEFAULT_DPI, DT_LEFT_ELLIPSIS, DT_NOPREFIX_FLAG, SharedWindowState,
    chrome_logical_px, color_from_u32, scale_px_for_dpi, to_i32,
};
use crate::UiCommand;
use crate::canvas::PixelCanvas;
use crate::history_layout::{
    HistoryPageHit, HistoryPageLayout, domain_fallback_badge, format_display_url,
};
use crate::icons;
use crate::motion::lerp_rgb;
use crate::theme::{AVATAR_RADIUS_PX, CARD_RADIUS_PX, ROW_ICON_BTN_RADIUS_PX, RectPx, colors};

const DT_CENTER_VCENTER_NOPREFIX: u32 = 0x0000_0025 | DT_NOPREFIX_FLAG;
const DT_RIGHT_VCENTER_NOPREFIX: u32 = 0x0000_0026 | DT_NOPREFIX_FLAG;
const DT_CENTER_WORDBREAK_NOPREFIX: u32 = 0x0000_0811;
const TIME_ZONE_ID_STANDARD: u32 = 1;
const TIME_ZONE_ID_DAYLIGHT: u32 = 2;

/// Returns the current Unix timestamp in seconds.
pub(super) fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// Returns the local Windows timezone offset from UTC in seconds (e.g., `-10800` for UTC-3).
pub(super) fn local_utc_offset_secs() -> i64 {
    // SAFETY: Zero-initializing a plain Win32 POD struct before querying timezone bias.
    let mut tzi: TIME_ZONE_INFORMATION = unsafe { zeroed() };
    // SAFETY: `tzi` is a valid stack buffer owned by this thread.
    let state = unsafe { GetTimeZoneInformation(&raw mut tzi) };
    let extra_bias = match state {
        TIME_ZONE_ID_STANDARD => tzi.StandardBias,
        TIME_ZONE_ID_DAYLIGHT => tzi.DaylightBias,
        _ => 0,
    };
    let total_minutes = i64::from(tzi.Bias).saturating_add(i64::from(extra_bias));
    total_minutes.saturating_mul(-60)
}

/// Computes the current [`HistoryPageLayout`] for `state` at the given logical `chrome_top`.
pub(super) fn compute_history_layout(
    state: &SharedWindowState,
    chrome_top: u32,
) -> HistoryPageLayout {
    HistoryPageLayout::compute(
        state.chrome_width(),
        chrome_top,
        &state.history,
        &state.native_home_search,
        current_unix_secs(),
        local_utc_offset_secs(),
    )
}

/// Computes maximum vertical scroll distance for the timeline area below the sticky header.
pub(super) fn history_max_scroll(state: &SharedWindowState, chrome_top: u32) -> u32 {
    let layout = compute_history_layout(state, 0);
    let view_h = chrome_logical_px(state.client_height_px, state.chrome_scale_dpi)
        .saturating_sub(chrome_top);
    let timeline_view_h = view_h.saturating_sub(layout.header_bottom_y);
    layout.total_timeline_height.saturating_sub(timeline_view_h)
}

/// Hit-tests `(x, y)` in logical window coordinates against the native History page.
pub(super) fn hit_test_history_page(
    state: &SharedWindowState,
    x: u32,
    y: u32,
    chrome_top: u32,
) -> Option<HistoryPageHit> {
    let layout = compute_history_layout(state, chrome_top);
    layout.hit_test(x, y, chrome_top, state.history_scroll_y)
}

/// Handles a primary pointer click inside the native History page and queues [`UiCommand`]s.
pub(super) fn handle_history_page_click(
    state: &mut SharedWindowState,
    x: u32,
    y: u32,
    chrome_top: u32,
) -> ClickAction {
    let layout = compute_history_layout(state, chrome_top);
    let Some(hit) = layout.hit_test(x, y, chrome_top, state.history_scroll_y) else {
        return ClickAction::None;
    };
    match hit {
        HistoryPageHit::ClearHistory => {
            if !state.history.is_empty() {
                state.commands.push_back(UiCommand::ClearHistory);
            }
            ClickAction::None
        }
        HistoryPageHit::ClearSearch | HistoryPageHit::EmptyClearSearch => {
            state.native_home_search.clear();
            state
                .commands
                .push_back(UiCommand::SearchHistory(String::new()));
            ClickAction::ClearHistorySearch(state.history_search_hwnd)
        }
        HistoryPageHit::SearchBox => {
            if state.history_search_hwnd.is_null() {
                ClickAction::None
            } else {
                ClickAction::FocusEdit(state.history_search_hwnd)
            }
        }
        HistoryPageHit::DeleteEntry(idx) => {
            if let Some(item) = state.history.get(idx) {
                state
                    .commands
                    .push_back(UiCommand::DeleteHistoryEntry(item.url.clone()));
            }
            ClickAction::None
        }
        HistoryPageHit::Entry(idx) => {
            if let Some(item) = state.history.get(idx) {
                state
                    .commands
                    .push_back(UiCommand::Navigate(item.url.clone()));
            }
            ClickAction::None
        }
    }
}

/// Paints the entire native History surface below `top` using an off-screen 32bpp DIB.
#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
pub(super) fn paint_native_history_cpu(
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
        let layout = compute_history_layout(state, 0);
        let logical_height = chrome_logical_px(h_u32, dpi);
        let logical_width = chrome_logical_px(w_u32, dpi);
        let scroll_y = state.history_scroll_y;
        let scroll_phys = to_i32(scale_px_for_dpi(scroll_y, dpi)).unwrap_or(0);
        let header_bottom_phys = to_i32(scale_px_for_dpi(layout.header_bottom_y, dpi)).unwrap_or(0);

        // Pass 1: Scrollable timeline vector shapes and favicons.
        {
            let mut canvas = PixelCanvas::new(bits, w_u32, h_u32);
            canvas.clear(colors::NATIVE_HOME_BG);
            canvas.set_transform(scale, scroll_phys);
            paint_timeline_shapes(&mut canvas, state, &layout, scroll_y, logical_height);
        }

        // Pass 2: Scrollable timeline ClearType text, clipped cleanly beneath the sticky header.
        GdiFlush();
        let saved_dc = SaveDC(mem_dc);
        IntersectClipRect(mem_dc, 0, header_bottom_phys, body_w, body_h);
        SetViewportOrgEx(mem_dc, 0, -scroll_phys, ptr::null_mut());
        paint_timeline_texts(mem_dc, state, &layout, dpi, scroll_y, logical_height);
        RestoreDC(mem_dc, saved_dc);

        // Pass 3: Sticky header shapes and optional scrollbar thumb (unshifted).
        GdiFlush();
        {
            let mut canvas = PixelCanvas::new(bits, w_u32, h_u32);
            canvas.set_transform(scale, 0);
            paint_sticky_header_shapes(
                &mut canvas,
                state,
                &layout,
                scroll_y,
                logical_width,
                logical_height,
            );
        }

        // Pass 4: Sticky header ClearType text.
        GdiFlush();
        paint_sticky_header_texts(mem_dc, state, &layout, dpi);

        BitBlt(hdc, 0, top, body_w, body_h, mem_dc, 0, 0, SRCCOPY);

        SelectObject(mem_dc, old_bmp);
        DeleteObject(bitmap.cast());
        DeleteDC(mem_dc);
    }
}

fn is_visible(y1: u32, y2: u32, min_y: u32, max_y: u32) -> bool {
    y2 > min_y && y1 < max_y
}

#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
fn paint_timeline_shapes(
    canvas: &mut PixelCanvas<'_>,
    state: &SharedWindowState,
    layout: &HistoryPageLayout,
    scroll_y: u32,
    view_h: u32,
) {
    let vis_min = scroll_y.saturating_add(layout.header_bottom_y);
    let vis_max = scroll_y.saturating_add(view_h);

    if let Some(empty_card) = layout.empty_card_rect {
        if is_visible(empty_card.y1, empty_card.y2, vis_min, vis_max) {
            paint_rect_rounded(
                canvas,
                empty_card,
                CARD_RADIUS_PX,
                colors::SURFACE_CARD,
                255,
            );
            stroke_rect_rounded(
                canvas,
                empty_card,
                CARD_RADIUS_PX,
                1.0,
                colors::BORDER_SUBTLE,
                255,
            );

            let well_size = 44_u32;
            let wx1 = empty_card.center_x().saturating_sub(well_size / 2);
            let wy1 = empty_card.y1.saturating_add(26);
            let well = RectPx::new(
                wx1,
                wy1,
                wx1.saturating_add(well_size),
                wy1.saturating_add(well_size),
            );
            paint_rect_rounded(canvas, well, 12.0, colors::SURFACE_ELEVATED, 255);
            stroke_rect_rounded(canvas, well, 12.0, 1.0, colors::BORDER_SUBTLE, 255);

            let ic_x = well.center_x() as f32;
            let ic_y = well.center_y() as f32;
            if state.native_home_search.trim().is_empty() {
                icons::draw_history_clock(canvas, ic_x, ic_y, colors::TEXT_MUTED);
            } else {
                icons::draw_search(canvas, ic_x, ic_y, colors::TEXT_MUTED);
            }

            if let Some(btn) = layout.empty_clear_search_btn {
                let hovered = state.history_hovered == Some(HistoryPageHit::EmptyClearSearch);
                let radius = btn.height() as f32 * 0.5;
                paint_rect_rounded(
                    canvas,
                    btn,
                    radius,
                    if hovered {
                        colors::SURFACE_GHOST_HOVER
                    } else {
                        colors::SURFACE_ELEVATED
                    },
                    255,
                );
                stroke_rect_rounded(
                    canvas,
                    btn,
                    radius,
                    1.0,
                    if hovered {
                        colors::BORDER_DEFAULT
                    } else {
                        colors::BORDER_SUBTLE
                    },
                    255,
                );
            }
        }
        return;
    }

    for section in &layout.sections {
        if !is_visible(section.heading_y, section.card_rect.y2, vis_min, vis_max) {
            continue;
        }
        paint_rect_rounded(
            canvas,
            section.card_rect,
            CARD_RADIUS_PX,
            colors::SURFACE_CARD,
            255,
        );
        stroke_rect_rounded(
            canvas,
            section.card_rect,
            CARD_RADIUS_PX,
            1.0,
            colors::BORDER_SUBTLE,
            255,
        );

        for (row_pos, row) in section.rows.iter().enumerate() {
            if !is_visible(row.row_rect.y1, row.row_rect.y2, vis_min, vis_max) {
                continue;
            }
            if row_pos > 0 {
                canvas.h_line(
                    to_i32(row.row_rect.x1.saturating_add(16)).unwrap_or(0),
                    to_i32(row.row_rect.y1).unwrap_or(0),
                    to_i32(row.row_rect.x2.saturating_sub(16)).unwrap_or(0),
                    colors::BORDER_SUBTLE,
                );
            }

            let row_hovered = matches!(
                state.history_hovered,
                Some(HistoryPageHit::Entry(idx) | HistoryPageHit::DeleteEntry(idx))
                    if idx == row.entry_index
            );
            if row_hovered {
                let highlight = RectPx::new(
                    row.row_rect.x1.saturating_add(5),
                    row.row_rect.y1.saturating_add(3),
                    row.row_rect.x2.saturating_sub(5),
                    row.row_rect.y2.saturating_sub(3),
                );
                paint_rect_rounded(canvas, highlight, 9.0, colors::SURFACE_ROW_HOVER, 255);
            }

            if let Some(item) = state.history.get(row.entry_index) {
                paint_row_avatar(canvas, row.avatar_rect, item);
            }

            let del_hovered =
                state.history_hovered == Some(HistoryPageHit::DeleteEntry(row.entry_index));
            if del_hovered {
                paint_rect_rounded(
                    canvas,
                    row.delete_btn,
                    ROW_ICON_BTN_RADIUS_PX,
                    colors::DANGER_ICON_HOVER_BG,
                    255,
                );
                stroke_rect_rounded(
                    canvas,
                    row.delete_btn,
                    ROW_ICON_BTN_RADIUS_PX,
                    1.0,
                    colors::DANGER_GHOST_BORDER,
                    255,
                );
            }
            icons::draw_close(
                canvas,
                row.delete_btn.center_x() as f32,
                row.delete_btn.center_y() as f32,
                4.0,
                1.35,
                if del_hovered {
                    colors::DANGER_GHOST_TEXT_HOVER
                } else if row_hovered {
                    colors::TEXT_SECONDARY
                } else {
                    colors::ICON_MUTED
                },
            );
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_row_avatar(
    canvas: &mut PixelCanvas<'_>,
    avatar_rect: RectPx,
    item: &crate::HistoryViewItem,
) {
    if let Some(favicon) = item.favicon_rgba_16x16.as_deref() {
        paint_rect_rounded(
            canvas,
            avatar_rect,
            AVATAR_RADIUS_PX,
            colors::SURFACE_ELEVATED,
            255,
        );
        stroke_rect_rounded(
            canvas,
            avatar_rect,
            AVATAR_RADIUS_PX,
            1.0,
            colors::BORDER_SUBTLE,
            255,
        );
        let dst_x = to_i32(avatar_rect.x1.saturating_add(7)).unwrap_or(0);
        let dst_y = to_i32(avatar_rect.y1.saturating_add(7)).unwrap_or(0);
        canvas.blit_rgba_16x16(dst_x, dst_y, favicon);
        return;
    }

    if let Some((_initial, hue)) = domain_fallback_badge(&item.url) {
        let base = 0x18_18_22;
        let bg = lerp_rgb(base, hue, 0.16);
        let border = lerp_rgb(base, hue, 0.34);
        paint_rect_rounded(canvas, avatar_rect, AVATAR_RADIUS_PX, bg, 255);
        stroke_rect_rounded(canvas, avatar_rect, AVATAR_RADIUS_PX, 1.0, border, 255);
        return;
    }

    paint_rect_rounded(
        canvas,
        avatar_rect,
        AVATAR_RADIUS_PX,
        colors::SURFACE_ELEVATED,
        255,
    );
    stroke_rect_rounded(
        canvas,
        avatar_rect,
        AVATAR_RADIUS_PX,
        1.0,
        colors::BORDER_SUBTLE,
        255,
    );
    icons::draw_globe(
        canvas,
        avatar_rect.center_x() as f32,
        avatar_rect.center_y() as f32,
        colors::TEXT_MUTED,
    );
}

#[allow(clippy::too_many_lines)]
fn paint_timeline_texts(
    dc: HDC,
    state: &SharedWindowState,
    layout: &HistoryPageLayout,
    dpi: u32,
    scroll_y: u32,
    view_h: u32,
) {
    let sc = |v: u32| to_i32(scale_px_for_dpi(v, dpi)).unwrap_or(0);
    let vis_min = scroll_y.saturating_add(layout.header_bottom_y);
    let vis_max = scroll_y.saturating_add(view_h);
    let primary_font = if state.semibold_font.is_null() {
        state.ui_font
    } else {
        state.semibold_font
    };
    let old_font = if primary_font.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `primary_font` is valid for the window lifetime.
        unsafe { SelectObject(dc, primary_font.cast()) }
    };

    if let Some(empty_card) = layout.empty_card_rect {
        if is_visible(empty_card.y1, empty_card.y2, vis_min, vis_max) {
            let query = state.native_home_search.trim();
            let (title, detail) = if query.is_empty() {
                (
                    "No browsing history yet".to_owned(),
                    "Pages you visit in Petal will appear here, stored locally on your device."
                        .to_owned(),
                )
            } else {
                (
                    "No matching history".to_owned(),
                    format!(
                        "No pages matched \"{query}\". Try another keyword or clear your search."
                    ),
                )
            };
            draw_text_rect(
                dc,
                &title,
                sc(empty_card.x1.saturating_add(24)),
                sc(empty_card.y1.saturating_add(82)),
                sc(empty_card.x2.saturating_sub(24)),
                sc(empty_card.y1.saturating_add(106)),
                color_from_u32(colors::TEXT_PRIMARY),
                DT_CENTER_VCENTER_NOPREFIX,
            );
            if !state.small_font.is_null() {
                unsafe { SelectObject(dc, state.small_font.cast()) };
            }
            let detail_bottom = layout.empty_clear_search_btn.map_or_else(
                || empty_card.y2.saturating_sub(20),
                |b| b.y1.saturating_sub(10),
            );
            draw_text_rect(
                dc,
                &detail,
                sc(empty_card.x1.saturating_add(36)),
                sc(empty_card.y1.saturating_add(108)),
                sc(empty_card.x2.saturating_sub(36)),
                sc(detail_bottom),
                color_from_u32(colors::TEXT_MUTED),
                DT_CENTER_WORDBREAK_NOPREFIX,
            );
            if let Some(btn) = layout.empty_clear_search_btn {
                let hovered = state.history_hovered == Some(HistoryPageHit::EmptyClearSearch);
                draw_text_rect(
                    dc,
                    "Clear search",
                    sc(btn.x1),
                    sc(btn.y1),
                    sc(btn.x2),
                    sc(btn.y2),
                    color_from_u32(if hovered {
                        colors::TEXT_PRIMARY
                    } else {
                        colors::TEXT_SECONDARY
                    }),
                    DT_CENTER_VCENTER_NOPREFIX,
                );
            }
        }
    } else {
        for section in &layout.sections {
            if !is_visible(section.heading_y, section.card_rect.y2, vis_min, vis_max) {
                continue;
            }
            if !primary_font.is_null() {
                unsafe { SelectObject(dc, primary_font.cast()) };
            }
            let section_heading = if section.count == 1 {
                format!("{}  ·  1 visit", section.label)
            } else {
                format!("{}  ·  {} visits", section.label, section.count)
            };
            draw_text_rect(
                dc,
                &section_heading,
                sc(layout.left.saturating_add(4)),
                sc(section.heading_y),
                sc(layout.right),
                sc(section.heading_y.saturating_add(22)),
                color_from_u32(colors::TEXT_SECONDARY),
                DT_LEFT_ELLIPSIS,
            );

            for row in &section.rows {
                if !is_visible(row.row_rect.y1, row.row_rect.y2, vis_min, vis_max) {
                    continue;
                }
                let Some(item) = state.history.get(row.entry_index) else {
                    continue;
                };

                // Domain-initial monogram inside fallback avatar well when no favicon is present.
                if item.favicon_rgba_16x16.is_none()
                    && let Some((initial, hue)) = domain_fallback_badge(&item.url)
                {
                    if !primary_font.is_null() {
                        unsafe { SelectObject(dc, primary_font.cast()) };
                    }
                    let mut buf = [0_u8; 4];
                    let letter = initial.encode_utf8(&mut buf);
                    let ink = lerp_rgb(hue, colors::WHITE, 0.30);
                    draw_text_rect(
                        dc,
                        letter,
                        sc(row.avatar_rect.x1),
                        sc(row.avatar_rect.y1),
                        sc(row.avatar_rect.x2),
                        sc(row.avatar_rect.y2),
                        color_from_u32(ink),
                        DT_CENTER_VCENTER_NOPREFIX,
                    );
                }

                // Primary page title (or display URL fallback when untitled).
                if !primary_font.is_null() {
                    unsafe { SelectObject(dc, primary_font.cast()) };
                }
                let display_url = format_display_url(&item.url);
                let title_text = if item.title.trim().is_empty() {
                    display_url.as_str()
                } else {
                    item.title.as_str()
                };
                draw_text_rect(
                    dc,
                    title_text,
                    sc(row.text_x1),
                    sc(row.row_rect.y1.saturating_add(8)),
                    sc(row.text_x2),
                    sc(row.row_rect.y1.saturating_add(30)),
                    color_from_u32(colors::TEXT_PRIMARY),
                    DT_LEFT_ELLIPSIS,
                );

                // Muted single-line domain/URL subtitle + right-aligned local timestamp.
                if !state.small_font.is_null() {
                    unsafe { SelectObject(dc, state.small_font.cast()) };
                }
                draw_text_rect(
                    dc,
                    &display_url,
                    sc(row.text_x1),
                    sc(row.row_rect.y1.saturating_add(31)),
                    sc(row.text_x2),
                    sc(row.row_rect.y1.saturating_add(50)),
                    color_from_u32(colors::TEXT_MUTED),
                    DT_LEFT_ELLIPSIS,
                );
                if row.time_rect.width() > 0 {
                    draw_text_rect(
                        dc,
                        &row.time_label,
                        sc(row.time_rect.x1),
                        sc(row.time_rect.y1),
                        sc(row.time_rect.x2),
                        sc(row.time_rect.y2),
                        color_from_u32(colors::TEXT_MUTED),
                        DT_RIGHT_VCENTER_NOPREFIX,
                    );
                }
            }
        }
    }

    // Quiet local-only footer caption with low-contrast zero-renderer indicator.
    if is_visible(
        layout.footer_y,
        layout.footer_y.saturating_add(24),
        vis_min,
        vis_max,
    ) {
        if !state.small_font.is_null() {
            unsafe { SelectObject(dc, state.small_font.cast()) };
        }
        draw_text_rect(
            dc,
            "Stored locally on this device  ·  0 Blink Renderers",
            sc(layout.left),
            sc(layout.footer_y),
            sc(layout.right),
            sc(layout.footer_y.saturating_add(22)),
            color_from_u32(colors::TEXT_MUTED),
            DT_CENTER_VCENTER_NOPREFIX,
        );
    }

    if !old_font.is_null() {
        // SAFETY: Restore previous font on `dc`.
        unsafe { SelectObject(dc, old_font) };
    }
}

#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
fn paint_sticky_header_shapes(
    canvas: &mut PixelCanvas<'_>,
    state: &SharedWindowState,
    layout: &HistoryPageLayout,
    scroll_y: u32,
    view_w: u32,
    view_h: u32,
) {
    // Opaque sticky header backdrop occluding scrolled cards cleanly.
    canvas.fill_rect(
        0,
        0,
        to_i32(view_w).unwrap_or(0),
        to_i32(layout.header_bottom_y).unwrap_or(0),
        colors::NATIVE_HOME_BG,
    );
    if scroll_y > 0 {
        canvas.h_line(
            0,
            to_i32(layout.header_bottom_y.saturating_sub(1)).unwrap_or(0),
            to_i32(view_w).unwrap_or(0),
            colors::BORDER_SUBTLE,
        );
    }

    // Count pill next to "History".
    let count_rad = layout.count_pill_rect.height() as f32 * 0.5;
    paint_rect_rounded(
        canvas,
        layout.count_pill_rect,
        count_rad,
        colors::SURFACE_ELEVATED,
        255,
    );
    stroke_rect_rounded(
        canvas,
        layout.count_pill_rect,
        count_rad,
        1.0,
        colors::BORDER_SUBTLE,
        255,
    );

    // Subtle low-contrast "0 Blink Renderers" pill badge (moved out of primary heading).
    if let Some(status_rect) = layout.status_pill_rect {
        let status_rad = status_rect.height() as f32 * 0.5;
        paint_rect_rounded(canvas, status_rect, status_rad, colors::SURFACE_CARD, 255);
        stroke_rect_rounded(
            canvas,
            status_rect,
            status_rad,
            1.0,
            colors::BORDER_SUBTLE,
            255,
        );
    }

    // Destructive "Clear History" pill button (.btn--danger-ghost parity).
    if let Some(clear_rect) = layout.clear_btn {
        let clear_hover = state.history_hovered == Some(HistoryPageHit::ClearHistory);
        let clear_rad = clear_rect.height() as f32 * 0.5;
        paint_rect_rounded(
            canvas,
            clear_rect,
            clear_rad,
            if clear_hover {
                colors::DANGER_GHOST_BG_HOVER
            } else {
                colors::DANGER_GHOST_BG
            },
            255,
        );
        stroke_rect_rounded(
            canvas,
            clear_rect,
            clear_rad,
            1.0,
            if clear_hover {
                colors::DANGER_GHOST_BORDER_HOVER
            } else {
                colors::DANGER_GHOST_BORDER
            },
            255,
        );
    }

    // Rounded pill search container matching Password Manager .search-box.
    let search_rad = layout.search_rect.height() as f32 * 0.5;
    let search_hovered = matches!(
        state.history_hovered,
        Some(HistoryPageHit::SearchBox | HistoryPageHit::ClearSearch)
    );
    paint_rect_rounded(
        canvas,
        layout.search_rect,
        search_rad,
        colors::OMNIBOX_FILL,
        255,
    );
    let (border_w, border_col) = if state.history_search_focused {
        (1.5, colors::OMNIBOX_BORDER_FOCUSED)
    } else if search_hovered {
        (1.0, colors::BORDER_STRONG)
    } else {
        (1.0, colors::BORDER_DEFAULT)
    };
    stroke_rect_rounded(
        canvas,
        layout.search_rect,
        search_rad,
        border_w,
        border_col,
        255,
    );
    icons::draw_search(
        canvas,
        layout.search_icon_cx as f32,
        layout.search_rect.center_y() as f32,
        if state.history_search_focused {
            colors::TEXT_PRIMARY
        } else {
            colors::TEXT_MUTED
        },
    );

    if let Some(clear_search_rect) = layout.search_clear_btn {
        let hovered = state.history_hovered == Some(HistoryPageHit::ClearSearch);
        if hovered {
            canvas.fill_circle(
                clear_search_rect.center_x() as f32,
                clear_search_rect.center_y() as f32,
                11.0,
                colors::SURFACE_GHOST_HOVER,
                255,
            );
        }
        icons::draw_close(
            canvas,
            clear_search_rect.center_x() as f32,
            clear_search_rect.center_y() as f32,
            3.8,
            1.35,
            if hovered {
                colors::TEXT_PRIMARY
            } else {
                colors::TEXT_MUTED
            },
        );
    }

    // Minimalist scrollbar thumb when timeline content overflows the visible viewport.
    let timeline_view_h = view_h.saturating_sub(layout.header_bottom_y);
    if layout.total_timeline_height > timeline_view_h && timeline_view_h > 40 {
        let track_top = layout.header_bottom_y.saturating_add(8);
        let track_h = timeline_view_h.saturating_sub(16);
        let thumb_h = ((u64::from(track_h) * u64::from(timeline_view_h))
            / u64::from(layout.total_timeline_height))
        .clamp(28, u64::from(track_h));
        let max_scroll = layout.total_timeline_height.saturating_sub(timeline_view_h);
        let thumb_travel = u64::from(track_h).saturating_sub(thumb_h);
        let thumb_offset = if max_scroll > 0 {
            (u64::from(scroll_y.min(max_scroll)) * thumb_travel) / u64::from(max_scroll)
        } else {
            0
        };
        let ty1 = track_top.saturating_add(u32::try_from(thumb_offset).unwrap_or(0));
        let ty2 = ty1.saturating_add(u32::try_from(thumb_h).unwrap_or(28));
        let tx2 = view_w.saturating_sub(4);
        let tx1 = tx2.saturating_sub(5);
        paint_rect_rounded(
            canvas,
            RectPx::new(tx1, ty1, tx2, ty2),
            2.5,
            colors::BORDER_STRONG,
            180,
        );
    }
}

fn paint_sticky_header_texts(
    dc: HDC,
    state: &SharedWindowState,
    layout: &HistoryPageLayout,
    dpi: u32,
) {
    let sc = |v: u32| to_i32(scale_px_for_dpi(v, dpi)).unwrap_or(0);
    let heading_font = if state.title_font.is_null() {
        state.ui_font
    } else {
        state.title_font
    };
    let old_font = if heading_font.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `heading_font` is valid for the window lifetime.
        unsafe { SelectObject(dc, heading_font.cast()) }
    };

    draw_text_rect(
        dc,
        "History",
        sc(layout.title_rect.x1),
        sc(layout.title_rect.y1),
        sc(layout.title_rect.x2),
        sc(layout.title_rect.y2),
        color_from_u32(colors::TEXT_PRIMARY),
        DT_LEFT_ELLIPSIS,
    );

    if !state.small_font.is_null() {
        unsafe { SelectObject(dc, state.small_font.cast()) };
    }
    let count_text = state.history.len().to_string();
    draw_text_rect(
        dc,
        &count_text,
        sc(layout.count_pill_rect.x1),
        sc(layout.count_pill_rect.y1),
        sc(layout.count_pill_rect.x2),
        sc(layout.count_pill_rect.y2),
        color_from_u32(colors::TEXT_SECONDARY),
        DT_CENTER_VCENTER_NOPREFIX,
    );

    if let Some(status_rect) = layout.status_pill_rect {
        draw_text_rect(
            dc,
            "0 Blink Renderers",
            sc(status_rect.x1),
            sc(status_rect.y1),
            sc(status_rect.x2),
            sc(status_rect.y2),
            color_from_u32(colors::TEXT_MUTED),
            DT_CENTER_VCENTER_NOPREFIX,
        );
    }

    if let Some(clear_rect) = layout.clear_btn {
        let clear_hover = state.history_hovered == Some(HistoryPageHit::ClearHistory);
        draw_text_rect(
            dc,
            "Clear History",
            sc(clear_rect.x1),
            sc(clear_rect.y1),
            sc(clear_rect.x2),
            sc(clear_rect.y2),
            color_from_u32(if clear_hover {
                colors::DANGER_GHOST_TEXT_HOVER
            } else {
                colors::DANGER_GHOST_TEXT
            }),
            DT_CENTER_VCENTER_NOPREFIX,
        );
    }

    // Headless / test fallback when no native Win32 child EDIT control is attached.
    if state.history_search_hwnd.is_null() {
        if !state.ui_font.is_null() {
            unsafe { SelectObject(dc, state.ui_font.cast()) };
        }
        let (text, color) = if state.native_home_search.is_empty() {
            ("Search history...", color_from_u32(colors::TEXT_MUTED))
        } else {
            (
                state.native_home_search.as_str(),
                color_from_u32(colors::TEXT_PRIMARY),
            )
        };
        draw_text_rect(
            dc,
            text,
            sc(layout.search_edit_rect.x1),
            sc(layout.search_rect.y1),
            sc(layout.search_edit_rect.x2),
            sc(layout.search_rect.y2),
            color,
            DT_LEFT_ELLIPSIS,
        );
    }

    if !old_font.is_null() {
        // SAFETY: Restore previous font on `dc`.
        unsafe { SelectObject(dc, old_font) };
    }
}

#[allow(clippy::cast_precision_loss)]
pub(super) fn paint_rect_rounded(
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
pub(super) fn stroke_rect_rounded(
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
pub(super) fn draw_text_rect(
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
