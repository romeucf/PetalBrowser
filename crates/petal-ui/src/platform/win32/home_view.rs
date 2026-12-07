//! Flicker-free CPU-rendered native New Tab / Home page (`petal://home`, `0` Blink renderers)
//! matching the Ultra-Dark Obsidian design language of Petal's Password Manager and History views.
//!
//! Renders the transparent Petal brand lockup, elevated Hero Search Bar with focus halo,
//! Speed Dial pinned tiles grid (with hover `⋯`, drag-reorder indicator, and `+ Add shortcut`),
//! optional Most Visited suggestions, Quick Access internal-page pill strip, minimal Clock/Greeting,
//! bottom-right Customize drawer, Add/Edit Shortcut modal, and non-blocking Undo/Copy toast.

use std::ffi::c_void;
use std::mem::size_of;
use std::path::PathBuf;
use std::ptr;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{GlobalFree, HWND};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, HDC, IntersectClipRect, RGBQUAD, RestoreDC,
    SRCCOPY, SaveDC, SelectObject, SetViewportOrgEx,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};

use super::history_view::{draw_text_rect, paint_rect_rounded, stroke_rect_rounded};
use super::{
    DEFAULT_DPI, DT_LEFT_ELLIPSIS, DT_NOPREFIX_FLAG, SharedWindowState, chrome_logical_px,
    color_from_u32, scale_px_for_dpi, to_i32, to_wide_null,
};
use super::{branding, home_clock};
use crate::canvas::PixelCanvas;
use crate::history_layout::{domain_fallback_badge, format_display_url};
use crate::home_layout::{
    HomeFocusTarget, HomeOverlayKind, HomePageHit, HomePageLayout, QuickAccessKind,
};
use crate::icons;
use crate::motion::{AnimatedFloat, EaseCurve, durations, lerp_f32, lerp_rgb, lerp_u8};
use crate::ntp_state::{
    AmbientPreset, HomeGradient, MAX_WALLPAPER_SCRIM_PCT, MIN_WALLPAPER_SCRIM_PCT,
    NewTabBackground, WallpaperTexture,
};
use crate::theme::{AVATAR_RADIUS_PX, MODAL_RADIUS_PX, RectPx, TILE_CARD_RADIUS_PX, colors};

const DT_CENTER_VCENTER_ELLIPSIS_NOPREFIX: u32 = 0x0000_8025 | DT_NOPREFIX_FLAG;
const DT_CENTER_VCENTER_NOPREFIX: u32 = 0x0000_0025 | DT_NOPREFIX_FLAG;
const DT_RIGHT_VCENTER_NOPREFIX: u32 = 0x0000_0026 | DT_NOPREFIX_FLAG;
const CF_UNICODETEXT: u32 = 13;
const TOAST_LIFETIME: Duration = Duration::from_secs(6);

/// Active modal input field receiving keyboard focus inside the Add/Edit Shortcut modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum ShortcutModalField {
    #[default]
    Name,
    Url,
}

/// Interactive state for the Password Manager-styled Add/Edit Shortcut modal.
#[derive(Debug, Clone, Default)]
pub(super) struct ShortcutModalState {
    /// `None` when adding a new shortcut; `Some(index)` when editing an existing tile.
    pub(super) editing_index: Option<usize>,
    /// Inline rose validation error message (e.g., invalid URL).
    pub(super) error: Option<String>,
    /// Which child `EDIT` input currently has focus.
    pub(super) focused_field: ShortcutModalField,
}

/// Interactive drag-and-drop reorder state for Speed Dial tiles.
#[derive(Debug, Clone, Copy)]
pub(super) struct TileDragState {
    pub(super) source_index: usize,
    pub(super) start_x: u32,
    pub(super) start_y: u32,
    pub(super) current_x: u32,
    pub(super) current_y: u32,
    pub(super) active: bool,
    pub(super) target_index: usize,
}

/// Ephemeral non-blocking bottom toast banner (`URL copied` or `Shortcut removed — Undo`).
#[derive(Debug, Clone)]
pub(super) struct HomeToast {
    pub(super) message: String,
    pub(super) has_undo: bool,
    pub(super) expires_at: Instant,
}

/// Smooth 60fps micro-interaction animations for the native New Tab surface.
pub(super) struct HomeMotion {
    pub(super) enabled: bool,
    search_focus: AnimatedFloat,
    search_hover: AnimatedFloat,
    search_submit_hover: AnimatedFloat,
    hovered_tile: Option<usize>,
    tile_hovers: Vec<(usize, AnimatedFloat)>,
}

impl HomeMotion {
    pub(super) const fn new(enabled: bool) -> Self {
        Self {
            enabled,
            search_focus: AnimatedFloat::new(0.0),
            search_hover: AnimatedFloat::new(0.0),
            search_submit_hover: AnimatedFloat::new(0.0),
            hovered_tile: None,
            tile_hovers: Vec::new(),
        }
    }

    pub(super) fn set_search_focused(&mut self, focused: bool, now: Instant) {
        self.search_focus.animate_to(
            if focused { 1.0 } else { 0.0 },
            now,
            durations::FAST,
            EaseCurve::OutExpo,
            self.enabled,
        );
    }

    pub(super) fn set_hovered(&mut self, hit: Option<HomePageHit>, now: Instant) {
        let search_hov = is_search_hit(hit);
        self.search_hover.animate_to(
            if search_hov { 1.0 } else { 0.0 },
            now,
            durations::INSTANT,
            EaseCurve::Standard,
            self.enabled,
        );
        self.search_submit_hover.animate_to(
            if hit == Some(HomePageHit::SubmitSearch) {
                1.0
            } else {
                0.0
            },
            now,
            durations::INSTANT,
            EaseCurve::Standard,
            self.enabled,
        );

        let next_tile = match hit {
            Some(HomePageHit::PinnedTile(i) | HomePageHit::PinnedTileMenu(i)) => Some(i),
            _ => None,
        };
        if self.hovered_tile != next_tile {
            if let Some(prev) = self.hovered_tile {
                self.animate_tile(prev, 0.0, now, durations::FAST, EaseCurve::Standard);
            }
            if let Some(next) = next_tile {
                self.animate_tile(next, 1.0, now, durations::INSTANT, EaseCurve::OutExpo);
            }
            self.hovered_tile = next_tile;
        }
    }

    fn animate_tile(
        &mut self,
        index: usize,
        target: f32,
        now: Instant,
        duration: Duration,
        curve: EaseCurve,
    ) {
        if let Some((_, anim)) = self.tile_hovers.iter_mut().find(|(i, _)| *i == index) {
            anim.animate_to(target, now, duration, curve, self.enabled);
        } else {
            let mut anim = AnimatedFloat::new(1.0 - target);
            anim.animate_to(target, now, duration, curve, self.enabled);
            self.tile_hovers.push((index, anim));
        }
    }

    pub(super) fn tile_hover_t(
        &self,
        index: usize,
        hovered: Option<HomePageHit>,
        now: Instant,
    ) -> f32 {
        if let Some((_, anim)) = self.tile_hovers.iter().find(|(i, _)| *i == index) {
            return anim.value(now);
        }
        if matches!(
            hovered,
            Some(HomePageHit::PinnedTile(i) | HomePageHit::PinnedTileMenu(i)) if i == index
        ) {
            1.0
        } else {
            0.0
        }
    }

    pub(super) fn search_focus_t(&self, focused: bool, now: Instant) -> f32 {
        if self.search_focus.is_active() {
            self.search_focus.value(now)
        } else if focused {
            1.0
        } else {
            0.0
        }
    }

    pub(super) fn search_hover_t(&self, hovered: Option<HomePageHit>, now: Instant) -> f32 {
        if self.search_hover.is_active() {
            self.search_hover.value(now)
        } else if is_search_hit(hovered) {
            1.0
        } else {
            0.0
        }
    }

    pub(super) fn advance(&mut self, now: Instant) {
        self.search_focus.advance(now);
        self.search_hover.advance(now);
        self.search_submit_hover.advance(now);
        for (_, anim) in &mut self.tile_hovers {
            anim.advance(now);
        }
        self.tile_hovers.retain(|(i, anim)| {
            anim.is_active() || anim.value(now) > 0.01 || self.hovered_tile == Some(*i)
        });
    }

    pub(super) fn has_frames(&self) -> bool {
        self.search_focus.is_active()
            || self.search_hover.is_active()
            || self.search_submit_hover.is_active()
            || self.tile_hovers.iter().any(|(_, a)| a.is_active())
    }

    pub(super) fn clear_frames(&mut self) {
        self.search_focus.snap(self.search_focus.target());
        self.search_hover.snap(self.search_hover.target());
        self.search_submit_hover
            .snap(self.search_submit_hover.target());
        self.tile_hovers.clear();
    }
}

fn is_search_hit(hit: Option<HomePageHit>) -> bool {
    matches!(
        hit,
        Some(HomePageHit::SearchBox | HomePageHit::SubmitSearch | HomePageHit::ClearSearch)
    )
}

/// Opens a native Windows file dialog allowing the user to pick a local custom wallpaper image.
pub fn pick_wallpaper_image_file(owner_hwnd: isize) -> Option<PathBuf> {
    pick_home_file(
        owner_hwnd as HWND,
        "Choose New Tab Background Image",
        "Image Files (*.png;*.jpg;*.jpeg;*.webp;*.bmp)\0*.png;*.jpg;*.jpeg;*.webp;*.bmp\0All Files (*.*)\0*.*\0\0",
    )
}

pub(super) fn pick_home_file(owner: HWND, title: &str, filter: &str) -> Option<PathBuf> {
    let mut file_buf = vec![0_u16; 4096];
    let filter: Vec<u16> = filter.encode_utf16().collect();
    let title = to_wide_null(title);

    let mut ofn = OPENFILENAMEW {
        lStructSize: u32::try_from(size_of::<OPENFILENAMEW>()).unwrap_or(0),
        hwndOwner: owner,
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
        lpstrDefExt: ptr::null(),
        lCustData: 0,
        lpfnHook: None,
        lpTemplateName: ptr::null(),
        pvReserved: ptr::null_mut(),
        dwReserved: 0,
        FlagsEx: 0,
    };

    // SAFETY: `ofn` references live stack/vec buffers on the UI thread.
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

/// Copies UTF-8 text to the Windows clipboard as `CF_UNICODETEXT`.
pub(super) fn copy_text_to_clipboard(owner_hwnd: HWND, text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len().saturating_mul(size_of::<u16>());
    // SAFETY: Standard Win32 clipboard sequence on the owning UI thread.
    unsafe {
        if OpenClipboard(owner_hwnd) == 0 {
            return false;
        }
        let _ = EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if hmem.is_null() {
            let _ = CloseClipboard();
            return false;
        }
        let locked = GlobalLock(hmem).cast::<u16>();
        if locked.is_null() {
            let _ = GlobalFree(hmem);
            let _ = CloseClipboard();
            return false;
        }
        ptr::copy_nonoverlapping(wide.as_ptr(), locked, wide.len());
        let _ = GlobalUnlock(hmem);
        let ok = !SetClipboardData(CF_UNICODETEXT, hmem).is_null();
        if !ok {
            let _ = GlobalFree(hmem);
        }
        let _ = CloseClipboard();
        ok
    }
}

/// Returns `true` when `state` is showing the plain native New Tab surface (not Bookmarks,
/// Downloads, History, or Import Passwords).
pub(super) const fn is_plain_new_tab(state: &SharedWindowState) -> bool {
    state.showing_native_home
        && !state.native_home_show_bookmarks
        && !state.native_home_show_downloads
        && !state.native_home_show_history
        && !state.native_home_show_import_passwords
}

/// Returns active toast message and whether an `Undo` button is present.
pub(super) fn active_toast(state: &SharedWindowState, now: Instant) -> Option<(&str, bool)> {
    if let Some(toast) = &state.home_toast
        && now < toast.expires_at
    {
        return Some((toast.message.as_str(), toast.has_undo));
    }
    if let Some(title) = &state.undo_removed_shortcut_title {
        let _ = title;
        return Some(("Shortcut removed", true));
    }
    None
}

/// Creates a timed non-blocking toast on `state`.
pub(super) fn show_toast(
    state: &mut SharedWindowState,
    message: impl Into<String>,
    has_undo: bool,
) {
    state.home_toast = Some(HomeToast {
        message: message.into(),
        has_undo,
        expires_at: Instant::now() + TOAST_LIFETIME,
    });
}

/// Computes the current [`HomePageLayout`] for `state` at the given logical `chrome_top`.
pub(super) fn compute_home_layout(state: &SharedWindowState, chrome_top: u32) -> HomePageLayout {
    let view_h = chrome_logical_px(state.client_height_px, state.chrome_scale_dpi)
        .saturating_sub(chrome_top);
    let toast = active_toast(state, Instant::now());
    HomePageLayout::compute(
        state.chrome_width(),
        chrome_top,
        view_h,
        state.pinned_tiles.len(),
        state.most_visited.len(),
        !state.native_home_search.is_empty(),
        toast.is_some(),
        toast.is_some_and(|(_, undo)| undo),
        &state.ntp_prefs,
    )
}

/// Computes maximum vertical scroll distance for the New Tab surface on compact windows.
pub(super) fn home_max_scroll(state: &SharedWindowState, chrome_top: u32) -> u32 {
    let layout = compute_home_layout(state, chrome_top);
    let view_h = chrome_logical_px(state.client_height_px, state.chrome_scale_dpi)
        .saturating_sub(chrome_top);
    layout.total_content_height.saturating_sub(view_h)
}

/// Computes maximum vertical scroll distance for the Customize side drawer on compact windows.
pub(super) fn drawer_max_scroll(state: &SharedWindowState, chrome_top: u32) -> u32 {
    compute_home_layout(state, chrome_top).drawer.max_scroll()
}

/// Hit-tests `(x, y)` in logical window coordinates against the native New Tab surface.
pub(super) fn hit_test_home_page(
    state: &SharedWindowState,
    x: u32,
    y: u32,
    chrome_top: u32,
) -> Option<HomePageHit> {
    let layout = compute_home_layout(state, chrome_top);
    layout.hit_test_scrolled(
        x,
        y,
        chrome_top,
        state.home_scroll_y,
        state.home_drawer_scroll_y,
        state.home_overlay,
    )
}

/// Paints the complete native New Tab / Home page below `top` using an off-screen 32bpp DIB.
#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
pub(super) fn paint_native_home_surface_cpu(
    hdc: HDC,
    state: &SharedWindowState,
    top: i32,
    w: i32,
    h: i32,
) {
    if !state.home_editor_hwnd.is_null() {
        return;
    }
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
        // Share client coordinates with hit testing and the native EDIT controls.
        let chrome_top = if state.is_fullscreen {
            0
        } else {
            state.strip_height_px
        };
        let layout = compute_home_layout(state, chrome_top);
        let scroll_y = state.home_scroll_y;
        let scroll_phys = to_i32(scale_px_for_dpi(scroll_y, dpi)).unwrap_or(0);
        let scrolled_origin = top.saturating_add(scroll_phys);
        let now = Instant::now();

        // Pass 1: Background + scrolled main surface shapes (brand lockup, search pill, tiles, quick access).
        {
            let mut canvas = PixelCanvas::new(bits, w_u32, h_u32);
            paint_background(&mut canvas, state);
            canvas.set_transform(scale, scrolled_origin);
            paint_main_shapes(&mut canvas, state, &layout, now);
        }

        // Pass 2: Scrolled ClearType text (clock, tile labels, most visited labels, quick access labels).
        GdiFlush();
        SetViewportOrgEx(mem_dc, 0, -scrolled_origin, ptr::null_mut());
        paint_main_texts(mem_dc, state, &layout, dpi, now);
        SetViewportOrgEx(mem_dc, 0, -top, ptr::null_mut());

        // Pass 3: Viewport-fixed controls (Customize pill, bottom toast, and active Modal or Drawer overlay).
        GdiFlush();
        {
            let mut canvas = PixelCanvas::new(bits, w_u32, h_u32);
            canvas.set_transform(scale, top);
            paint_fixed_chrome_shapes(&mut canvas, state, &layout, now);
            let overlay_alpha = match state.home_overlay {
                HomeOverlayKind::None => 0,
                HomeOverlayKind::ShortcutModal => 165,
                HomeOverlayKind::CustomizeDrawer => 110,
            };
            if overlay_alpha != 0 {
                canvas.set_transform(1.0, 0);
                canvas.fill_rect_alpha(0, 0, body_w, body_h, colors::SURFACE_SCRIM, overlay_alpha);
                canvas.set_transform(scale, top);
            }
            match state.home_overlay {
                HomeOverlayKind::None => {}
                HomeOverlayKind::ShortcutModal => paint_modal_shapes(&mut canvas, state, &layout),
                HomeOverlayKind::CustomizeDrawer => {
                    paint_drawer_shapes(&mut canvas, state, &layout, scale, top, dpi);
                }
            }
        }

        // Pass 4: Viewport-fixed ClearType text (Customize, Toast, Modal, or Drawer labels).
        GdiFlush();
        paint_fixed_chrome_texts(mem_dc, state, &layout, dpi, now);
        match state.home_overlay {
            HomeOverlayKind::None => {}
            HomeOverlayKind::ShortcutModal => paint_modal_texts(mem_dc, state, &layout, dpi),
            HomeOverlayKind::CustomizeDrawer => {
                paint_drawer_texts(mem_dc, state, &layout, dpi, top);
            }
        }

        SetViewportOrgEx(mem_dc, 0, 0, ptr::null_mut());
        BitBlt(hdc, 0, top, body_w, body_h, mem_dc, 0, 0, SRCCOPY);

        SelectObject(mem_dc, old_bmp);
        DeleteObject(bitmap.cast());
        DeleteDC(mem_dc);
    }
}

fn paint_background(canvas: &mut PixelCanvas<'_>, state: &SharedWindowState) {
    paint_home_background(
        canvas,
        &state.ntp_prefs.background,
        state.ntp_prefs.custom_gradient,
        state.wallpaper.as_deref(),
        state.ntp_prefs.clamped_scrim_pct(),
    );
}

pub(super) fn paint_home_background(
    canvas: &mut PixelCanvas<'_>,
    background: &NewTabBackground,
    gradient: HomeGradient,
    wallpaper: Option<&WallpaperTexture>,
    scrim: u8,
) {
    match background {
        NewTabBackground::DefaultDark => canvas.clear(colors::NATIVE_HOME_BG),
        NewTabBackground::Ambient(preset) => {
            if let Some((ga, sa, gb, sb)) = preset.ambient_glows() {
                canvas.fill_ambient_gradient(colors::NATIVE_HOME_BG, ga, sa, gb, sb);
            } else if let Some(theme) = preset.gradient() {
                canvas.fill_home_gradient(theme);
            }
        }
        NewTabBackground::CustomGradient => canvas.fill_home_gradient(gradient),
        NewTabBackground::CustomImage { path } => {
            if let Some(tex) = wallpaper
                && tex.path == *path
                && !tex.bgra.is_empty()
            {
                canvas.blit_bgra_cover_scrim(
                    tex.width,
                    tex.height,
                    &tex.bgra,
                    colors::SURFACE_SCRIM,
                    scrim,
                );
            } else {
                canvas.clear(colors::NATIVE_HOME_BG);
            }
        }
    }
}

#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
fn paint_main_shapes(
    canvas: &mut PixelCanvas<'_>,
    state: &SharedWindowState,
    layout: &HomePageLayout,
    now: Instant,
) {
    // 1. Transparent Petal brand lockup (flower mark + serif "Petal" wordmark).
    branding::paint_home_logo_canvas(canvas, layout.logo_rect);

    // 2. Elevated Hero Search Bar pill.
    if let (Some(srect), Some(submit_btn)) = (layout.search_rect, layout.search_submit_btn) {
        let radius = srect.height() as f32 * 0.5;
        let focus_t = state
            .home_motion
            .search_focus_t(state.home_search_focused, now);
        let hover_t = state.home_motion.search_hover_t(state.home_hovered, now);

        paint_rect_rounded(canvas, srect, radius, colors::SURFACE_CARD, 255);
        if focus_t > 0.02 {
            let inner = RectPx::new(
                srect.x1.saturating_add(1),
                srect.y1.saturating_add(1),
                srect.x2.saturating_sub(1),
                srect.y2.saturating_sub(1),
            );
            stroke_rect_rounded(
                canvas,
                inner,
                (radius - 1.0).max(4.0),
                2.4,
                colors::OMNIBOX_BORDER_FOCUSED,
                lerp_u8(0, 44, focus_t),
            );
        }
        let rest_border = lerp_rgb(colors::BORDER_DEFAULT, colors::BORDER_STRONG, hover_t);
        let border_col = lerp_rgb(rest_border, colors::OMNIBOX_BORDER_FOCUSED, focus_t);
        let border_w = lerp_f32(1.0, 1.5, focus_t);
        stroke_rect_rounded(canvas, srect, radius, border_w, border_col, 255);

        let icon_col = lerp_rgb(
            colors::TEXT_MUTED,
            colors::OMNIBOX_BORDER_FOCUSED,
            focus_t * 0.85,
        );
        let submit_hover = state.home_motion.search_submit_hover.value(now);
        let icon_x = submit_btn.center_x() as f32;
        let icon_y = submit_btn.center_y() as f32;
        if submit_hover > 0.0 {
            canvas.fill_circle(
                icon_x,
                icon_y,
                17.0,
                colors::SURFACE_GHOST_HOVER,
                lerp_u8(0, 255, submit_hover),
            );
        }
        icons::draw_search(
            canvas,
            icon_x,
            icon_y,
            lerp_rgb(icon_col, colors::TEXT_PRIMARY, submit_hover),
        );

        if let Some(clear_rect) = layout.search_clear_btn {
            let hovered = state.home_hovered == Some(HomePageHit::ClearSearch);
            if hovered {
                canvas.fill_circle(
                    clear_rect.center_x() as f32,
                    clear_rect.center_y() as f32,
                    12.0,
                    colors::SURFACE_GHOST_HOVER,
                    255,
                );
            }
            icons::draw_close(
                canvas,
                clear_rect.center_x() as f32,
                clear_rect.center_y() as f32,
                4.2,
                1.4,
                if hovered {
                    colors::TEXT_PRIMARY
                } else {
                    colors::TEXT_MUTED
                },
            );
        }
    }

    // 3. Speed Dial pinned shortcut mini-cards.
    let drag_target = state
        .home_tile_drag
        .filter(|d| d.active)
        .map(|d| (d.source_index, d.target_index));
    for slot in &layout.pinned_tiles {
        let Some(tile) = state.pinned_tiles.get(slot.tile_index) else {
            continue;
        };
        let hover_t = state
            .home_motion
            .tile_hover_t(slot.tile_index, state.home_hovered, now);
        let is_focused = state.home_focus == Some(HomeFocusTarget::PinnedTile(slot.tile_index));
        let is_drag_src = drag_target.is_some_and(|(src, _)| src == slot.tile_index);
        let is_drop_dst =
            drag_target.is_some_and(|(src, dst)| dst == slot.tile_index && src != dst);

        let fill = lerp_rgb(colors::SURFACE_CARD, colors::SURFACE_CARD_HOVER, hover_t);
        let (border_w, border_col) = if is_drop_dst || is_focused {
            (1.75, colors::OMNIBOX_BORDER_FOCUSED)
        } else {
            (
                1.0,
                lerp_rgb(colors::BORDER_SUBTLE, colors::BORDER_STRONG, hover_t),
            )
        };
        let card_alpha = if is_drag_src { 165 } else { 246 };
        paint_rect_rounded(
            canvas,
            slot.card_rect,
            TILE_CARD_RADIUS_PX,
            fill,
            card_alpha,
        );
        stroke_rect_rounded(
            canvas,
            slot.card_rect,
            TILE_CARD_RADIUS_PX,
            border_w,
            border_col,
            255,
        );

        paint_site_well(
            canvas,
            slot.icon_well_rect,
            10.0,
            tile.favicon_rgba_16x16.as_deref(),
            &tile.url,
        );

        // Reveal subtle top-right `⋯` menu trigger on hover or keyboard focus.
        let show_menu = hover_t > 0.15 || is_focused;
        if show_menu {
            let menu_hovered =
                state.home_hovered == Some(HomePageHit::PinnedTileMenu(slot.tile_index));
            if menu_hovered {
                paint_rect_rounded(
                    canvas,
                    slot.menu_btn_rect,
                    6.0,
                    colors::SURFACE_GHOST_HOVER,
                    255,
                );
            }
            let dot_col = if menu_hovered {
                colors::TEXT_PRIMARY
            } else {
                lerp_rgb(
                    colors::SURFACE_CARD_HOVER,
                    colors::TEXT_MUTED,
                    hover_t.max(0.75),
                )
            };
            icons::draw_more_dots(
                canvas,
                slot.menu_btn_rect.center_x() as f32,
                slot.menu_btn_rect.center_y() as f32,
                dot_col,
            );
        }
    }

    // 4. Trailing `+ Add shortcut` mini-card.
    if let Some(add_rect) = layout.add_tile_rect {
        let hovered = state.home_hovered == Some(HomePageHit::AddShortcutTile);
        let focused = state.home_focus == Some(HomeFocusTarget::AddShortcutTile);
        let fill = if hovered {
            colors::SURFACE_CARD_HOVER
        } else {
            colors::SURFACE_CARD
        };
        let (bw, bcol) = if focused {
            (1.75, colors::OMNIBOX_BORDER_FOCUSED)
        } else if hovered {
            (1.0, colors::BORDER_STRONG)
        } else {
            (1.0, colors::BORDER_SUBTLE)
        };
        paint_rect_rounded(canvas, add_rect, TILE_CARD_RADIUS_PX, fill, 224);
        stroke_rect_rounded(canvas, add_rect, TILE_CARD_RADIUS_PX, bw, bcol, 255);

        let well_size = 40_u32;
        let wx1 = add_rect.center_x().saturating_sub(well_size / 2);
        let wy1 = add_rect.y1.saturating_add(16);
        let well = RectPx::new(wx1, wy1, wx1 + well_size, wy1 + well_size);
        paint_rect_rounded(canvas, well, 10.0, colors::SURFACE_ELEVATED, 255);
        stroke_rect_rounded(canvas, well, 10.0, 1.0, colors::BORDER_DEFAULT, 255);
        icons::draw_plus(
            canvas,
            well.center_x() as f32,
            well.center_y() as f32,
            6.5,
            if hovered {
                colors::TEXT_PRIMARY
            } else {
                colors::TEXT_SECONDARY
            },
        );
    }

    // 5. Optional Most Visited suggestions row.
    for slot in &layout.most_visited {
        let Some(site) = state.most_visited.get(slot.site_index) else {
            continue;
        };
        let hovered = matches!(
            state.home_hovered,
            Some(
                HomePageHit::MostVisitedTile(i)
                    | HomePageHit::PinMostVisited(i)
                    | HomePageHit::DismissMostVisited(i)
            ) if i == slot.site_index
        );
        let focused = state.home_focus == Some(HomeFocusTarget::MostVisitedTile(slot.site_index));
        paint_rect_rounded(
            canvas,
            slot.card_rect,
            10.0,
            if hovered {
                colors::SURFACE_CARD_HOVER
            } else {
                colors::SURFACE_CARD
            },
            232,
        );
        stroke_rect_rounded(
            canvas,
            slot.card_rect,
            10.0,
            if focused { 1.75 } else { 1.0 },
            if focused {
                colors::OMNIBOX_BORDER_FOCUSED
            } else if hovered {
                colors::BORDER_STRONG
            } else {
                colors::BORDER_SUBTLE
            },
            255,
        );
        paint_site_well(
            canvas,
            slot.icon_well_rect,
            AVATAR_RADIUS_PX,
            site.favicon_rgba_16x16.as_deref(),
            &site.url,
        );
        if hovered || focused {
            let pin_hov = state.home_hovered == Some(HomePageHit::PinMostVisited(slot.site_index));
            if pin_hov {
                paint_rect_rounded(
                    canvas,
                    slot.pin_btn_rect,
                    5.0,
                    colors::SURFACE_GHOST_HOVER,
                    255,
                );
            }
            icons::draw_pin(
                canvas,
                slot.pin_btn_rect.center_x() as f32,
                slot.pin_btn_rect.center_y() as f32,
                if pin_hov {
                    colors::OMNIBOX_BORDER_FOCUSED
                } else {
                    colors::TEXT_MUTED
                },
            );
            let dis_hov =
                state.home_hovered == Some(HomePageHit::DismissMostVisited(slot.site_index));
            if dis_hov {
                paint_rect_rounded(
                    canvas,
                    slot.dismiss_btn_rect,
                    5.0,
                    colors::DANGER_ICON_HOVER_BG,
                    255,
                );
            }
            icons::draw_close(
                canvas,
                slot.dismiss_btn_rect.center_x() as f32,
                slot.dismiss_btn_rect.center_y() as f32,
                3.4,
                1.3,
                if dis_hov {
                    colors::DANGER_GHOST_TEXT_HOVER
                } else {
                    colors::TEXT_MUTED
                },
            );
        }
    }

    // 6. Quick Access internal-page pill strip.
    for slot in &layout.quick_access {
        let hovered = state.home_hovered == Some(HomePageHit::QuickAccess(slot.kind));
        let focused = state.home_focus == Some(HomeFocusTarget::QuickAccess(slot.kind));
        let rad = slot.rect.height() as f32 * 0.5;
        paint_rect_rounded(
            canvas,
            slot.rect,
            rad,
            if hovered {
                colors::SURFACE_CARD_HOVER
            } else {
                colors::SURFACE_CARD
            },
            235,
        );
        stroke_rect_rounded(
            canvas,
            slot.rect,
            rad,
            if focused { 1.6 } else { 1.0 },
            if focused {
                colors::OMNIBOX_BORDER_FOCUSED
            } else if hovered {
                colors::BORDER_STRONG
            } else {
                colors::BORDER_SUBTLE
            },
            255,
        );
        let ic_x = (slot.rect.x1 + 17) as f32;
        let ic_y = slot.rect.center_y() as f32;
        let ic_col = if hovered || focused {
            colors::TEXT_PRIMARY
        } else {
            colors::TEXT_MUTED
        };
        match slot.kind {
            QuickAccessKind::History => {
                canvas.stroke_circle(ic_x, ic_y, 5.4, 1.3, ic_col, 255);
                canvas.draw_line_aa(ic_x, ic_y, ic_x, ic_y - 3.0, 1.25, ic_col, 255);
                canvas.draw_line_aa(ic_x, ic_y, ic_x + 2.4, ic_y + 1.5, 1.25, ic_col, 255);
            }
            QuickAccessKind::Downloads => icons::draw_downloads(canvas, ic_x, ic_y, ic_col),
            QuickAccessKind::Passwords => icons::draw_key_import(canvas, ic_x + 1.0, ic_y, ic_col),
            QuickAccessKind::Bookmarks => icons::draw_bookmark_ribbon(canvas, ic_x, ic_y, ic_col),
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_site_well(
    canvas: &mut PixelCanvas<'_>,
    well: RectPx,
    radius: f32,
    favicon: Option<&[u8; 1024]>,
    url: &str,
) {
    if let Some(rgba) = favicon {
        paint_rect_rounded(canvas, well, radius, colors::SURFACE_ELEVATED, 255);
        stroke_rect_rounded(canvas, well, radius, 1.0, colors::BORDER_SUBTLE, 255);
        let dst_x = to_i32(well.center_x().saturating_sub(8)).unwrap_or(0);
        let dst_y = to_i32(well.center_y().saturating_sub(8)).unwrap_or(0);
        canvas.blit_rgba_16x16(dst_x, dst_y, rgba);
        return;
    }
    if let Some((_initial, hue)) = domain_fallback_badge(url) {
        let base = 0x18_18_22;
        let bg = lerp_rgb(base, hue, 0.16);
        let border = lerp_rgb(base, hue, 0.34);
        paint_rect_rounded(canvas, well, radius, bg, 255);
        stroke_rect_rounded(canvas, well, radius, 1.0, border, 255);
        return;
    }
    paint_rect_rounded(canvas, well, radius, colors::SURFACE_ELEVATED, 255);
    stroke_rect_rounded(canvas, well, radius, 1.0, colors::BORDER_SUBTLE, 255);
    icons::draw_globe(
        canvas,
        well.center_x() as f32,
        well.center_y() as f32,
        colors::TEXT_MUTED,
    );
}

#[allow(clippy::too_many_lines)]
fn paint_main_texts(
    dc: HDC,
    state: &SharedWindowState,
    layout: &HomePageLayout,
    dpi: u32,
    now: Instant,
) {
    let sc = |v: u32| to_i32(scale_px_for_dpi(v, dpi)).unwrap_or(0);
    let semibold = if state.semibold_font.is_null() {
        state.ui_font
    } else {
        state.semibold_font
    };
    let old_font = if state.ui_font.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `state.ui_font` is valid for the window lifetime.
        unsafe { SelectObject(dc, state.ui_font.cast()) }
    };

    // 1. Optional Home clock, greeting and date.
    if let Some(clock_rect) = layout.clock_rect {
        home_clock::paint(dc, state, clock_rect, dpi);
    }

    // 2. Headless/test fallback text inside Hero Search Bar when no Win32 EDIT child exists.
    if state.home_search_hwnd.is_null()
        && let (Some(srect), Some(edit_rect)) = (layout.search_rect, layout.search_edit_rect)
    {
        if !state.ui_font.is_null() {
            unsafe { SelectObject(dc, state.ui_font.cast()) };
        }
        let (text, color) = if state.native_home_search.is_empty() {
            (
                "Search the web or enter URL...",
                color_from_u32(colors::TEXT_MUTED),
            )
        } else {
            (
                state.native_home_search.as_str(),
                color_from_u32(colors::TEXT_PRIMARY),
            )
        };
        draw_text_rect(
            dc,
            text,
            sc(edit_rect.x1),
            sc(srect.y1),
            sc(edit_rect.x2),
            sc(srect.y2),
            color,
            DT_LEFT_ELLIPSIS,
        );
    }

    // 3. Speed Dial tile monograms + centered titles (`DT_NOPREFIX` + `DT_END_ELLIPSIS`).
    for slot in &layout.pinned_tiles {
        let Some(tile) = state.pinned_tiles.get(slot.tile_index) else {
            continue;
        };
        if tile.favicon_rgba_16x16.is_none()
            && let Some((initial, hue)) = domain_fallback_badge(&tile.url)
        {
            if !semibold.is_null() {
                unsafe { SelectObject(dc, semibold.cast()) };
            }
            let mut buf = [0_u8; 4];
            let letter = initial.encode_utf8(&mut buf);
            let ink = lerp_rgb(hue, colors::WHITE, 0.30);
            draw_text_rect(
                dc,
                letter,
                sc(slot.icon_well_rect.x1),
                sc(slot.icon_well_rect.y1),
                sc(slot.icon_well_rect.x2),
                sc(slot.icon_well_rect.y2),
                color_from_u32(ink),
                DT_CENTER_VCENTER_NOPREFIX,
            );
        }
        if !state.small_font.is_null() {
            unsafe { SelectObject(dc, state.small_font.cast()) };
        }
        let hover_t = state
            .home_motion
            .tile_hover_t(slot.tile_index, state.home_hovered, now);
        let title_col = lerp_rgb(colors::TEXT_SECONDARY, colors::TEXT_PRIMARY, hover_t);
        let fallback_url = format_display_url(&tile.url);
        let label = if tile.title.trim().is_empty() {
            fallback_url.as_str()
        } else {
            tile.title.as_str()
        };
        draw_text_rect(
            dc,
            label,
            sc(slot.title_rect.x1),
            sc(slot.title_rect.y1),
            sc(slot.title_rect.x2),
            sc(slot.title_rect.y2),
            color_from_u32(title_col),
            DT_CENTER_VCENTER_ELLIPSIS_NOPREFIX,
        );
    }

    // 4. `+ Add shortcut` label.
    if let Some(add_rect) = layout.add_tile_rect {
        if !state.small_font.is_null() {
            unsafe { SelectObject(dc, state.small_font.cast()) };
        }
        let hovered = state.home_hovered == Some(HomePageHit::AddShortcutTile);
        draw_text_rect(
            dc,
            "Add shortcut",
            sc(add_rect.x1.saturating_add(6)),
            sc(add_rect.y1.saturating_add(66)),
            sc(add_rect.x2.saturating_sub(6)),
            sc(add_rect.y2.saturating_sub(10)),
            color_from_u32(if hovered {
                colors::TEXT_PRIMARY
            } else {
                colors::TEXT_MUTED
            }),
            DT_CENTER_VCENTER_ELLIPSIS_NOPREFIX,
        );
    }

    // 5. Most Visited section heading + site titles.
    if let Some(heading_y) = layout.most_visited_heading_y {
        if !state.small_font.is_null() {
            unsafe { SelectObject(dc, state.small_font.cast()) };
        }
        draw_text_rect(
            dc,
            "Most visited",
            sc(layout.left),
            sc(heading_y),
            sc(layout.right),
            sc(heading_y.saturating_add(20)),
            color_from_u32(colors::TEXT_MUTED),
            DT_CENTER_VCENTER_NOPREFIX,
        );
    }
    for slot in &layout.most_visited {
        let Some(site) = state.most_visited.get(slot.site_index) else {
            continue;
        };
        if site.favicon_rgba_16x16.is_none()
            && let Some((initial, hue)) = domain_fallback_badge(&site.url)
        {
            if !semibold.is_null() {
                unsafe { SelectObject(dc, semibold.cast()) };
            }
            let mut buf = [0_u8; 4];
            let letter = initial.encode_utf8(&mut buf);
            let ink = lerp_rgb(hue, colors::WHITE, 0.30);
            draw_text_rect(
                dc,
                letter,
                sc(slot.icon_well_rect.x1),
                sc(slot.icon_well_rect.y1),
                sc(slot.icon_well_rect.x2),
                sc(slot.icon_well_rect.y2),
                color_from_u32(ink),
                DT_CENTER_VCENTER_NOPREFIX,
            );
        }
        if !state.small_font.is_null() {
            unsafe { SelectObject(dc, state.small_font.cast()) };
        }
        let label = if site.title.trim().is_empty() {
            site.host.as_str()
        } else {
            site.title.as_str()
        };
        draw_text_rect(
            dc,
            label,
            sc(slot.title_rect.x1),
            sc(slot.title_rect.y1),
            sc(slot.title_rect.x2),
            sc(slot.title_rect.y2),
            color_from_u32(colors::TEXT_SECONDARY),
            DT_CENTER_VCENTER_ELLIPSIS_NOPREFIX,
        );
    }

    // 6. Quick Access pill labels.
    if !state.small_font.is_null() {
        unsafe { SelectObject(dc, state.small_font.cast()) };
    }
    for slot in &layout.quick_access {
        let hovered = state.home_hovered == Some(HomePageHit::QuickAccess(slot.kind));
        draw_text_rect(
            dc,
            slot.kind.label(),
            sc(slot.rect.x1.saturating_add(28)),
            sc(slot.rect.y1),
            sc(slot.rect.x2.saturating_sub(10)),
            sc(slot.rect.y2),
            color_from_u32(if hovered {
                colors::TEXT_PRIMARY
            } else {
                colors::TEXT_SECONDARY
            }),
            DT_CENTER_VCENTER_NOPREFIX,
        );
    }

    if !old_font.is_null() {
        // SAFETY: Restore previous font on `dc`.
        unsafe { SelectObject(dc, old_font) };
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_fixed_chrome_shapes(
    canvas: &mut PixelCanvas<'_>,
    state: &SharedWindowState,
    layout: &HomePageLayout,
    now: Instant,
) {
    // Bottom-right Customize pill button.
    let cust_hov = state.home_hovered == Some(HomePageHit::CustomizeButton);
    let cust_focus = state.home_focus == Some(HomeFocusTarget::CustomizeButton);
    let cust_rad = layout.customize_btn.height() as f32 * 0.5;
    paint_rect_rounded(
        canvas,
        layout.customize_btn,
        cust_rad,
        if cust_hov {
            colors::SURFACE_CARD_HOVER
        } else {
            colors::SURFACE_CARD
        },
        242,
    );
    stroke_rect_rounded(
        canvas,
        layout.customize_btn,
        cust_rad,
        if cust_focus { 1.6 } else { 1.0 },
        if cust_focus {
            colors::OMNIBOX_BORDER_FOCUSED
        } else if cust_hov {
            colors::BORDER_STRONG
        } else {
            colors::BORDER_SUBTLE
        },
        255,
    );
    icons::draw_sliders(
        canvas,
        (layout.customize_btn.x1 + 20) as f32,
        layout.customize_btn.center_y() as f32,
        if cust_hov {
            colors::TEXT_PRIMARY
        } else {
            colors::TEXT_SECONDARY
        },
    );

    // Non-blocking bottom toast (`Shortcut removed — Undo` or `URL copied`).
    if let (Some(trect), Some((_, _))) = (layout.toast_rect, active_toast(state, now)) {
        paint_rect_rounded(canvas, trect, 11.0, colors::TOAST_BG, 250);
        stroke_rect_rounded(
            canvas,
            trect,
            11.0,
            1.0,
            colors::OMNIBOX_BORDER_FOCUSED,
            140,
        );
        if let Some(undo_rect) = layout.toast_undo_btn {
            let uhov = state.home_hovered == Some(HomePageHit::ToastUndo);
            paint_rect_rounded(
                canvas,
                undo_rect,
                7.0,
                if uhov {
                    colors::OMNIBOX_BORDER_FOCUSED
                } else {
                    colors::SURFACE_GHOST_HOVER
                },
                255,
            );
        }
        if let Some(dis_rect) = layout.toast_dismiss_btn {
            let dhov = state.home_hovered == Some(HomePageHit::ToastDismiss);
            icons::draw_close(
                canvas,
                dis_rect.center_x() as f32,
                dis_rect.center_y() as f32,
                3.6,
                1.35,
                if dhov {
                    colors::TEXT_PRIMARY
                } else {
                    colors::TEXT_MUTED
                },
            );
        }
    }
}

fn paint_fixed_chrome_texts(
    dc: HDC,
    state: &SharedWindowState,
    layout: &HomePageLayout,
    dpi: u32,
    now: Instant,
) {
    let sc = |v: u32| to_i32(scale_px_for_dpi(v, dpi)).unwrap_or(0);
    let old_font = if state.small_font.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `small_font` is valid for window lifetime.
        unsafe { SelectObject(dc, state.small_font.cast()) }
    };

    let cust_hov = state.home_hovered == Some(HomePageHit::CustomizeButton);
    draw_text_rect(
        dc,
        "Customize",
        sc(layout.customize_btn.x1.saturating_add(30)),
        sc(layout.customize_btn.y1),
        sc(layout.customize_btn.x2.saturating_sub(10)),
        sc(layout.customize_btn.y2),
        color_from_u32(if cust_hov {
            colors::TEXT_PRIMARY
        } else {
            colors::TEXT_SECONDARY
        }),
        DT_CENTER_VCENTER_NOPREFIX,
    );

    if let (Some(trect), Some((msg, has_undo))) = (layout.toast_rect, active_toast(state, now)) {
        let msg_right = layout
            .toast_undo_btn
            .or(layout.toast_dismiss_btn)
            .map_or(trect.x2.saturating_sub(12), |r| r.x1.saturating_sub(8));
        draw_text_rect(
            dc,
            msg,
            sc(trect.x1.saturating_add(14)),
            sc(trect.y1),
            sc(msg_right),
            sc(trect.y2),
            color_from_u32(colors::TEXT_PRIMARY),
            DT_LEFT_ELLIPSIS,
        );
        if has_undo && let Some(undo_rect) = layout.toast_undo_btn {
            draw_text_rect(
                dc,
                "Undo",
                sc(undo_rect.x1),
                sc(undo_rect.y1),
                sc(undo_rect.x2),
                sc(undo_rect.y2),
                color_from_u32(colors::WHITE),
                DT_CENTER_VCENTER_NOPREFIX,
            );
        }
    }

    if !old_font.is_null() {
        unsafe { SelectObject(dc, old_font) };
    }
}

#[allow(clippy::cast_precision_loss)]
#[allow(clippy::too_many_lines)]
fn paint_modal_shapes(
    canvas: &mut PixelCanvas<'_>,
    state: &SharedWindowState,
    layout: &HomePageLayout,
) {
    let m = layout.modal;
    paint_rect_rounded(
        canvas,
        m.card_rect,
        MODAL_RADIUS_PX,
        colors::SURFACE_CARD,
        255,
    );
    stroke_rect_rounded(
        canvas,
        m.card_rect,
        MODAL_RADIUS_PX,
        1.0,
        colors::BORDER_DEFAULT,
        255,
    );

    let close_hov = state.home_hovered == Some(HomePageHit::ModalClose);
    if close_hov {
        paint_rect_rounded(canvas, m.close_btn, 7.0, colors::SURFACE_GHOST_HOVER, 255);
    }
    icons::draw_close(
        canvas,
        m.close_btn.center_x() as f32,
        m.close_btn.center_y() as f32,
        4.2,
        1.4,
        if close_hov {
            colors::TEXT_PRIMARY
        } else {
            colors::TEXT_MUTED
        },
    );

    let name_focus = state.shortcut_modal.focused_field == ShortcutModalField::Name;
    paint_rect_rounded(canvas, m.name_field_rect, 10.0, colors::OMNIBOX_FILL, 255);
    stroke_rect_rounded(
        canvas,
        m.name_field_rect,
        10.0,
        if name_focus { 1.5 } else { 1.0 },
        if name_focus {
            colors::OMNIBOX_BORDER_FOCUSED
        } else {
            colors::BORDER_DEFAULT
        },
        255,
    );

    let url_focus = state.shortcut_modal.focused_field == ShortcutModalField::Url;
    let url_border = if state.shortcut_modal.error.is_some() {
        colors::AUDIO_MUTED
    } else if url_focus {
        colors::OMNIBOX_BORDER_FOCUSED
    } else {
        colors::BORDER_DEFAULT
    };
    paint_rect_rounded(canvas, m.url_field_rect, 10.0, colors::OMNIBOX_FILL, 255);
    stroke_rect_rounded(
        canvas,
        m.url_field_rect,
        10.0,
        if url_focus || state.shortcut_modal.error.is_some() {
            1.5
        } else {
            1.0
        },
        url_border,
        255,
    );

    let cancel_hov = state.home_hovered == Some(HomePageHit::ModalCancel);
    let cancel_rad = m.cancel_btn.height() as f32 * 0.5;
    paint_rect_rounded(
        canvas,
        m.cancel_btn,
        cancel_rad,
        if cancel_hov {
            colors::SURFACE_GHOST_HOVER
        } else {
            colors::SURFACE_ELEVATED
        },
        255,
    );
    stroke_rect_rounded(
        canvas,
        m.cancel_btn,
        cancel_rad,
        1.0,
        colors::BORDER_DEFAULT,
        255,
    );

    let save_hov = state.home_hovered == Some(HomePageHit::ModalSave);
    let save_rad = m.save_btn.height() as f32 * 0.5;
    paint_rect_rounded(
        canvas,
        m.save_btn,
        save_rad,
        if save_hov {
            colors::BTN_PRIMARY_HOVER
        } else {
            colors::BTN_PRIMARY_BG
        },
        255,
    );
}

fn paint_modal_texts(dc: HDC, state: &SharedWindowState, layout: &HomePageLayout, dpi: u32) {
    let sc = |v: u32| to_i32(scale_px_for_dpi(v, dpi)).unwrap_or(0);
    let m = layout.modal;
    let semibold = if state.semibold_font.is_null() {
        state.ui_font
    } else {
        state.semibold_font
    };
    let old_font = if semibold.is_null() {
        ptr::null_mut()
    } else {
        unsafe { SelectObject(dc, semibold.cast()) }
    };

    let heading = if state.shortcut_modal.editing_index.is_some() {
        "Edit shortcut"
    } else {
        "Add shortcut"
    };
    draw_text_rect(
        dc,
        heading,
        sc(m.card_rect.x1.saturating_add(22)),
        sc(m.card_rect.y1.saturating_add(16)),
        sc(m.close_btn.x1.saturating_sub(8)),
        sc(m.card_rect.y1.saturating_add(42)),
        color_from_u32(colors::TEXT_PRIMARY),
        DT_LEFT_ELLIPSIS,
    );

    if !state.small_font.is_null() {
        unsafe { SelectObject(dc, state.small_font.cast()) };
    }
    draw_text_rect(
        dc,
        "Name",
        sc(m.name_field_rect.x1),
        sc(m.name_field_rect.y1.saturating_sub(20)),
        sc(m.name_field_rect.x2),
        sc(m.name_field_rect.y1.saturating_sub(2)),
        color_from_u32(colors::TEXT_SECONDARY),
        DT_LEFT_ELLIPSIS,
    );
    draw_text_rect(
        dc,
        "URL",
        sc(m.url_field_rect.x1),
        sc(m.url_field_rect.y1.saturating_sub(20)),
        sc(m.url_field_rect.x2),
        sc(m.url_field_rect.y1.saturating_sub(2)),
        color_from_u32(colors::TEXT_SECONDARY),
        DT_LEFT_ELLIPSIS,
    );
    if let Some(err) = &state.shortcut_modal.error {
        draw_text_rect(
            dc,
            err,
            sc(m.error_rect.x1),
            sc(m.error_rect.y1),
            sc(m.error_rect.x2),
            sc(m.error_rect.y2),
            color_from_u32(colors::DANGER_GHOST_TEXT),
            DT_LEFT_ELLIPSIS,
        );
    }

    draw_text_rect(
        dc,
        "Cancel",
        sc(m.cancel_btn.x1),
        sc(m.cancel_btn.y1),
        sc(m.cancel_btn.x2),
        sc(m.cancel_btn.y2),
        color_from_u32(colors::TEXT_PRIMARY),
        DT_CENTER_VCENTER_NOPREFIX,
    );
    if !semibold.is_null() {
        unsafe { SelectObject(dc, semibold.cast()) };
    }
    let save_label = if state.shortcut_modal.editing_index.is_some() {
        "Save"
    } else {
        "Add"
    };
    draw_text_rect(
        dc,
        save_label,
        sc(m.save_btn.x1),
        sc(m.save_btn.y1),
        sc(m.save_btn.x2),
        sc(m.save_btn.y2),
        color_from_u32(colors::NATIVE_HOME_BG),
        DT_CENTER_VCENTER_NOPREFIX,
    );

    if !old_font.is_null() {
        unsafe { SelectObject(dc, old_font) };
    }
}

#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
fn paint_drawer_shapes(
    canvas: &mut PixelCanvas<'_>,
    state: &SharedWindowState,
    layout: &HomePageLayout,
    scale: f32,
    top: i32,
    dpi: u32,
) {
    let d = layout.drawer;
    paint_rect_rounded(
        canvas,
        d.panel_rect,
        MODAL_RADIUS_PX,
        colors::SURFACE_CARD,
        255,
    );
    stroke_rect_rounded(
        canvas,
        d.panel_rect,
        MODAL_RADIUS_PX,
        1.0,
        colors::BORDER_DEFAULT,
        255,
    );

    // Sticky header close button + divider hairline.
    let close_hov = state.home_hovered == Some(HomePageHit::DrawerClose);
    if close_hov {
        paint_rect_rounded(canvas, d.close_btn, 7.0, colors::SURFACE_GHOST_HOVER, 255);
    }
    icons::draw_close(
        canvas,
        d.close_btn.center_x() as f32,
        d.close_btn.center_y() as f32,
        4.2,
        1.4,
        if close_hov {
            colors::TEXT_PRIMARY
        } else {
            colors::TEXT_MUTED
        },
    );
    canvas.h_line(
        to_i32(d.panel_rect.x1.saturating_add(1)).unwrap_or(0),
        to_i32(d.header_divider_y).unwrap_or(0),
        to_i32(d.panel_rect.x2.saturating_sub(1)).unwrap_or(0),
        colors::BORDER_SUBTLE,
    );

    // Sticky footer divider hairline + Reset to defaults button.
    canvas.h_line(
        to_i32(d.panel_rect.x1.saturating_add(1)).unwrap_or(0),
        to_i32(d.footer_divider_y).unwrap_or(0),
        to_i32(d.panel_rect.x2.saturating_sub(1)).unwrap_or(0),
        colors::BORDER_SUBTLE,
    );
    let reset_hov = state.home_hovered == Some(HomePageHit::DrawerReset);
    paint_rect_rounded(
        canvas,
        d.reset_btn,
        8.0,
        if reset_hov {
            colors::SURFACE_GHOST_HOVER
        } else {
            colors::SURFACE_ELEVATED
        },
        255,
    );
    stroke_rect_rounded(
        canvas,
        d.reset_btn,
        8.0,
        1.0,
        if reset_hov {
            colors::BORDER_STRONG
        } else {
            colors::BORDER_DEFAULT
        },
        255,
    );

    // Thin scrollbar thumb when drawer body overflows compact windows.
    let drawer_scroll = state.home_drawer_scroll_y.min(d.max_scroll());
    if let Some(thumb) = d.scrollbar_thumb(drawer_scroll) {
        paint_rect_rounded(canvas, thumb, 2.0, colors::BORDER_STRONG, 190);
    }

    // Clip and translate scrollable body shapes cleanly inside `body_clip_rect`.
    let clip_y1_phys = to_i32(scale_px_for_dpi(d.body_clip_rect.y1, dpi)).unwrap_or(0) - top;
    let clip_y2_phys = to_i32(scale_px_for_dpi(d.body_clip_rect.y2, dpi)).unwrap_or(0) - top;
    let scroll_phys = to_i32(scale_px_for_dpi(drawer_scroll, dpi)).unwrap_or(0);
    canvas.set_clip_y(clip_y1_phys, clip_y2_phys);
    canvas.set_transform(scale, top.saturating_add(scroll_phys));

    // Visibility toggle rows with Password Manager-style pill switches.
    let states = [
        state.ntp_prefs.show_clock_greeting,
        state.ntp_prefs.show_search_bar,
        state.ntp_prefs.show_pinned_shortcuts,
        state.ntp_prefs.show_most_visited,
        state.ntp_prefs.show_quick_access,
    ];
    for (idx, (hit, row, sw)) in d.toggles.into_iter().enumerate() {
        let row_hov = state.home_hovered == Some(hit);
        if row_hov {
            paint_rect_rounded(canvas, row, 9.0, colors::SURFACE_ROW_HOVER, 255);
        }
        let on = states[idx];
        let sw_rad = sw.height() as f32 * 0.5;
        paint_rect_rounded(
            canvas,
            sw,
            sw_rad,
            if on {
                colors::OMNIBOX_BORDER_FOCUSED
            } else {
                colors::SURFACE_GHOST_HOVER
            },
            255,
        );
        stroke_rect_rounded(
            canvas,
            sw,
            sw_rad,
            1.0,
            if on {
                colors::OMNIBOX_BORDER_FOCUSED
            } else if row_hov {
                colors::BORDER_STRONG
            } else {
                colors::BORDER_DEFAULT
            },
            255,
        );
        let knob_x = if on {
            (sw.x2.saturating_sub(11)) as f32
        } else {
            (sw.x1.saturating_add(11)) as f32
        };
        canvas.fill_circle(knob_x, sw.center_y() as f32, 7.5, colors::WHITE, 255);
    }
    let clock_edit_hov = state.home_hovered == Some(HomePageHit::EditClock);
    paint_rect_rounded(
        canvas,
        d.clock_settings_btn,
        7.0,
        if clock_edit_hov {
            colors::SURFACE_GHOST_HOVER
        } else {
            colors::SURFACE_ELEVATED
        },
        255,
    );
    stroke_rect_rounded(
        canvas,
        d.clock_settings_btn,
        7.0,
        1.0,
        if clock_edit_hov {
            colors::BORDER_STRONG
        } else {
            colors::BORDER_DEFAULT
        },
        255,
    );

    // Section divider hairline between Visible Sections and Background.
    canvas.h_line(
        to_i32(d.panel_rect.x1.saturating_add(18)).unwrap_or(0),
        to_i32(d.section_divider_y).unwrap_or(0),
        to_i32(d.panel_rect.x2.saturating_sub(18)).unwrap_or(0),
        colors::BORDER_SUBTLE,
    );

    // Background appearance controls.
    let bg_edit_hov = state.home_hovered == Some(HomePageHit::EditBackground);
    let expanded_active = d.bg_active_theme_rect.is_some();
    paint_rect_rounded(
        canvas,
        d.bg_editor_btn,
        7.0,
        if bg_edit_hov {
            colors::SURFACE_GHOST_HOVER
        } else {
            colors::SURFACE_ELEVATED
        },
        255,
    );
    stroke_rect_rounded(
        canvas,
        d.bg_editor_btn,
        7.0,
        1.0,
        if bg_edit_hov {
            colors::BORDER_STRONG
        } else if expanded_active {
            colors::OMNIBOX_BORDER_FOCUSED
        } else {
            colors::BORDER_DEFAULT
        },
        255,
    );

    let is_default = matches!(state.ntp_prefs.background, NewTabBackground::DefaultDark);
    paint_swatch_card(
        canvas,
        d.bg_default_rect,
        is_default,
        state.home_hovered == Some(HomePageHit::BgDefaultDark),
        colors::NATIVE_HOME_BG,
        true,
    );
    for (preset, rect) in d.bg_ambient_rects {
        let selected = state.ntp_prefs.background == NewTabBackground::Ambient(preset);
        let hovered = state.home_hovered == Some(HomePageHit::BgAmbient(preset));
        paint_swatch_card(
            canvas,
            rect,
            selected,
            hovered,
            preset.swatch_accent(),
            false,
        );
    }

    if let Some(active_rect) = d.bg_active_theme_rect {
        let active_rgb = match &state.ntp_prefs.background {
            NewTabBackground::Ambient(preset) => preset.swatch_accent(),
            NewTabBackground::CustomGradient => state.ntp_prefs.custom_gradient.colors[0],
            _ => colors::ACCENT_INDIGO,
        };
        paint_rect_rounded(
            canvas,
            active_rect,
            10.0,
            if bg_edit_hov {
                colors::SURFACE_CARD_HOVER
            } else {
                0x17_1A_2D
            },
            255,
        );
        stroke_rect_rounded(
            canvas,
            active_rect,
            10.0,
            1.5,
            colors::OMNIBOX_BORDER_FOCUSED,
            255,
        );
        paint_theme_orb(
            canvas,
            (active_rect.x1 + 18) as f32,
            active_rect.center_y() as f32,
            active_rgb,
            false,
        );
    }

    // Custom local image picker + optional Clear button.
    let is_custom = matches!(
        state.ntp_prefs.background,
        NewTabBackground::CustomImage { .. }
    );
    let pick_hov = state.home_hovered == Some(HomePageHit::BgCustomImagePick);
    paint_rect_rounded(
        canvas,
        d.bg_image_pick_rect,
        10.0,
        if pick_hov {
            colors::SURFACE_CARD_HOVER
        } else {
            colors::SURFACE_ELEVATED
        },
        255,
    );
    stroke_rect_rounded(
        canvas,
        d.bg_image_pick_rect,
        10.0,
        if is_custom { 1.5 } else { 1.0 },
        if is_custom {
            colors::OMNIBOX_BORDER_FOCUSED
        } else if pick_hov {
            colors::BORDER_STRONG
        } else {
            colors::BORDER_DEFAULT
        },
        255,
    );
    icons::draw_image_frame(
        canvas,
        (d.bg_image_pick_rect.x1 + 18) as f32,
        d.bg_image_pick_rect.center_y() as f32,
        if is_custom {
            colors::OMNIBOX_BORDER_FOCUSED
        } else {
            colors::TEXT_SECONDARY
        },
    );

    if let Some(clear_rect) = d.bg_image_clear_rect {
        let chov = state.home_hovered == Some(HomePageHit::BgCustomImageClear);
        paint_rect_rounded(
            canvas,
            clear_rect,
            10.0,
            if chov {
                colors::DANGER_GHOST_BG_HOVER
            } else {
                colors::DANGER_GHOST_BG
            },
            255,
        );
        stroke_rect_rounded(
            canvas,
            clear_rect,
            10.0,
            1.0,
            if chov {
                colors::DANGER_GHOST_BORDER_HOVER
            } else {
                colors::DANGER_GHOST_BORDER
            },
            255,
        );
    }

    // Adjustable overlay scrim slider for custom local image.
    if let Some(track) = d.scrim_track_rect {
        let rad = track.height() as f32 * 0.5;
        paint_rect_rounded(canvas, track, rad, colors::SURFACE_GHOST_HOVER, 255);
        let pct = state.ntp_prefs.clamped_scrim_pct();
        let frac = f32::from(pct - MIN_WALLPAPER_SCRIM_PCT)
            / f32::from(MAX_WALLPAPER_SCRIM_PCT - MIN_WALLPAPER_SCRIM_PCT);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let fill_x2 = track.x1 + ((track.width() as f32) * frac).round() as u32;
        if fill_x2 > track.x1 {
            paint_rect_rounded(
                canvas,
                RectPx::new(track.x1, track.y1, fill_x2.min(track.x2), track.y2),
                rad,
                colors::OMNIBOX_BORDER_FOCUSED,
                255,
            );
        }
        let slider_active = state.home_scrim_dragging
            || matches!(state.home_hovered, Some(HomePageHit::ScrimSlider(_)));
        if slider_active {
            canvas.fill_circle(
                fill_x2 as f32,
                track.center_y() as f32,
                11.0,
                colors::OMNIBOX_BORDER_FOCUSED,
                64,
            );
        }
        canvas.fill_circle(
            fill_x2 as f32,
            track.center_y() as f32,
            7.0,
            colors::WHITE,
            255,
        );
        canvas.stroke_circle(
            fill_x2 as f32,
            track.center_y() as f32,
            7.0,
            1.25,
            colors::OMNIBOX_BORDER_FOCUSED,
            255,
        );
        if state.wallpaper_missing {
            let callout = RectPx::new(
                d.panel_rect.x1.saturating_add(18),
                track.y2.saturating_add(12),
                d.panel_rect.x2.saturating_sub(18),
                track.y2.saturating_add(40),
            );
            paint_rect_rounded(canvas, callout, 8.0, colors::DANGER_GHOST_BG, 255);
            stroke_rect_rounded(canvas, callout, 8.0, 1.0, colors::DANGER_GHOST_BORDER, 255);
        }
    }

    canvas.clear_clip_y();
    canvas.set_transform(scale, top);
}

#[allow(clippy::cast_precision_loss)]
fn paint_theme_orb(
    canvas: &mut PixelCanvas<'_>,
    cx: f32,
    cy: f32,
    dot_rgb: u32,
    is_default_dark: bool,
) {
    if is_default_dark {
        canvas.fill_circle(cx, cy, 7.5, colors::NATIVE_HOME_BG, 255);
        canvas.stroke_circle(cx, cy, 7.5, 1.1, 0x4A_4A_5A, 255);
        canvas.stroke_circle(cx, cy, 5.2, 0.9, 0x2A_2A_35, 220);
    } else {
        canvas.fill_circle(cx, cy, 7.5, 0x12_12_1A, 255);
        canvas.fill_circle(cx, cy, 5.6, dot_rgb, 235);
        canvas.stroke_circle(
            cx,
            cy,
            7.5,
            1.0,
            lerp_rgb(dot_rgb, colors::WHITE, 0.30),
            210,
        );
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_swatch_card(
    canvas: &mut PixelCanvas<'_>,
    rect: RectPx,
    selected: bool,
    hovered: bool,
    dot_rgb: u32,
    is_default_dark: bool,
) {
    paint_rect_rounded(
        canvas,
        rect,
        10.0,
        if selected {
            0x17_1A_2D
        } else if hovered {
            colors::SURFACE_CARD_HOVER
        } else {
            colors::SURFACE_ELEVATED
        },
        255,
    );
    stroke_rect_rounded(
        canvas,
        rect,
        10.0,
        if selected { 1.6 } else { 1.0 },
        if selected {
            colors::OMNIBOX_BORDER_FOCUSED
        } else if hovered {
            colors::BORDER_STRONG
        } else {
            colors::BORDER_SUBTLE
        },
        255,
    );
    paint_theme_orb(
        canvas,
        (rect.x1 + 17) as f32,
        rect.center_y() as f32,
        dot_rgb,
        is_default_dark,
    );
    if selected {
        icons::draw_check(
            canvas,
            rect.x2.saturating_sub(14) as f32,
            rect.center_y() as f32,
            0.82,
            colors::OMNIBOX_BORDER_FOCUSED,
        );
    }
}

#[allow(clippy::too_many_lines)]
fn paint_drawer_texts(
    dc: HDC,
    state: &SharedWindowState,
    layout: &HomePageLayout,
    dpi: u32,
    top: i32,
) {
    let sc = |v: u32| to_i32(scale_px_for_dpi(v, dpi)).unwrap_or(0);
    let d = layout.drawer;
    let semibold = if state.semibold_font.is_null() {
        state.ui_font
    } else {
        state.semibold_font
    };
    let old_font = if semibold.is_null() {
        ptr::null_mut()
    } else {
        unsafe { SelectObject(dc, semibold.cast()) }
    };

    // Sticky Header & Footer labels.
    draw_text_rect(
        dc,
        "Customize New Tab",
        sc(d.panel_rect.x1.saturating_add(18)),
        sc(d.panel_rect.y1.saturating_add(14)),
        sc(d.close_btn.x1.saturating_sub(8)),
        sc(d.panel_rect.y1.saturating_add(40)),
        color_from_u32(colors::TEXT_PRIMARY),
        DT_LEFT_ELLIPSIS,
    );

    if !state.small_font.is_null() {
        unsafe { SelectObject(dc, state.small_font.cast()) };
    }
    let reset_hov = state.home_hovered == Some(HomePageHit::DrawerReset);
    draw_text_rect(
        dc,
        "Reset to defaults",
        sc(d.reset_btn.x1),
        sc(d.reset_btn.y1),
        sc(d.reset_btn.x2),
        sc(d.reset_btn.y2),
        color_from_u32(if reset_hov {
            colors::TEXT_PRIMARY
        } else {
            colors::TEXT_SECONDARY
        }),
        DT_CENTER_VCENTER_NOPREFIX,
    );

    // Clip and scroll body text inside `body_clip_rect`.
    let saved = unsafe { SaveDC(dc) };
    let drawer_scroll = state.home_drawer_scroll_y.min(d.max_scroll());
    let scroll_phys = to_i32(scale_px_for_dpi(drawer_scroll, dpi)).unwrap_or(0);
    unsafe {
        IntersectClipRect(
            dc,
            sc(d.body_clip_rect.x1),
            sc(d.body_clip_rect.y1),
            sc(d.body_clip_rect.x2),
            sc(d.body_clip_rect.y2),
        );
        SetViewportOrgEx(dc, 0, -(top.saturating_add(scroll_phys)), ptr::null_mut());
    }

    draw_text_rect(
        dc,
        "VISIBLE SECTIONS",
        sc(d.panel_rect.x1.saturating_add(18)),
        sc(d.section_visible_y),
        sc(d.panel_rect.x2.saturating_sub(18)),
        sc(d.section_visible_y.saturating_add(18)),
        color_from_u32(colors::TEXT_MUTED),
        DT_LEFT_ELLIPSIS,
    );

    let toggle_labels = [
        "Clock & greeting",
        "Search bar",
        "Pinned shortcuts",
        "Most visited",
        "Quick access links",
    ];
    for (idx, (_, row, sw)) in d.toggles.into_iter().enumerate() {
        let label_right = if idx == 0 {
            d.clock_settings_btn.x1.saturating_sub(8)
        } else if idx == 3 && state.ntp_prefs.show_most_visited && state.most_visited.is_empty() {
            let hint_left = sw.x1.saturating_sub(90);
            draw_text_rect(
                dc,
                "No history yet",
                sc(hint_left),
                sc(row.y1),
                sc(sw.x1.saturating_sub(8)),
                sc(row.y2),
                color_from_u32(colors::TEXT_MUTED),
                DT_RIGHT_VCENTER_NOPREFIX,
            );
            hint_left.saturating_sub(6)
        } else {
            sw.x1.saturating_sub(8)
        };
        draw_text_rect(
            dc,
            toggle_labels[idx],
            sc(row.x1.saturating_add(8)),
            sc(row.y1),
            sc(label_right),
            sc(row.y2),
            color_from_u32(colors::TEXT_PRIMARY),
            DT_LEFT_ELLIPSIS,
        );
    }
    draw_text_rect(
        dc,
        "Edit…",
        sc(d.clock_settings_btn.x1),
        sc(d.clock_settings_btn.y1),
        sc(d.clock_settings_btn.x2),
        sc(d.clock_settings_btn.y2),
        color_from_u32(colors::TEXT_PRIMARY),
        DT_CENTER_VCENTER_NOPREFIX,
    );

    draw_text_rect(
        dc,
        "BACKGROUND",
        sc(d.panel_rect.x1.saturating_add(18)),
        sc(d.bg_heading_y),
        sc(d.bg_editor_btn.x1.saturating_sub(8)),
        sc(d.bg_heading_y.saturating_add(18)),
        color_from_u32(colors::TEXT_MUTED),
        DT_LEFT_ELLIPSIS,
    );
    draw_text_rect(
        dc,
        "Themes…",
        sc(d.bg_editor_btn.x1),
        sc(d.bg_editor_btn.y1),
        sc(d.bg_editor_btn.x2),
        sc(d.bg_editor_btn.y2),
        color_from_u32(colors::TEXT_PRIMARY),
        DT_CENTER_VCENTER_NOPREFIX,
    );

    let is_default = matches!(state.ntp_prefs.background, NewTabBackground::DefaultDark);
    draw_text_rect(
        dc,
        "Default Dark",
        sc(d.bg_default_rect.x1.saturating_add(30)),
        sc(d.bg_default_rect.y1),
        sc(d.bg_default_rect
            .x2
            .saturating_sub(if is_default { 22 } else { 6 })),
        sc(d.bg_default_rect.y2),
        color_from_u32(colors::TEXT_PRIMARY),
        DT_LEFT_ELLIPSIS,
    );
    for (preset, rect) in d.bg_ambient_rects {
        let selected = state.ntp_prefs.background == NewTabBackground::Ambient(preset);
        let short = match preset {
            AmbientPreset::MidnightIndigo => "Indigo Glow",
            AmbientPreset::BotanicalEmerald => "Emerald Glow",
            AmbientPreset::ObsidianRose => "Rose Glow",
            _ => preset.label(),
        };
        draw_text_rect(
            dc,
            short,
            sc(rect.x1.saturating_add(30)),
            sc(rect.y1),
            sc(rect.x2.saturating_sub(if selected { 22 } else { 6 })),
            sc(rect.y2),
            color_from_u32(colors::TEXT_PRIMARY),
            DT_LEFT_ELLIPSIS,
        );
    }

    if let Some(active_rect) = d.bg_active_theme_rect {
        let label = match &state.ntp_prefs.background {
            NewTabBackground::Ambient(preset) => format!("Active: {}", preset.label()),
            NewTabBackground::CustomGradient => "Active: Custom theme".to_owned(),
            _ => String::new(),
        };
        draw_text_rect(
            dc,
            &label,
            sc(active_rect.x1.saturating_add(32)),
            sc(active_rect.y1),
            sc(active_rect.x2.saturating_sub(48)),
            sc(active_rect.y2),
            color_from_u32(colors::TEXT_PRIMARY),
            DT_LEFT_ELLIPSIS,
        );
        draw_text_rect(
            dc,
            "Edit ›",
            sc(active_rect.x2.saturating_sub(46)),
            sc(active_rect.y1),
            sc(active_rect.x2.saturating_sub(10)),
            sc(active_rect.y2),
            color_from_u32(colors::TEXT_SECONDARY),
            DT_RIGHT_VCENTER_NOPREFIX,
        );
    }

    let img_label = match &state.ntp_prefs.background {
        NewTabBackground::CustomImage { path } => std::path::Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Custom Image")
            .to_owned(),
        _ => "Choose Local Image…".to_owned(),
    };
    draw_text_rect(
        dc,
        &img_label,
        sc(d.bg_image_pick_rect.x1.saturating_add(34)),
        sc(d.bg_image_pick_rect.y1),
        sc(d.bg_image_pick_rect.x2.saturating_sub(8)),
        sc(d.bg_image_pick_rect.y2),
        color_from_u32(colors::TEXT_PRIMARY),
        DT_LEFT_ELLIPSIS,
    );

    if let Some(clear_rect) = d.bg_image_clear_rect {
        draw_text_rect(
            dc,
            "Clear",
            sc(clear_rect.x1),
            sc(clear_rect.y1),
            sc(clear_rect.x2),
            sc(clear_rect.y2),
            color_from_u32(colors::DANGER_GHOST_TEXT),
            DT_CENTER_VCENTER_NOPREFIX,
        );
    }

    if let Some(track) = d.scrim_track_rect {
        let pct = state.ntp_prefs.clamped_scrim_pct();
        draw_text_rect(
            dc,
            "Dark overlay scrim",
            sc(track.x1),
            sc(d.scrim_label_y),
            sc(track.x2.saturating_sub(42)),
            sc(d.scrim_label_y.saturating_add(18)),
            color_from_u32(colors::TEXT_SECONDARY),
            DT_LEFT_ELLIPSIS,
        );
        draw_text_rect(
            dc,
            &format!("{pct}%"),
            sc(track.x2.saturating_sub(42)),
            sc(d.scrim_label_y),
            sc(track.x2),
            sc(d.scrim_label_y.saturating_add(18)),
            color_from_u32(colors::TEXT_MUTED),
            DT_RIGHT_VCENTER_NOPREFIX,
        );
        if state.wallpaper_missing {
            let callout = RectPx::new(
                d.panel_rect.x1.saturating_add(18),
                track.y2.saturating_add(12),
                d.panel_rect.x2.saturating_sub(18),
                track.y2.saturating_add(40),
            );
            draw_text_rect(
                dc,
                "Image not found — using Default Dark",
                sc(callout.x1.saturating_add(10)),
                sc(callout.y1),
                sc(callout.x2.saturating_sub(10)),
                sc(callout.y2),
                color_from_u32(colors::DANGER_GHOST_TEXT),
                DT_LEFT_ELLIPSIS,
            );
        }
    }

    if saved != 0 {
        unsafe { RestoreDC(dc, saved) };
    }
    if !old_font.is_null() {
        unsafe { SelectObject(dc, old_font) };
    }
}
