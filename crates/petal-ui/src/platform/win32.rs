//! Win32 CPU-only GDI/DIB chrome surface and child `WebContents` container `HWND`.
//!
//! Renders the 72 px (or 98 px with bookmarks bar) frameless CSD top chrome strip and
//! optional zero-renderer native Home/Bookmarks surface using pure CPU `CreateDIBSection` +
//! `BitBlt` with zero GPU, Direct3D, Vulkan, OpenGL, `wgpu`, or `WebView` contexts.

mod branding;
mod default_browser;
mod desktop;
mod import_passwords_view;
mod main_menu;
mod omnibox_popup;
mod tab_motion;
pub use default_browser::{
    is_default_browser, open_default_browser_settings, register_default_browser,
    try_forward_new_window_to_running_instance, try_forward_urls_to_running_instance,
};
pub use desktop::{DesktopChrome, attach_parent_console, dispatch_windows};
pub use import_passwords_view::pick_password_csv_file;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr;
use std::rc::Rc;
use std::sync::Once;
use std::time::Instant;

use petal_core::{ReloadMode, TabId, ThreadAffinityGuard};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, ClientToScreen, CreateCompatibleDC, CreateDIBSection, CreateFontW,
    CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    DrawFocusRect, DrawTextW, EndPaint, ExcludeClipRect, FF_SWISS, FW_NORMAL, FillRect, GdiFlush,
    GetMonitorInfoW, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
    RGBQUAD, RestoreDC, SRCCOPY, SaveDC, ScreenToClient, SelectObject, SetBkColor, SetBkMode,
    SetTextColor, SetViewportOrgEx, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::UI::Accessibility::NotifyWinEvent;
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE,
    TRACKMOUSEEVENT, TrackMouseEvent, VK_ADD, VK_CONTROL, VK_ESCAPE, VK_F5, VK_F6, VK_F11, VK_F12,
    VK_MENU, VK_NUMPAD0, VK_OEM_MINUS, VK_OEM_PLUS, VK_SHIFT, VK_SUBTRACT, VK_TAB,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CS_HREDRAW, CS_VREDRAW, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyMenu, DestroyWindow, EVENT_OBJECT_SHOW, GWL_STYLE, GWLP_USERDATA, GetClientRect,
    GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT,
    HTTOPRIGHT, HWND_TOP, IDC_ARROW, IsWindowVisible, IsZoomed, KillTimer, LoadCursorW, MF_CHECKED,
    MF_GRAYED, MF_SEPARATOR, MF_STRING, MoveWindow, NCCALCSIZE_PARAMS, OBJID_CLIENT, PostMessageW,
    RegisterClassExW, SM_CXFRAME, SM_CXPADDEDBORDER, SM_CYFRAME, SPI_GETCLIENTAREAANIMATION,
    SW_HIDE, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SetTimer, SetWindowLongPtrW,
    SetWindowPlacement, SetWindowPos, SetWindowTextW, ShowWindow, SystemParametersInfoW,
    TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_TOPALIGN, TrackPopupMenu, WINDOWPLACEMENT, WM_APP,
    WM_CANCELMODE, WM_CAPTURECHANGED, WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_DESTROY,
    WM_GETOBJECT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NCCALCSIZE, WM_NCHITTEST, WM_PAINT, WM_SETFOCUS, WM_SETTINGCHANGE, WM_SIZE, WM_TIMER,
    WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};

use crate::NativeWindowChrome;
use crate::accessibility::{LazyAccessibilityBridge, Snapshot, sync_web_request};
use crate::canvas::PixelCanvas;
use crate::focus::{FocusKey, FocusMove, FocusRing, FocusTarget};
use crate::icons;
use crate::model::{
    AudioState, BOOKMARKS_BAR_HEIGHT_PX, CHROME_STRIP_HEIGHT_PX, CHROME_WITH_BOOKMARKS_HEIGHT_PX,
    ChromeViewModel, NativeSurfaceHandle, UiCommand, UiError,
};
use crate::tab_strip::{
    NEW_TAB_BUTTON_WIDTH_PX, TAB_ROW_HEIGHT_PX, TabStripHit, TabStripLayout, VirtualizedTabStrip,
    VisibleTabSlot,
};
use crate::theme::{
    self, BookmarkChipSlot, ChromeGeometry, ICON_BUTTON_RADIUS_PX, OMNIBOX_RADIUS_PX,
    RIGHT_CONTROLS_WIDTH_PX, RgbHex, TAB_PILL_RADIUS_PX, TAB_PILL_VERTICAL_MARGIN_PX, colors,
};
use tab_motion::{TabFrame, TabMotion};

const DEFAULT_DPI: u32 = 96;
const DESKTOP_CHROME_SCALE_DPI: u32 = 120;

fn chrome_logical_px(physical: u32, scale_dpi: u32) -> u32 {
    u32::try_from(u64::from(physical) * u64::from(DEFAULT_DPI) / u64::from(scale_dpi))
        .unwrap_or(u32::MAX)
}
const CHROME_FONT_HEIGHT: i32 = -16;
fn chrome_logical_width(physical: u32, scale_dpi: u32) -> u32 {
    u32::try_from((u64::from(physical) * u64::from(DEFAULT_DPI)).div_ceil(u64::from(scale_dpi)))
        .unwrap_or(u32::MAX)
}
const INSTALL_ACCESSKIT: u32 = WM_APP + 1;
const UIA_ROOT_OBJECT: i32 = -25;
const DT_SINGLELINE_VCENTER: u32 = 0x0000_0024;
const DT_LEFT_ELLIPSIS: u32 = 0x0000_8024;
const EN_SETFOCUS_CODE: u32 = 0x0100;
const EN_KILLFOCUS_CODE: u32 = 0x0200;
const EN_CHANGE_CODE: u32 = 0x0300;
const WM_MOUSELEAVE: u32 = 0x02A3;
const TAB_FRAME_TIMER: usize = 0x5046;
const TAB_FRAME_INTERVAL_MS: u32 = 16;

static REGISTER_CLASS: Once = Once::new();
const CLASS_NAME_UTF16: &[u16] = &[
    b'P' as u16,
    b'e' as u16,
    b't' as u16,
    b'a' as u16,
    b'l' as u16,
    b'C' as u16,
    b'h' as u16,
    b'r' as u16,
    b'o' as u16,
    b'm' as u16,
    b'e' as u16,
    b'W' as u16,
    b'n' as u16,
    b'd' as u16,
    0,
];
const STATIC_CLASS_UTF16: &[u16] = &[
    b'S' as u16,
    b'T' as u16,
    b'A' as u16,
    b'T' as u16,
    b'I' as u16,
    b'C' as u16,
    0,
];

/// Interactive chrome hover target for visual feedback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChromeHover {
    Tab(TabId),
    MuteTab(TabId),
    CloseTab(TabId),
    NewTabButton,
    TabListButton,
    MinButton,
    MaxButton,
    CloseButton,
    BackButton,
    ForwardButton,
    ReloadButton,
    BookmarkStarButton,
    ImportPasswordsButton,
    DownloadsButton,
    MenuButton,
    BookmarksAppsButton,
    BookmarkChip(usize),
}

#[derive(Clone, Copy)]
struct SavedWindowPlacement {
    style: isize,
    placement: WINDOWPLACEMENT,
    was_visible: bool,
}

/// Shared per-window state accessed from both `Win32ChromeWindow` and `wnd_proc`
/// strictly on the owning UI thread.
#[allow(clippy::struct_excessive_bools)]
struct SharedWindowState {
    commands: VecDeque<UiCommand>,
    last_layout: Option<TabStripLayout>,
    last_model: Option<ChromeViewModel>,
    tab_motion: TabMotion,
    tab_timer_armed: bool,
    bookmark_chips: Vec<BookmarkChipSlot>,
    active_tab: Option<TabId>,
    content_hwnd: HWND,
    omnibox_hwnd: HWND,
    history_search_hwnd: HWND,
    focus: FocusRing,
    access: LazyAccessibilityBridge,
    requested_web_tree: Option<TabId>,
    strip_dc: HDC,
    strip_bitmap: HBITMAP,
    strip_old_bitmap: HGDIOBJ,
    dib_bits: *mut u8,
    dib_bytes: usize,
    ui_font: HFONT,
    small_font: HFONT,
    omnibox_brush: HBRUSH,
    last_bitmap_delete_ok: bool,
    chrome_scale_dpi: u32,
    strip_width_px: u32,
    strip_height_px: u32,
    client_width_px: u32,
    client_height_px: u32,
    showing_native_home: bool,
    show_bookmarks_bar: bool,
    omnibox_focused: bool,
    omnibox_programmatic: bool,
    omnibox_allow_inline: bool,
    history_search_focused: bool,
    address_edited: bool,
    is_maximized: bool,
    is_fullscreen: bool,
    saved_placement: Option<SavedWindowPlacement>,
    hovered: Option<ChromeHover>,
    tracking_mouse: bool,
    reload_action: UiCommand,
    native_home_search: String,
    native_home_tile_count: usize,
    native_home_show_bookmarks: bool,
    native_home_show_downloads: bool,
    native_home_show_history: bool,
    native_home_show_import_passwords: bool,
    downloads: Vec<crate::DownloadViewItem>,
    history: Vec<crate::HistoryViewItem>,
    detected_browsers: Vec<crate::DetectedBrowserItem>,
    selected_browser_index: Option<usize>,
    import_feedback: Option<crate::ImportFeedback>,
    saved_passwords: Vec<crate::SavedPasswordViewItem>,
    reveal_passwords: bool,
    import_scroll_y: u32,
    import_hovered: Option<crate::import_layout::ImportPageHit>,
}

impl SharedWindowState {
    fn new(width_px: u32, height_px: u32, chrome_scale_dpi: u32) -> Self {
        Self {
            commands: VecDeque::new(),
            last_layout: None,
            last_model: None,
            tab_motion: TabMotion::new(client_area_animations_enabled()),
            tab_timer_armed: false,
            bookmark_chips: Vec::new(),
            active_tab: None,
            content_hwnd: ptr::null_mut(),
            omnibox_hwnd: ptr::null_mut(),
            history_search_hwnd: ptr::null_mut(),
            focus: FocusRing::default(),
            access: LazyAccessibilityBridge::default(),
            requested_web_tree: None,
            strip_dc: ptr::null_mut(),
            strip_bitmap: ptr::null_mut(),
            strip_old_bitmap: ptr::null_mut(),
            dib_bits: ptr::null_mut(),
            dib_bytes: 0,
            ui_font: ptr::null_mut(),
            small_font: ptr::null_mut(),
            omnibox_brush: ptr::null_mut(),
            last_bitmap_delete_ok: true,
            chrome_scale_dpi,
            strip_width_px: width_px,
            strip_height_px: CHROME_STRIP_HEIGHT_PX,
            client_width_px: width_px,
            client_height_px: height_px,
            showing_native_home: false,
            show_bookmarks_bar: false,
            omnibox_focused: false,
            omnibox_programmatic: false,
            omnibox_allow_inline: false,
            history_search_focused: false,
            address_edited: false,
            is_maximized: false,
            is_fullscreen: false,
            saved_placement: None,
            hovered: None,
            tracking_mouse: false,
            reload_action: UiCommand::Reload(ReloadMode::Normal),
            native_home_search: String::new(),
            native_home_tile_count: 0,
            native_home_show_bookmarks: false,
            native_home_show_downloads: false,
            native_home_show_history: false,
            native_home_show_import_passwords: false,
            downloads: Vec::new(),
            history: Vec::new(),
            detected_browsers: Vec::new(),
            selected_browser_index: None,
            import_feedback: None,
            saved_passwords: Vec::new(),
            reveal_passwords: false,
            import_scroll_y: 0,
            import_hovered: None,
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            ring: self.focus,
            width: self.client_width_px,
            height: self.client_height_px,
            chrome_dpi: self.chrome_scale_dpi,
        }
    }

    fn sync_accessibility(&mut self) -> Option<accesskit_windows::QueuedEvents> {
        let next = if self.access.is_installed() && self.focus.contains(FocusTarget::Web) {
            self.active_tab
        } else {
            None
        };
        sync_web_request(&mut self.requested_web_tree, next, &mut self.commands);
        self.access.set_snapshot(self.snapshot());
        self.access.windows_update()
    }

    fn queue_focus(&mut self, movement: FocusMove) {
        movement.enqueue(self.active_tab, &mut self.commands);
    }

    fn chrome_width(&self) -> u32 {
        chrome_logical_width(self.strip_width_px, self.chrome_scale_dpi)
    }

    fn chrome_height(&self) -> u32 {
        scale_px_for_dpi(self.strip_height_px, self.chrome_scale_dpi)
    }

    fn ensure_fonts_and_brushes(&mut self) {
        if self.ui_font.is_null() {
            self.ui_font = create_segoe_font(
                -to_i32(scale_px_for_dpi(
                    CHROME_FONT_HEIGHT.unsigned_abs(),
                    self.chrome_scale_dpi,
                ))
                .unwrap_or(16),
            );
        }
        if self.small_font.is_null() {
            self.small_font = create_segoe_font(
                -to_i32(scale_px_for_dpi(13, self.chrome_scale_dpi)).unwrap_or(13),
            );
        }
        if self.omnibox_brush.is_null() {
            // SAFETY: Creating cached `#08080A` solid brush for `WM_CTLCOLOREDIT`.
            self.omnibox_brush = unsafe { CreateSolidBrush(color_from_u32(colors::OMNIBOX_FILL)) };
        }
    }

    fn release_gdi(&mut self) {
        // Restore the DC's original stock 1x1 bitmap BEFORE deleting our DIB section so
        // `DeleteObject` reclaims `strip_bitmap` synchronously per Win32 GDI contract.
        if !self.strip_dc.is_null() && !self.strip_old_bitmap.is_null() {
            // SAFETY: `strip_old_bitmap` was returned by `SelectObject` on `strip_dc` on this thread.
            unsafe {
                SelectObject(self.strip_dc, self.strip_old_bitmap);
            }
            self.strip_old_bitmap = ptr::null_mut();
        }
        if !self.strip_bitmap.is_null() {
            // SAFETY: `strip_bitmap` is deselected from `strip_dc` and owned by this thread.
            let deleted = unsafe { DeleteObject(self.strip_bitmap.cast()) };
            self.last_bitmap_delete_ok = deleted != 0;
            self.strip_bitmap = ptr::null_mut();
        }
        if !self.strip_dc.is_null() {
            // SAFETY: `strip_dc` was created by `CreateCompatibleDC` on this thread.
            unsafe {
                DeleteDC(self.strip_dc);
            }
            self.strip_dc = ptr::null_mut();
        }
        self.dib_bits = ptr::null_mut();
        self.dib_bytes = 0;
    }

    fn release_cached_resources(&mut self) {
        self.release_gdi();
        if !self.ui_font.is_null() {
            // SAFETY: Owned HFONT created on this thread.
            unsafe { DeleteObject(self.ui_font.cast()) };
            self.ui_font = ptr::null_mut();
        }
        if !self.small_font.is_null() {
            // SAFETY: Owned HFONT created on this thread.
            unsafe { DeleteObject(self.small_font.cast()) };
            self.small_font = ptr::null_mut();
        }
        if !self.omnibox_brush.is_null() {
            // SAFETY: Owned HBRUSH created on this thread.
            unsafe { DeleteObject(self.omnibox_brush.cast()) };
            self.omnibox_brush = ptr::null_mut();
        }
    }

    fn repaint_from_cached(&self) {
        if self.chrome_scale_dpi != DEFAULT_DPI {
            return;
        }
        if let (Some(model), Some(layout)) = (&self.last_model, &self.last_layout) {
            let geom = ChromeGeometry::compute(self.chrome_width(), model.show_bookmarks_bar);
            self.paint_strip_band(model, layout, &geom, 0);
        }
    }

    fn tab_hit(&self, x: u32, y: u32) -> Option<TabStripHit> {
        let layout = self.last_layout.as_ref()?;
        self.tab_motion.frame(layout, Instant::now()).hit_test(x, y)
    }

    fn sync_tab_timer(&mut self, hwnd: HWND) {
        // SAFETY: This timer belongs to the current window and runs on the UI thread.
        unsafe {
            if self.tab_motion.has_frames() && !self.tab_timer_armed {
                self.tab_timer_armed =
                    SetTimer(hwnd, TAB_FRAME_TIMER, TAB_FRAME_INTERVAL_MS, None) != 0;
                if !self.tab_timer_armed {
                    self.tab_motion.clear_frames();
                }
            } else if !self.tab_motion.has_frames() && self.tab_timer_armed {
                KillTimer(hwnd, TAB_FRAME_TIMER);
                self.tab_timer_armed = false;
            }
        }
    }

    fn paint_strip_to_dib(&mut self, model: &ChromeViewModel, layout: &TabStripLayout) {
        self.ensure_fonts_and_brushes();
        let geom = ChromeGeometry::compute(self.chrome_width(), model.show_bookmarks_bar);
        self.bookmark_chips = if model.show_bookmarks_bar {
            geom.bookmark_chips(&model.native_home.pinned_tiles)
        } else {
            Vec::new()
        };

        if self.chrome_scale_dpi == DEFAULT_DPI {
            self.paint_strip_band(model, layout, &geom, 0);
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn paint_strip_band(
        &self,
        model: &ChromeViewModel,
        layout: &TabStripLayout,
        geom: &ChromeGeometry,
        band_top: i32,
    ) {
        let dc = self.strip_dc;
        if dc.is_null() || self.dib_bits.is_null() {
            return;
        }
        let scale = self.chrome_scale_dpi as f32 / DEFAULT_DPI as f32;
        let tabs = self.tab_motion.frame(layout, Instant::now());

        // Flush GDI access before writing into the same DIB from the CPU.
        unsafe { GdiFlush() };
        // SAFETY: The selected DIB owns these bytes and all accesses use the UI thread.
        let bits = unsafe { std::slice::from_raw_parts_mut(self.dib_bits, self.dib_bytes) };
        let mut canvas = PixelCanvas::new(bits, self.strip_width_px, self.strip_height_px);
        canvas.set_transform(scale, band_top);
        paint_chrome_pixels(
            &mut canvas,
            geom,
            model,
            &tabs,
            &self.bookmark_chips,
            self.hovered,
            self.omnibox_focused,
            self.is_maximized,
        );

        // The GDI font is already sized in physical pixels. Offset its drawing rectangle
        // so the same text layout can be clipped naturally by the current bitmap band.
        unsafe { SetViewportOrgEx(dc, 0, -band_top, ptr::null_mut()) };
        paint_chrome_text(
            dc,
            self.ui_font,
            self.small_font,
            geom,
            model,
            &tabs,
            &self.bookmark_chips,
            self.omnibox_hwnd.is_null(),
            self.chrome_scale_dpi,
        );
        unsafe { SetViewportOrgEx(dc, 0, 0, ptr::null_mut()) };
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_chrome_text(
    dc: HDC,
    ui_font: HFONT,
    small_font: HFONT,
    geom: &ChromeGeometry,
    model: &ChromeViewModel,
    tabs: &TabFrame<'_>,
    chips: &[BookmarkChipSlot],
    draw_omnibox_fallback: bool,
    scale_dpi: u32,
) {
    let scale = |value: i32| {
        to_i32(scale_px_for_dpi(value.unsigned_abs(), scale_dpi)).unwrap_or(value) * value.signum()
    };
    let draw = |dc, text: &str, left: i32, top: i32, right: i32, bottom: i32, color| {
        draw_text_line(
            dc,
            text,
            scale(left),
            scale(top),
            scale(right),
            scale(bottom),
            color,
        );
    };
    let old_font = if ui_font.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: Selecting cached `ui_font` into `dc`.
        unsafe { SelectObject(dc, ui_font.cast()) }
    };

    paint_tab_labels(dc, model, tabs, scale, draw);

    if draw_omnibox_fallback {
        let r = geom.omnibox_edit_rect;
        let (text, fg) = if model.address_bar_text.is_empty() {
            ("Search or enter address", colors::ICON_MUTED)
        } else {
            (model.address_bar_text.as_str(), colors::TEXT_PRIMARY)
        };
        draw(
            dc,
            text,
            to_i32(r.x1).unwrap_or(0),
            to_i32(r.y1).unwrap_or(0),
            to_i32(r.x2).unwrap_or(0),
            to_i32(r.y2).unwrap_or(0),
            color_from_u32(fg),
        );
    }

    if geom.import_passwords_btn.width() >= 64 {
        if !small_font.is_null() {
            // SAFETY: Selecting cached `small_font` into `dc`.
            unsafe { SelectObject(dc, small_font.cast()) };
        }
        let import_active =
            model.showing_native_home && model.native_home.show_import_passwords_view;
        draw(
            dc,
            "Import",
            to_i32(geom.import_passwords_btn.x1.saturating_add(28)).unwrap_or(0),
            to_i32(geom.import_passwords_btn.y1).unwrap_or(0),
            to_i32(geom.import_passwords_btn.x2.saturating_sub(8)).unwrap_or(0),
            to_i32(geom.import_passwords_btn.y2).unwrap_or(0),
            color_from_u32(if import_active {
                colors::WHITE
            } else {
                colors::TEXT_PRIMARY
            }),
        );
    }

    if model.show_bookmarks_bar {
        if !small_font.is_null() {
            // SAFETY: Selecting cached `small_font` into `dc`.
            unsafe { SelectObject(dc, small_font.cast()) };
        }
        for chip in chips {
            if let Some(tile) = model.native_home.pinned_tiles.get(chip.tile_index) {
                let x1 = to_i32(chip.rect.x1.saturating_add(26)).unwrap_or(0);
                let x2 = to_i32(chip.rect.x2.saturating_sub(6)).unwrap_or(x1);
                draw(
                    dc,
                    &tile.title,
                    x1,
                    to_i32(chip.rect.y1).unwrap_or(0),
                    x2,
                    to_i32(chip.rect.y2).unwrap_or(0),
                    color_from_u32(colors::TEXT_SECONDARY),
                );
            }
        }
    }

    if !old_font.is_null() {
        // SAFETY: Restoring previous font on `dc`.
        unsafe { SelectObject(dc, old_font) };
    }
}

fn paint_tab_labels(
    dc: HDC,
    model: &ChromeViewModel,
    tabs: &TabFrame<'_>,
    scale: impl Fn(i32) -> i32,
    draw: impl Fn(HDC, &str, i32, i32, i32, i32, COLORREF),
) {
    let foreground_id = tabs.foreground();
    let foreground = tabs
        .layout
        .visible_tabs
        .iter()
        .find(|slot| Some(slot.tab_id) == foreground_id);
    let saved_dc = foreground.map_or(0, |slot| {
        let x = tabs.visual(slot).x;
        // SAFETY: Temporarily clip background labels where the floating tab covers them.
        unsafe {
            let saved = SaveDC(dc);
            if saved != 0 {
                ExcludeClipRect(
                    dc,
                    scale(x + 3),
                    0,
                    scale(x + to_i32(slot.width_px).unwrap_or(0) - 1),
                    scale(to_i32(TAB_ROW_HEIGHT_PX).unwrap_or(38)),
                );
            }
            saved
        }
    });
    for pill in &tabs.layout.visible_group_pills {
        let label = model
            .groups
            .iter()
            .find(|g| g.id == pill.group_id)
            .map_or("Group", |g| g.label.as_str());
        let x1 = to_i32(pill.x_px).unwrap_or(0);
        let x2 = to_i32(pill.x_px.saturating_add(pill.width_px)).unwrap_or(x1);
        draw(
            dc,
            label,
            x1 + 10,
            5,
            x2 - 8,
            31,
            color_from_u32(colors::WHITE),
        );
    }

    let draw_tab = |slot: &VisibleTabSlot| {
        if !slot.is_pinned
            && let Some(tab) = model.tabs.get(slot.tab_index)
        {
            let visual = tabs.visual(slot);
            let x2 = visual.x + to_i32(slot.width_px).unwrap_or(0);
            let has_audio = slot.audio_state != AudioState::Silent && slot.width_px >= 64;
            let text_left = visual.x + if has_audio { 48 } else { 32 };
            let text_right = (x2 - 32).max(text_left);
            let fg = if slot.is_active {
                color_from_u32(colors::TEXT_PRIMARY)
            } else {
                color_from_u32(colors::TEXT_SECONDARY)
            };
            draw(
                dc,
                &tab.title,
                text_left,
                visual.y_offset,
                text_right,
                36 + visual.y_offset,
                fg,
            );
        }
    };
    for slot in &tabs.layout.visible_tabs {
        if Some(slot.tab_id) != foreground_id {
            draw_tab(slot);
        }
    }
    if saved_dc != 0 {
        // SAFETY: Restore the matching saved DC before drawing the foreground title.
        unsafe { RestoreDC(dc, saved_dc) };
    }
    if let Some(slot) = foreground {
        draw_tab(slot);
    }
}

/// Pure CPU GDI/DIB Win32 browser chrome window with a child `HWND` container
/// for Chromium's `WebContents` native view.
pub struct Win32ChromeWindow {
    guard: ThreadAffinityGuard,
    hwnd: HWND,
    content_hwnd: HWND,
    width_px: u32,
    height_px: u32,
    dib_bits: *mut u8,
    dib_bytes: usize,
    last_show_bookmarks_bar: bool,
    last_showing_native_home: bool,
    state: Rc<RefCell<SharedWindowState>>,
    state_raw: *const RefCell<SharedWindowState>,
}

impl std::fmt::Debug for Win32ChromeWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Win32ChromeWindow")
            .field("hwnd", &(self.hwnd as isize))
            .field("content_hwnd", &(self.content_hwnd as isize))
            .field("width_px", &self.width_px)
            .field("height_px", &self.height_px)
            .field("dib_bytes", &self.dib_bytes)
            .finish_non_exhaustive()
    }
}

impl Win32ChromeWindow {
    /// Creates a new frameless Win32 CPU-rendered chrome window and child `WebContents` container
    /// `HWND` bound to the current UI thread.
    ///
    /// Pass `visible = false` for headless/automated tests.
    pub fn new(title: &str, width_px: u32, height_px: u32, visible: bool) -> Result<Self, UiError> {
        Self::new_with_chrome_scale(title, width_px, height_px, visible, DEFAULT_DPI)
    }

    #[allow(clippy::too_many_lines)]
    fn new_with_chrome_scale(
        title: &str,
        width_px: u32,
        height_px: u32,
        visible: bool,
        scale_dpi: u32,
    ) -> Result<Self, UiError> {
        let chrome_height = scale_px_for_dpi(CHROME_STRIP_HEIGHT_PX, scale_dpi);
        if width_px == 0 || height_px < chrome_height {
            return Err(UiError::InvalidGeometry(format!(
                "viewport {width_px}x{height_px} must be >= 1x{chrome_height}"
            )));
        }
        let w_i32 = to_i32(width_px)?;
        let h_i32 = to_i32(height_px)?;

        ensure_window_class()?;

        let state = Rc::new(RefCell::new(SharedWindowState::new(
            width_px, height_px, scale_dpi,
        )));
        let state_raw = Rc::into_raw(Rc::clone(&state));

        let title_utf16 = to_wide_null(title);
        let style = if visible {
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VISIBLE
        } else {
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN
        };

        // SAFETY: `CLASS_NAME_UTF16` is registered once via `ensure_window_class`,
        // `title_utf16` is null-terminated, and `state_raw` stays alive until `Drop`.
        let hwnd = unsafe {
            let hinstance = GetModuleHandleW(ptr::null());
            CreateWindowExW(
                0,
                CLASS_NAME_UTF16.as_ptr(),
                title_utf16.as_ptr(),
                style,
                100,
                100,
                w_i32,
                h_i32,
                ptr::null_mut(),
                ptr::null_mut(),
                hinstance,
                ptr::null(),
            )
        };

        if hwnd.is_null() {
            // SAFETY: Reclaim the leaked `Rc` count on failure.
            unsafe {
                drop(Rc::from_raw(state_raw));
            }
            return Err(UiError::WindowCreationFailed(
                "CreateWindowExW failed for Win32ChromeWindow".to_owned(),
            ));
        }

        // SAFETY: `hwnd` is a valid window created on this thread. Trigger `WM_NCCALCSIZE`
        // before publishing `GWLP_USERDATA` so constructor frame setup does not queue `Resize`.
        unsafe {
            apply_dwm_frameless_attributes(hwnd);
            SetWindowPos(
                hwnd,
                ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_raw as isize);
        }

        let content_h = to_i32(height_px.saturating_sub(chrome_height))?;
        let strip_h = to_i32(chrome_height)?;

        // SAFETY: Creating a child `STATIC` container HWND for Chromium's `WebContents`.
        let content_hwnd = unsafe {
            let hinstance = GetModuleHandleW(ptr::null());
            CreateWindowExW(
                0,
                STATIC_CLASS_UTF16.as_ptr(),
                ptr::null(),
                WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN,
                0,
                strip_h,
                w_i32,
                content_h,
                hwnd,
                ptr::null_mut(),
                hinstance,
                ptr::null(),
            )
        };

        if content_hwnd.is_null() {
            // SAFETY: Clean up parent window and `Rc` count before returning error.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                DestroyWindow(hwnd);
                drop(Rc::from_raw(state_raw));
            }
            return Err(UiError::WindowCreationFailed(
                "CreateWindowExW failed for child WebContents container HWND".to_owned(),
            ));
        }

        state.borrow_mut().content_hwnd = content_hwnd;

        let mut win = Self {
            guard: ThreadAffinityGuard::current(),
            hwnd,
            content_hwnd,
            width_px,
            height_px,
            dib_bits: ptr::null_mut(),
            dib_bytes: 0,
            last_show_bookmarks_bar: false,
            last_showing_native_home: false,
            state,
            state_raw,
        };

        win.rebuild_strip_dib(width_px, CHROME_STRIP_HEIGHT_PX)?;
        Ok(win)
    }

    /// Returns the top-level Win32 `HWND` cast to `isize`.
    pub fn parent_hwnd(&self) -> isize {
        self.guard.assert_same_thread();
        self.hwnd as isize
    }

    /// Returns the child `WebContents` container `HWND` cast to `isize`.
    pub fn content_hwnd(&self) -> isize {
        self.guard.assert_same_thread();
        self.content_hwnd as isize
    }

    /// Returns the current window DPI reported by `GetDpiForWindow` (defaults to `96`).
    pub fn window_dpi(&self) -> u32 {
        self.guard.assert_same_thread();
        // SAFETY: `self.hwnd` is a valid HWND owned by this thread.
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if dpi == 0 { DEFAULT_DPI } else { dpi }
    }

    /// Install or release the window's accessibility provider on demand.
    pub fn set_accessibility_enabled(&mut self, enabled: bool) {
        self.guard.assert_same_thread();
        let events = set_accessibility(self.hwnd, &self.state, enabled);
        raise(events);
    }

    /// Whether the platform accessibility provider has been installed.
    pub fn accessibility_installed(&self) -> bool {
        self.state.borrow().access.is_installed()
    }

    /// Number of nodes published to the platform provider.
    pub fn accessibility_node_count(&self) -> usize {
        self.state.borrow().access.node_count()
    }

    /// Current keyboard focus in the native ring.
    pub fn focus_target(&self) -> FocusTarget {
        self.state.borrow().focus.target()
    }

    /// Return focus from the DOM traversal boundary.
    pub fn return_focus_from_web(&mut self, reverse: bool) {
        self.guard.assert_same_thread();
        let movement = self.state.borrow_mut().focus.return_from_web(reverse);
        apply_focus(self.hwnd, &self.state, movement);
    }

    /// Handle a pane shortcut forwarded from the active `WebContents`.
    pub fn focus_chrome_from_web(&mut self) {
        self.guard.assert_same_thread();
        let movement = self.state.borrow_mut().focus.focus(FocusTarget::Address);
        if let Some(movement) = movement {
            apply_focus(self.hwnd, &self.state, movement);
        }
    }

    /// Processes a synthetic or OS pointer click at `(x_px, y_px)` against the most recently
    /// rendered [`TabStripLayout`] and queues the resulting [`UiCommand`].
    pub fn handle_click_at(&mut self, x_px: u32, y_px: u32) -> Option<TabStripHit> {
        self.guard.assert_same_thread();
        let mut state = self.state.borrow_mut();
        let x_px = chrome_logical_px(x_px, state.chrome_scale_dpi);
        let y_px = chrome_logical_px(y_px, state.chrome_scale_dpi);
        let hit = state.tab_hit(x_px, y_px);
        if let Some(target) = hit {
            state.commands.push_back(command_for_hit(target));
        }
        hit
    }

    /// Processes a keyboard accelerator event using the active tab context and queues any
    /// matching [`UiCommand`].
    pub fn handle_key_accelerator(
        &mut self,
        vk: u16,
        ctrl: bool,
        shift: bool,
        alt: bool,
    ) -> Option<UiCommand> {
        self.guard.assert_same_thread();
        let mut state = self.state.borrow_mut();
        if let Some(key) = focus_key(vk, ctrl, shift, alt) {
            let movement = state.focus.navigate(key)?;
            drop(state);
            apply_focus(self.hwnd, &self.state, movement);
            return None;
        }
        let cmd = translate_accelerator(vk, ctrl, shift, alt, state.active_tab);
        if let Some(ref c) = cmd {
            state.commands.push_back(c.clone());
        }
        cmd
    }

    fn rebuild_strip_dib(&mut self, width_px: u32, strip_height_px: u32) -> Result<(), UiError> {
        let byte_len = (width_px as usize)
            .checked_mul(strip_height_px as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| UiError::InvalidGeometry("DIB strip size overflow".to_owned()))?;
        // Validate Win32 GDI signed dimensions BEFORE releasing the active DIB or allocating a DC
        // so invalid geometry never destroys the live strip or leaks an `HDC`.
        let width_i32 = to_i32(width_px)?;
        let height_i32 = to_i32(strip_height_px)?;
        if width_i32 <= 0 || height_i32 <= 0 {
            return Err(UiError::InvalidGeometry(format!(
                "DIB strip dimensions {width_px}x{strip_height_px} must be positive"
            )));
        }

        let mut state = self.state.borrow_mut();
        state.release_gdi();
        self.dib_bits = ptr::null_mut();
        self.dib_bytes = 0;

        // SAFETY: Creating a CPU-only memory DC and top-down 32bpp BGRA DIB section.
        let dc = unsafe { CreateCompatibleDC(ptr::null_mut()) };
        if dc.is_null() {
            return Err(UiError::WindowCreationFailed(
                "CreateCompatibleDC failed".to_owned(),
            ));
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
                biWidth: width_i32,
                // Negative height selects a top-down DIB matching screen coordinates.
                biHeight: -height_i32,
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
        // SAFETY: `dc` is valid and `bmi` is a properly initialized 32bpp `BITMAPINFO`.
        let bitmap = unsafe {
            CreateDIBSection(
                dc,
                &raw const bmi,
                DIB_RGB_COLORS,
                &raw mut bits_ptr,
                ptr::null_mut(),
                0,
            )
        };

        if bitmap.is_null() || bits_ptr.is_null() {
            // SAFETY: Clean up any partially allocated bitmap and the memory DC on failure.
            unsafe {
                if !bitmap.is_null() {
                    DeleteObject(bitmap.cast());
                }
                DeleteDC(dc);
            }
            return Err(UiError::WindowCreationFailed(
                "CreateDIBSection failed".to_owned(),
            ));
        }

        // SAFETY: Selecting `bitmap` into `dc` on the owning thread and preserving the stock bitmap
        // so `release_gdi` can deselect `bitmap` before `DeleteObject`.
        let old_bitmap = unsafe { SelectObject(dc, bitmap.cast()) };
        let hgdi_error = ptr::without_provenance_mut::<c_void>(usize::MAX);
        if old_bitmap.is_null() || old_bitmap == hgdi_error {
            // SAFETY: Selection failed; `bitmap` is not selected into `dc`, so deleting both is safe.
            unsafe {
                DeleteObject(bitmap.cast());
                DeleteDC(dc);
            }
            return Err(UiError::WindowCreationFailed(
                "SelectObject failed for strip DIB".to_owned(),
            ));
        }

        state.strip_dc = dc;
        state.strip_bitmap = bitmap;
        state.strip_old_bitmap = old_bitmap;
        state.dib_bits = bits_ptr.cast::<u8>();
        state.dib_bytes = byte_len;
        state.strip_width_px = width_px;
        state.strip_height_px = strip_height_px;
        self.dib_bits = bits_ptr.cast::<u8>();
        self.dib_bytes = byte_len;
        Ok(())
    }

    fn sync_child_container(&self, show_bookmarks_bar: bool, showing_native_home: bool) {
        let (x, y, w, h) = self.content_bounds_px(show_bookmarks_bar);
        if let (Ok(xi), Ok(yi), Ok(wi), Ok(hi)) = (to_i32(x), to_i32(y), to_i32(w), to_i32(h)) {
            // SAFETY: `self.content_hwnd` is a valid child HWND on this thread.
            unsafe {
                MoveWindow(self.content_hwnd, xi, yi, wi, hi, 1);
                ShowWindow(
                    self.content_hwnd,
                    if showing_native_home {
                        SW_HIDE
                    } else {
                        SW_SHOW
                    },
                );
            }
        }
        let (history_hwnd, show_history, is_fullscreen, logical_w, dpi) = {
            let state = self.state.borrow();
            (
                state.history_search_hwnd,
                showing_native_home && state.native_home_show_history,
                state.is_fullscreen,
                state.chrome_width(),
                state.chrome_scale_dpi,
            )
        };
        if !history_hwnd.is_null() {
            if show_history && !is_fullscreen {
                let top_logical = if show_bookmarks_bar {
                    CHROME_WITH_BOOKMARKS_HEIGHT_PX
                } else {
                    CHROME_STRIP_HEIGHT_PX
                };
                let (bx1, by1, bx2, by2) = history_search_box_logical(logical_w, top_logical);
                let ex1 = scale_px_for_dpi(bx1 + 12, dpi);
                let ey1 = scale_px_for_dpi(by1 + 8, dpi);
                let ex2 = scale_px_for_dpi(bx2.saturating_sub(32), dpi);
                let ey2 = scale_px_for_dpi(by2.saturating_sub(6), dpi);
                if let (Ok(ex), Ok(ey), Ok(ew), Ok(eh)) = (
                    to_i32(ex1),
                    to_i32(ey1),
                    to_i32(ex2.saturating_sub(ex1)),
                    to_i32(ey2.saturating_sub(ey1)),
                ) {
                    // SAFETY: `history_hwnd` is a valid child EDIT control on this thread.
                    unsafe {
                        MoveWindow(history_hwnd, ex, ey, ew.max(40), eh.max(18), 1);
                        ShowWindow(history_hwnd, SW_SHOW);
                    }
                }
            } else {
                // SAFETY: `history_hwnd` is a valid child EDIT control on this thread.
                unsafe {
                    ShowWindow(history_hwnd, SW_HIDE);
                }
            }
        }
    }

    fn sync_client_dimensions_from_hwnd(&mut self) -> Result<(), UiError> {
        // SAFETY: `GetClientRect` inspects the client rectangle of `self.hwnd` on this thread.
        let mut rect: RECT = unsafe { zeroed() };
        if unsafe { GetClientRect(self.hwnd, &raw mut rect) } != 0
            && rect.right > 0
            && rect.bottom > 0
        {
            self.set_viewport_size(rect.right.unsigned_abs(), rect.bottom.unsigned_abs())?;
        }
        Ok(())
    }
}

impl crate::NativeWindowChrome for Win32ChromeWindow {
    fn surface_handle(&self) -> NativeSurfaceHandle {
        self.guard.assert_same_thread();
        NativeSurfaceHandle::Win32Hwnd(self.content_hwnd as isize)
    }

    fn backend_name(&self) -> &'static str {
        "win32-gdi-cpu"
    }

    fn uses_cpu_rendering_only(&self) -> bool {
        true
    }

    fn set_viewport_size(&mut self, width_px: u32, height_px: u32) -> Result<(), UiError> {
        self.guard.assert_same_thread();
        let (chrome_height, is_fullscreen) = {
            let state = self.state.borrow();
            (
                scale_px_for_dpi(CHROME_STRIP_HEIGHT_PX, state.chrome_scale_dpi),
                state.is_fullscreen,
            )
        };
        let min_height = if is_fullscreen { 1 } else { chrome_height };
        if width_px == 0 || height_px < min_height {
            return Err(UiError::InvalidGeometry(format!(
                "viewport {width_px}x{height_px} must be >= 1x{min_height}"
            )));
        }
        let _ = to_i32(width_px)?;
        let _ = to_i32(height_px)?;

        let strip_h = if self.last_show_bookmarks_bar {
            CHROME_STRIP_HEIGHT_PX + BOOKMARKS_BAR_HEIGHT_PX
        } else {
            CHROME_STRIP_HEIGHT_PX
        };
        let needs_dib_rebuild = {
            let state = self.state.borrow();
            state.strip_bitmap.is_null()
                || state.strip_width_px != width_px
                || state.strip_height_px != strip_h
        };
        if needs_dib_rebuild {
            self.rebuild_strip_dib(width_px, strip_h)?;
        }

        self.width_px = width_px;
        self.height_px = height_px;
        {
            let mut state = self.state.borrow_mut();
            state.client_width_px = width_px;
            state.client_height_px = height_px;
            // SAFETY: Querying window maximize state on the owning thread.
            state.is_maximized = unsafe { IsZoomed(self.hwnd) } != 0;
        }
        self.sync_child_container(self.last_show_bookmarks_bar, self.last_showing_native_home);
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn render(&mut self, model: &ChromeViewModel) -> Result<TabStripLayout, UiError> {
        self.guard.assert_same_thread();
        let strip_h = model.chrome_height_px();
        let needs_dib_rebuild = {
            let state = self.state.borrow();
            state.strip_bitmap.is_null()
                || state.strip_width_px != self.width_px
                || state.strip_height_px != strip_h
        };
        if needs_dib_rebuild {
            self.rebuild_strip_dib(self.width_px, strip_h)?;
        }

        let layout = VirtualizedTabStrip::compute_layout_with_reserve(
            self.state.borrow().chrome_width(),
            RIGHT_CONTROLS_WIDTH_PX,
            model.scroll_offset_px,
            &model.tabs,
            &model.groups,
        );

        let active_tab = model.tabs.iter().find(|t| t.is_active).map(|t| t.id);
        let events = {
            let mut state = self.state.borrow_mut();
            let SharedWindowState {
                last_layout,
                last_model,
                tab_motion,
                ..
            } = &mut *state;
            if let Some(previous) = last_layout {
                let opened = active_tab.filter(|id| {
                    last_model.as_ref().is_some_and(|old| {
                        old.tabs.len() < model.tabs.len()
                            && !old.tabs.iter().any(|tab| tab.id == *id)
                    })
                });
                tab_motion.sync_layout(previous, &layout, opened, Instant::now());
            }
            state.sync_tab_timer(self.hwnd);
            state.last_layout = Some(layout.clone());
            state.last_model = Some(model.clone());
            state.active_tab = active_tab;
            state.showing_native_home = model.showing_native_home;
            state.show_bookmarks_bar = model.show_bookmarks_bar;
            // SAFETY: Querying window maximize state on the owning thread.
            state.is_maximized = unsafe { IsZoomed(self.hwnd) } != 0;
            state.reload_action = if model.is_loading {
                UiCommand::Stop
            } else {
                UiCommand::Reload(ReloadMode::Normal)
            };
            state
                .native_home_search
                .clone_from(&model.native_home.search_query);
            state.native_home_tile_count = model.native_home.pinned_tiles.len();
            state.native_home_show_bookmarks = model.native_home.show_bookmarks_view;
            state.native_home_show_downloads = model.native_home.show_downloads_view;
            state.native_home_show_history = model.native_home.show_history_view;
            state.native_home_show_import_passwords = model.native_home.show_import_passwords_view;
            state.downloads.clone_from(&model.native_home.downloads);
            state.history.clone_from(&model.native_home.history);
            state
                .detected_browsers
                .clone_from(&model.native_home.detected_browsers);
            state.selected_browser_index = model.native_home.selected_browser_index;
            state
                .import_feedback
                .clone_from(&model.native_home.import_feedback);
            state
                .saved_passwords
                .clone_from(&model.native_home.saved_passwords);
            state.reveal_passwords = model.native_home.reveal_passwords;
            if model.native_home.show_import_passwords_view {
                let chrome_top = if state.is_fullscreen {
                    0
                } else {
                    model.chrome_height_px()
                };
                let import_layout = crate::import_layout::ImportPageLayout::compute(
                    state.chrome_width(),
                    0,
                    &model.native_home,
                );
                let view_h = chrome_logical_px(state.client_height_px, state.chrome_scale_dpi)
                    .saturating_sub(chrome_top);
                let max_scroll = import_layout.total_content_height.saturating_sub(view_h);
                state.import_scroll_y = state.import_scroll_y.min(max_scroll);
            } else {
                state.import_scroll_y = 0;
                state.import_hovered = None;
            }
            state.focus.configure(
                model.show_bookmarks_bar,
                active_tab.is_some() && !model.showing_native_home,
            );
            state.paint_strip_to_dib(model, &layout);
            state.sync_accessibility()
        };
        raise(events);

        self.last_show_bookmarks_bar = model.show_bookmarks_bar;
        self.last_showing_native_home = model.showing_native_home;

        self.sync_child_container(model.show_bookmarks_bar, model.showing_native_home);

        // SAFETY: `self.hwnd` is a valid HWND owned by this thread.
        unsafe {
            InvalidateRect(self.hwnd, ptr::null(), 0);
        }

        Ok(layout)
    }

    fn handle_web_focus_request(&mut self, tab: TabId, reverse: Option<bool>) {
        let is_active_web = {
            let state = self.state.borrow();
            !state.showing_native_home && state.active_tab == Some(tab)
        };
        if is_active_web {
            if let Some(reverse) = reverse {
                self.return_focus_from_web(reverse);
            } else {
                self.focus_chrome_from_web();
            }
        }
    }

    fn drain_commands(&mut self) -> Vec<UiCommand> {
        self.guard.assert_same_thread();
        let movement = {
            let mut state = self.state.borrow_mut();
            state
                .access
                .take_focus_request()
                .and_then(|target| state.focus.focus(target))
        };
        if let Some(movement) = movement {
            apply_focus(self.hwnd, &self.state, movement);
        }
        self.state.borrow_mut().commands.drain(..).collect()
    }

    fn content_bounds_px(&self, show_bookmarks_bar: bool) -> (u32, u32, u32, u32) {
        self.guard.assert_same_thread();
        if self.state.borrow().is_fullscreen {
            return (0, 0, self.width_px, self.height_px);
        }
        let chrome_h = if show_bookmarks_bar {
            CHROME_STRIP_HEIGHT_PX + BOOKMARKS_BAR_HEIGHT_PX
        } else {
            CHROME_STRIP_HEIGHT_PX
        };
        let chrome_h = scale_px_for_dpi(chrome_h, self.state.borrow().chrome_scale_dpi);
        (
            0,
            chrome_h,
            self.width_px,
            self.height_px.saturating_sub(chrome_h),
        )
    }

    #[allow(clippy::too_many_lines)]
    fn set_fullscreen(&mut self, fullscreen: bool) -> Result<(), UiError> {
        self.guard.assert_same_thread();
        if self.state.borrow().is_fullscreen == fullscreen {
            return Ok(());
        }
        if fullscreen {
            let omnibox_hwnd = self.state.borrow().omnibox_hwnd;
            // SAFETY: `self.hwnd` is a valid top-level window owned by this UI thread.
            let (style, placement, was_visible, monitor_rect) = unsafe {
                let style = GetWindowLongPtrW(self.hwnd, GWL_STYLE);
                let mut placement: WINDOWPLACEMENT = zeroed();
                placement.length = u32::try_from(size_of::<WINDOWPLACEMENT>()).unwrap_or(44);
                GetWindowPlacement(self.hwnd, &raw mut placement);
                let was_visible = IsWindowVisible(self.hwnd) != 0;
                let mut monitor_rect = RECT {
                    left: 0,
                    top: 0,
                    right: to_i32(self.width_px).unwrap_or(1100),
                    bottom: to_i32(self.height_px).unwrap_or(760),
                };
                let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
                if !monitor.is_null() {
                    let mut info: MONITORINFO = zeroed();
                    info.cbSize = u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40);
                    if GetMonitorInfoW(monitor, &raw mut info) != 0 {
                        monitor_rect = info.rcMonitor;
                    }
                }
                (style, placement, was_visible, monitor_rect)
            };
            {
                let mut state = self.state.borrow_mut();
                state.saved_placement = Some(SavedWindowPlacement {
                    style,
                    placement,
                    was_visible,
                });
                state.is_fullscreen = true;
                state.hovered = None;
            }
            // SAFETY: State borrow is dropped before Win32 calls that may synchronously dispatch
            // `WM_SIZE` on `self.hwnd`.
            unsafe {
                if !omnibox_hwnd.is_null() {
                    ShowWindow(omnibox_hwnd, SW_HIDE);
                }
                set_dwm_window_attributes(self.hwnd, false, false);
                let overlapped =
                    isize::try_from(i32::from_ne_bytes(WS_OVERLAPPEDWINDOW.to_ne_bytes()))
                        .unwrap_or(0);
                let popup =
                    isize::try_from(i32::from_ne_bytes(WS_POPUP.to_ne_bytes())).unwrap_or(0);
                let popup_style = (style & !overlapped) | popup;
                SetWindowLongPtrW(self.hwnd, GWL_STYLE, popup_style);
                let flags = SWP_NOOWNERZORDER
                    | SWP_FRAMECHANGED
                    | if was_visible { 0 } else { SWP_NOACTIVATE };
                SetWindowPos(
                    self.hwnd,
                    HWND_TOP,
                    monitor_rect.left,
                    monitor_rect.top,
                    monitor_rect.right - monitor_rect.left,
                    monitor_rect.bottom - monitor_rect.top,
                    flags,
                );
            }
        } else {
            let (saved, omnibox_hwnd) = {
                let mut state = self.state.borrow_mut();
                state.is_fullscreen = false;
                (state.saved_placement.take(), state.omnibox_hwnd)
            };
            // SAFETY: State borrow is dropped before restoring style/placement on `self.hwnd`.
            unsafe {
                if let Some(mut saved) = saved {
                    SetWindowLongPtrW(self.hwnd, GWL_STYLE, saved.style);
                    if !saved.was_visible {
                        saved.placement.showCmd = u32::try_from(SW_HIDE).unwrap_or(0);
                    }
                    SetWindowPlacement(self.hwnd, &raw const saved.placement);
                }
                set_dwm_window_attributes(self.hwnd, true, true);
                SetWindowPos(
                    self.hwnd,
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE
                        | SWP_NOSIZE
                        | SWP_NOZORDER
                        | SWP_NOOWNERZORDER
                        | SWP_FRAMECHANGED
                        | SWP_NOACTIVATE,
                );
                if !omnibox_hwnd.is_null() {
                    ShowWindow(omnibox_hwnd, SW_SHOW);
                }
            }
        }
        self.sync_client_dimensions_from_hwnd()?;
        self.sync_child_container(self.last_show_bookmarks_bar, self.last_showing_native_home);
        // SAFETY: `self.hwnd` is a valid HWND owned by this thread.
        unsafe {
            InvalidateRect(self.hwnd, ptr::null(), 0);
        }
        Ok(())
    }

    fn is_fullscreen(&self) -> bool {
        self.guard.assert_same_thread();
        self.state.borrow().is_fullscreen
    }

    fn framebuffer_bytes(&self) -> usize {
        self.guard.assert_same_thread();
        self.dib_bytes
    }
}

impl Drop for Win32ChromeWindow {
    fn drop(&mut self) {
        self.guard.assert_same_thread();
        {
            let mut state = self.state.borrow_mut();
            state.tab_motion.clear_frames();
            state.sync_tab_timer(self.hwnd);
            state.access.deactivate();
            state.release_cached_resources();
        }
        self.dib_bits = ptr::null_mut();
        self.dib_bytes = 0;

        if !self.content_hwnd.is_null() {
            // SAFETY: `content_hwnd` is a valid child HWND created on this thread.
            unsafe {
                DestroyWindow(self.content_hwnd);
            }
            self.content_hwnd = ptr::null_mut();
        }

        if !self.hwnd.is_null() {
            default_browser::unmark_interactive_window(self.hwnd);
            // SAFETY: Clear `GWLP_USERDATA` before destroying `hwnd` and releasing `state_raw`.
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
            self.hwnd = ptr::null_mut();
        }

        if !self.state_raw.is_null() {
            // SAFETY: Reclaim the `Rc` clone created in `Win32ChromeWindow::new`.
            unsafe {
                drop(Rc::from_raw(self.state_raw));
            }
            self.state_raw = ptr::null();
        }
    }
}

/// Scales a logical pixel measurement by the given Win32 DPI (base `96` DPI).
pub const fn scale_px_for_dpi(logical_px: u32, dpi: u32) -> u32 {
    let effective_dpi = if dpi == 0 { DEFAULT_DPI } else { dpi };
    (logical_px.saturating_mul(effective_dpi) + (DEFAULT_DPI / 2)) / DEFAULT_DPI
}

/// Maps a [`TabStripHit`] from [`VirtualizedTabStrip::hit_test`] into a [`UiCommand`].
pub const fn command_for_hit(hit: TabStripHit) -> UiCommand {
    match hit {
        TabStripHit::Tab(id) => UiCommand::SelectTab(id),
        TabStripHit::CloseButton(id) => UiCommand::CloseTab(id),
        TabStripHit::PinToggle(id) => UiCommand::TogglePin(id),
        TabStripHit::MuteToggle(id) => UiCommand::ToggleMute(id),
        TabStripHit::GroupPill(gid) => UiCommand::ToggleGroupCollapse(gid),
        TabStripHit::NewTabButton => UiCommand::NewTab,
    }
}

/// Translates a Win32 virtual-key + modifier chord into a browser [`UiCommand`].
///
/// Covers `Ctrl+T`, `Ctrl+W`, `Ctrl+Shift+T`, `Ctrl+L`, `Ctrl+H`, `Ctrl+J`, `Ctrl+F`,
/// `Ctrl+P`, `Ctrl+S`, `Ctrl+R`, `Ctrl+Shift+R`, `Ctrl+D`, `Ctrl+Plus`/`Ctrl+Minus`/`Ctrl+0`,
/// `F5`, `F11`, `F12`, and `Shift+Esc`.
pub const fn translate_accelerator(
    vk: u16,
    ctrl: bool,
    shift: bool,
    alt: bool,
    active_tab: Option<TabId>,
) -> Option<UiCommand> {
    if alt {
        return match vk {
            0x25 => Some(UiCommand::GoBack),
            0x27 => Some(UiCommand::GoForward),
            _ => None,
        };
    }

    if ctrl && !shift {
        return match vk {
            0x4e => Some(UiCommand::NewWindow),
            0x54 => Some(UiCommand::NewTab),
            0x57 => match active_tab {
                Some(id) => Some(UiCommand::CloseTab(id)),
                None => None,
            },
            0x44 => Some(UiCommand::ToggleBookmark),
            0x48 => Some(UiCommand::OpenHistory),
            0x4D => match active_tab {
                Some(id) => Some(UiCommand::ToggleMute(id)),
                None => None,
            },
            VK_TAB => Some(UiCommand::NextTab),
            0x4C => Some(UiCommand::FocusAddressBar),
            0x4A => Some(UiCommand::OpenDownloads),
            0x46 => Some(UiCommand::OpenFindInPage),
            0x50 => Some(UiCommand::PrintToPdf),
            0x53 => Some(UiCommand::SavePage),
            0x52 => Some(UiCommand::Reload(ReloadMode::Normal)),
            VK_OEM_PLUS | VK_ADD => Some(UiCommand::ZoomDelta(0.1)),
            VK_OEM_MINUS | VK_SUBTRACT => Some(UiCommand::ZoomDelta(-0.1)),
            0x30 | VK_NUMPAD0 => Some(UiCommand::ZoomReset),
            _ => None,
        };
    }

    if ctrl && shift {
        return match vk {
            0x54 => Some(UiCommand::ReopenClosedTab),
            0x4e => Some(UiCommand::NewPrivateTab),
            0x4d => Some(UiCommand::MergeWindows),
            0x4f => Some(UiCommand::OpenBookmarks),
            0x4b => match active_tab {
                Some(id) => Some(UiCommand::ToggleKeepActive(id)),
                None => None,
            },
            0x42 => Some(UiCommand::ToggleShields),
            0x52 => Some(UiCommand::Reload(ReloadMode::BypassingCache)),
            _ => None,
        };
    }

    if !ctrl && shift && vk == VK_ESCAPE {
        return Some(UiCommand::OpenTaskManager);
    }

    if !ctrl && vk == VK_F5 {
        return Some(UiCommand::Reload(if shift {
            ReloadMode::BypassingCache
        } else {
            ReloadMode::Normal
        }));
    }

    if !ctrl && !shift && vk == VK_F11 {
        return Some(UiCommand::ToggleFullscreen);
    }

    if !ctrl && !shift && vk == VK_F12 {
        return Some(UiCommand::ToggleDevTools);
    }

    None
}

unsafe fn apply_dwm_frameless_attributes(hwnd: HWND) {
    // SAFETY: `hwnd` is a valid top-level window on this thread.
    unsafe {
        set_dwm_window_attributes(hwnd, true, true);
    }
}

unsafe fn set_dwm_window_attributes(hwnd: HWND, round_corners: bool, include_border: bool) {
    type DwmSetWindowAttributeFn = unsafe extern "system" fn(
        hwnd: HWND,
        dw_attribute: u32,
        pv_attribute: *const c_void,
        cb_attribute: u32,
    ) -> i32;

    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_DONOTROUND: u32 = 1;
    const DWMWCP_ROUND: u32 = 2;
    const DWMWA_BORDER_COLOR: u32 = 34;

    let dll_name = to_wide_null("dwmapi.dll");
    // SAFETY: Loading standard system `dwmapi.dll` if present on Windows 11.
    let module = unsafe { LoadLibraryW(dll_name.as_ptr()) };
    if module.is_null() {
        return;
    }
    // SAFETY: Resolving `DwmSetWindowAttribute` symbol from `dwmapi.dll`.
    let proc = unsafe { GetProcAddress(module, c"DwmSetWindowAttribute".as_ptr().cast()) };
    if let Some(func) = proc {
        // SAFETY: Signature matches Win32 `DwmSetWindowAttribute`.
        let set_attr: DwmSetWindowAttributeFn = unsafe { std::mem::transmute(func) };
        let corner_pref: u32 = if round_corners {
            DWMWCP_ROUND
        } else {
            DWMWCP_DONOTROUND
        };
        let border: COLORREF = color_from_u32(colors::BORDER_SUBTLE);
        // SAFETY: `hwnd` is a valid top-level window on this thread.
        unsafe {
            let _ = set_attr(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const corner_pref).cast(),
                4,
            );
            if include_border {
                let _ = set_attr(hwnd, DWMWA_BORDER_COLOR, (&raw const border).cast(), 4);
            }
        }
    }
}

fn create_segoe_font(height: i32) -> HFONT {
    let face = to_wide_null("Segoe UI");
    // SAFETY: `CreateFontW` creates a standard ClearType GDI font owned by caller.
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            i32::try_from(FW_NORMAL).unwrap_or(400),
            0,
            0,
            0,
            u32::from(DEFAULT_CHARSET),
            u32::from(OUT_DEFAULT_PRECIS),
            u32::from(CLIP_DEFAULT_PRECIS),
            u32::from(CLEARTYPE_QUALITY),
            u32::from(DEFAULT_PITCH | FF_SWISS),
            face.as_ptr(),
        )
    }
}

fn ensure_window_class() -> Result<(), UiError> {
    let mut registered = true;
    REGISTER_CLASS.call_once(|| {
        // SAFETY: Registering the Win32 window class once per process.
        unsafe {
            let hinstance = GetModuleHandleW(ptr::null());
            let cursor = LoadCursorW(ptr::null_mut(), IDC_ARROW);
            let wc = WNDCLASSEXW {
                cbSize: u32::try_from(size_of::<WNDCLASSEXW>()).unwrap_or(80),
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: branding::window_icon(hinstance, false),
                hCursor: cursor,
                hbrBackground: ptr::null_mut(),
                lpszMenuName: ptr::null(),
                lpszClassName: CLASS_NAME_UTF16.as_ptr(),
                hIconSm: branding::window_icon(hinstance, true),
            };
            if RegisterClassExW(&raw const wc) == 0 {
                registered = false;
            }
        }
    });

    if registered {
        Ok(())
    } else {
        Err(UiError::WindowCreationFailed(
            "RegisterClassExW failed for PetalChromeWnd".to_owned(),
        ))
    }
}

fn focus_key(vk: u16, ctrl: bool, shift: bool, alt: bool) -> Option<FocusKey> {
    match (vk, ctrl || alt, shift) {
        (VK_TAB, false, false) => Some(FocusKey::Forward),
        (VK_TAB, false, true) => Some(FocusKey::Backward),
        (VK_F6, false, _) => Some(FocusKey::Pane),
        _ => None,
    }
}

fn raise(events: Option<accesskit_windows::QueuedEvents>) {
    if let Some(events) = events {
        events.raise();
    }
}

fn apply_focus(hwnd: HWND, state: &RefCell<SharedWindowState>, movement: FocusMove) {
    let (target, events) = {
        let mut state = state.borrow_mut();
        state.queue_focus(movement);
        (
            if movement.target == FocusTarget::Web {
                state.content_hwnd
            } else {
                hwnd
            },
            state.sync_accessibility(),
        )
    };
    // SAFETY: Both handles belong to this window and its UI thread.
    unsafe {
        SetFocus(target);
        InvalidateRect(hwnd, ptr::null(), 0);
    }
    raise(events);
}

fn set_accessibility(
    hwnd: HWND,
    state: &RefCell<SharedWindowState>,
    enabled: bool,
) -> Option<accesskit_windows::QueuedEvents> {
    if enabled && !state.borrow().access.is_installed() {
        let snapshot = state.borrow().snapshot();
        // Construct outside the window-state borrow. UIA initialization can
        // synchronously send messages back to the window.
        let mut access = LazyAccessibilityBridge::default();
        // SAFETY: GetFocus inspects the calling UI thread's focus.
        let focus = unsafe { GetFocus() };
        let focused = focus == hwnd || focus == state.borrow().content_hwnd;
        access.install_windows(accesskit_windows::HWND(hwnd), focused, snapshot);
        state.borrow_mut().access = access;
    } else if !enabled {
        state.borrow_mut().access.deactivate();
    }
    state.borrow_mut().sync_accessibility()
}

fn handle_accessibility_message(
    hwnd: HWND,
    state: &RefCell<SharedWindowState>,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    match msg {
        INSTALL_ACCESSKIT => {
            let was_installed = state.borrow().access.is_installed();
            raise(set_accessibility(hwnd, state, true));
            if !was_installed {
                // SAFETY: The client provider is now available on this live HWND.
                unsafe { NotifyWinEvent(EVENT_OBJECT_SHOW, hwnd, OBJID_CLIENT, 0) };
            }
            return Some(0);
        }
        WM_GETOBJECT => {
            let result = state.borrow_mut().access.windows_get_object(
                accesskit_windows::WPARAM(wparam),
                accesskit_windows::LPARAM(lparam),
            );
            if let Some(result) = result {
                // Converting can invoke nested UIA callbacks.
                let result: accesskit_windows::LRESULT = result.into();
                return Some(result.0);
            }
            if !state.borrow().access.is_installed()
                && lparam
                    .to_le_bytes()
                    .starts_with(&UIA_ROOT_OBJECT.to_le_bytes())
            {
                // SAFETY: Defer initialization until after WM_GETOBJECT returns.
                unsafe {
                    PostMessageW(hwnd, INSTALL_ACCESSKIT, 0, 0);
                }
            }
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            let mut state = state.borrow_mut();
            let focused = msg == WM_SETFOCUS || wparam == state.content_hwnd as usize;
            let events = state.access.windows_focus(focused);
            drop(state);
            raise(events);
            // SAFETY: The current parent HWND is live.
            unsafe {
                InvalidateRect(hwnd, ptr::null(), 0);
            }
        }
        _ => {}
    }
    // Let Win32 handle unknown objects and its own focus bookkeeping.
    None
}

fn hit_test_chrome(state: &SharedWindowState, x: u32, y: u32) -> Option<ChromeHover> {
    if state.is_fullscreen {
        return None;
    }
    let x = chrome_logical_px(x, state.chrome_scale_dpi);
    let y = chrome_logical_px(y, state.chrome_scale_dpi);
    let geom = ChromeGeometry::compute(state.chrome_width(), state.show_bookmarks_bar);
    if y < TAB_ROW_HEIGHT_PX {
        if geom.close_btn.contains(x, y) {
            return Some(ChromeHover::CloseButton);
        }
        if geom.max_btn.contains(x, y) {
            return Some(ChromeHover::MaxButton);
        }
        if geom.min_btn.contains(x, y) {
            return Some(ChromeHover::MinButton);
        }
        if geom.tab_list_btn.contains(x, y) {
            return Some(ChromeHover::TabListButton);
        }
        if let Some(hit) = state.tab_hit(x, y) {
            return Some(match hit {
                TabStripHit::CloseButton(id) => ChromeHover::CloseTab(id),
                TabStripHit::MuteToggle(id) => ChromeHover::MuteTab(id),
                TabStripHit::Tab(id) | TabStripHit::PinToggle(id) => ChromeHover::Tab(id),
                TabStripHit::NewTabButton | TabStripHit::GroupPill(_) => ChromeHover::NewTabButton,
            });
        }
        return None;
    }

    if y < CHROME_STRIP_HEIGHT_PX {
        if geom.back_btn.contains(x, y) {
            return Some(ChromeHover::BackButton);
        }
        if geom.forward_btn.contains(x, y) {
            return Some(ChromeHover::ForwardButton);
        }
        if geom.reload_btn.contains(x, y) {
            return Some(ChromeHover::ReloadButton);
        }
        if geom.bookmark_star_btn.contains(x, y) {
            return Some(ChromeHover::BookmarkStarButton);
        }
        if geom.import_passwords_btn.contains(x, y) {
            return Some(ChromeHover::ImportPasswordsButton);
        }
        if geom.downloads_btn.contains(x, y) {
            return Some(ChromeHover::DownloadsButton);
        }
        if geom.menu_btn.contains(x, y) {
            return Some(ChromeHover::MenuButton);
        }
        return None;
    }

    if state.show_bookmarks_bar && y < geom.total_height_px {
        if geom.bookmarks_apps_btn.contains(x, y) {
            return Some(ChromeHover::BookmarksAppsButton);
        }
        for chip in &state.bookmark_chips {
            if chip.rect.contains(x, y) {
                return Some(ChromeHover::BookmarkChip(chip.tile_index));
            }
        }
    }
    None
}

fn client_area_animations_enabled() -> bool {
    let mut enabled = 0_i32;
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes a Win32 BOOL to the supplied buffer.
    unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut enabled).cast(), 0) != 0
            && enabled != 0
    }
}

fn repaint_tab_row(hwnd: HWND, state: &SharedWindowState) {
    state.repaint_from_cached();
    let rect = RECT {
        left: 0,
        top: 0,
        right: to_i32(state.strip_width_px).unwrap_or(0),
        bottom: to_i32(scale_px_for_dpi(TAB_ROW_HEIGHT_PX, state.chrome_scale_dpi)).unwrap_or(0),
    };
    // SAFETY: Invalidate only the tab row on the owning HWND.
    unsafe { InvalidateRect(hwnd, &raw const rect, 0) };
}

fn press_tab(hwnd: HWND, state_cell: &RefCell<SharedWindowState>, x: i32, y: i32) -> bool {
    let mut state = state_cell.borrow_mut();
    if state.is_fullscreen {
        return false;
    }
    let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y)) else {
        return false;
    };
    let dpi = state.chrome_scale_dpi;
    let (x, y) = (chrome_logical_px(x, dpi), chrome_logical_px(y, dpi));
    let Some(layout) = &state.last_layout else {
        return false;
    };
    if x >= state.chrome_width().saturating_sub(RIGHT_CONTROLS_WIDTH_PX) {
        return false;
    }
    let frame = state.tab_motion.frame(layout, Instant::now());
    if let Some(TabStripHit::Tab(id)) = frame.hit_test(x, y)
        && let Some(slot) = layout
            .visible_tabs
            .iter()
            .find(|slot| slot.tab_id == id)
            .copied()
    {
        let drawn = frame.visual(&slot).x;
        state.tab_motion.press(&slot, to_i32(x).unwrap_or(0), drawn);
        drop(state);
        // SAFETY: Capture can send messages synchronously, so release the state borrow first.
        unsafe { SetCapture(hwnd) };
        true
    } else {
        false
    }
}

fn move_tab_pointer(state: &mut SharedWindowState, x: i32) {
    let x = to_i32(chrome_logical_px(x.unsigned_abs(), state.chrome_scale_dpi)).unwrap_or(0)
        * x.signum();
    if let Some(layout) = &state.last_layout
        && let Some((tab, index)) = state.tab_motion.move_pointer(layout, x)
    {
        state
            .commands
            .push_back(UiCommand::ReorderTab { tab, index });
    }
}

fn finish_tab_press(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    release: Option<(i32, i32)>,
) -> bool {
    let mut state = state_cell.borrow_mut();
    if state.tab_motion.drag.is_none() {
        return false;
    }
    if let Some((x, _)) = release {
        move_tab_pointer(&mut state, x);
    }
    let SharedWindowState {
        last_layout,
        tab_motion,
        ..
    } = &mut *state;
    let clicked = last_layout
        .as_ref()
        .and_then(|layout| tab_motion.finish_drag(layout, Instant::now()));
    if let (Some(id), Some((x, y))) = (clicked, release)
        && let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y))
        && hit_test_chrome(&state, x, y) == Some(ChromeHover::Tab(id))
    {
        state.commands.push_back(UiCommand::SelectTab(id));
    }
    state.sync_tab_timer(hwnd);
    repaint_tab_row(hwnd, &state);
    drop(state);
    // SAFETY: Release only capture owned by this window after dropping the state borrow.
    unsafe {
        if GetCapture() == hwnd {
            ReleaseCapture();
        }
    }
    true
}

#[inline]
#[allow(clippy::cast_possible_wrap)]
const fn ht_lresult(code: u32) -> LRESULT {
    (code as i32) as LRESULT
}

#[inline]
#[allow(clippy::cast_possible_wrap)]
fn unpack_signed_coord(word: isize) -> i32 {
    let raw = u16::try_from(word & 0xFFFF).unwrap_or(0);
    i32::from(raw as i16)
}

fn hit_test_nc(hwnd: HWND, state: &SharedWindowState, screen_x: i32, screen_y: i32) -> LRESULT {
    if state.is_fullscreen {
        return ht_lresult(HTCLIENT);
    }
    // SAFETY: `IsZoomed` and `GetWindowRect` inspect live `hwnd`.
    let is_zoomed = unsafe { IsZoomed(hwnd) } != 0;
    let mut wr: RECT = unsafe { zeroed() };
    if unsafe { GetWindowRect(hwnd, &raw mut wr) } == 0 {
        return ht_lresult(HTCLIENT);
    }

    if !is_zoomed {
        const BORDER_X: i32 = 6;
        const BORDER_BOTTOM: i32 = 6;
        const BORDER_TOP: i32 = 4;

        let left = screen_x < wr.left + BORDER_X;
        let right = screen_x >= wr.right - BORDER_X;
        let top = screen_y < wr.top + BORDER_TOP;
        let bottom = screen_y >= wr.bottom - BORDER_BOTTOM;

        return match (left, right, top, bottom) {
            (true, _, true, _) => ht_lresult(HTTOPLEFT),
            (_, true, true, _) => ht_lresult(HTTOPRIGHT),
            (true, _, _, true) => ht_lresult(HTBOTTOMLEFT),
            (_, true, _, true) => ht_lresult(HTBOTTOMRIGHT),
            (true, _, _, _) => ht_lresult(HTLEFT),
            (_, true, _, _) => ht_lresult(HTRIGHT),
            (_, _, true, _) => ht_lresult(HTTOP),
            (_, _, _, true) => ht_lresult(HTBOTTOM),
            _ => nc_client_or_caption(hwnd, state, screen_x, screen_y),
        };
    }

    nc_client_or_caption(hwnd, state, screen_x, screen_y)
}

fn nc_client_or_caption(
    hwnd: HWND,
    state: &SharedWindowState,
    screen_x: i32,
    screen_y: i32,
) -> LRESULT {
    let mut pt = POINT {
        x: screen_x,
        y: screen_y,
    };
    // SAFETY: `hwnd` is live on this thread.
    if unsafe { ScreenToClient(hwnd, &raw mut pt) } == 0 {
        return ht_lresult(HTCLIENT);
    }
    if pt.y < 0 || pt.x < 0 {
        return ht_lresult(HTCLIENT);
    }
    let cx = chrome_logical_px(pt.x.unsigned_abs(), state.chrome_scale_dpi);
    let cy = chrome_logical_px(pt.y.unsigned_abs(), state.chrome_scale_dpi);
    if cy < TAB_ROW_HEIGHT_PX {
        let geom = ChromeGeometry::compute(state.chrome_width(), state.show_bookmarks_bar);
        let over_control = geom.min_btn.contains(cx, cy)
            || geom.max_btn.contains(cx, cy)
            || geom.close_btn.contains(cx, cy)
            || geom.tab_list_btn.contains(cx, cy)
            || state.tab_hit(cx, cy).is_some();
        if over_control {
            ht_lresult(HTCLIENT)
        } else {
            ht_lresult(HTCAPTION)
        }
    } else {
        ht_lresult(HTCLIENT)
    }
}

enum ClickAction {
    None,
    Minimize,
    ToggleMaximize,
    TabList(u32, u32),
    DownloadsMenu(u32, u32),
    MainMenu(u32, u32),
    FocusEdit(HWND),
    ClearHistorySearch(HWND),
}

fn handle_row1_click(
    hwnd: HWND,
    state: &mut SharedWindowState,
    geom: &ChromeGeometry,
    x: u32,
    y: u32,
) -> ClickAction {
    if geom.close_btn.contains(x, y) {
        // SAFETY: `hwnd` is valid on this thread.
        unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
        ClickAction::None
    } else if geom.min_btn.contains(x, y) {
        ClickAction::Minimize
    } else if geom.max_btn.contains(x, y) {
        ClickAction::ToggleMaximize
    } else if geom.tab_list_btn.contains(x, y) {
        ClickAction::TabList(geom.tab_list_btn.x2, geom.tab_list_btn.y2)
    } else {
        if let Some(hit) = state.tab_hit(x, y) {
            state.commands.push_back(command_for_hit(hit));
        }
        ClickAction::None
    }
}

fn handle_row2_click(
    state: &mut SharedWindowState,
    geom: &ChromeGeometry,
    x: u32,
    y: u32,
) -> ClickAction {
    if geom.back_btn.contains(x, y) {
        if state.last_model.as_ref().is_none_or(|m| m.can_go_back) {
            state.commands.push_back(UiCommand::GoBack);
        }
    } else if geom.forward_btn.contains(x, y) {
        if state.last_model.as_ref().is_none_or(|m| m.can_go_forward) {
            state.commands.push_back(UiCommand::GoForward);
        }
    } else if geom.reload_btn.contains(x, y) {
        let cmd = state.reload_action.clone();
        state.commands.push_back(cmd);
    } else if geom.bookmark_star_btn.contains(x, y) {
        state.commands.push_back(UiCommand::ToggleBookmark);
    } else if geom.omnibox_rect.contains(x, y) {
        if state.omnibox_hwnd.is_null() {
            state.commands.push_back(UiCommand::FocusAddressBar);
        } else {
            return ClickAction::FocusEdit(state.omnibox_hwnd);
        }
    } else if geom.import_passwords_btn.contains(x, y) {
        state.commands.push_back(UiCommand::OpenImportPasswords);
    } else if geom.downloads_btn.contains(x, y) {
        return ClickAction::DownloadsMenu(geom.downloads_btn.x2, geom.downloads_btn.y2);
    } else if geom.menu_btn.contains(x, y) {
        return ClickAction::MainMenu(geom.menu_btn.x2, geom.menu_btn.y2);
    }
    ClickAction::None
}

fn handle_row3_click(state: &mut SharedWindowState, geom: &ChromeGeometry, x: u32, y: u32) {
    if geom.bookmarks_apps_btn.contains(x, y) {
        state.commands.push_back(UiCommand::OpenBookmarks);
    } else if let Some(chip) = state.bookmark_chips.iter().find(|c| c.rect.contains(x, y))
        && let Some(url) = state
            .last_model
            .as_ref()
            .and_then(|m| m.native_home.pinned_tiles.get(chip.tile_index))
            .map(|t| t.url.clone())
    {
        state.commands.push_back(UiCommand::Navigate(url));
    }
}

fn queue_click(hwnd: HWND, state_cell: &RefCell<SharedWindowState>, x: u32, y: u32) {
    let action = {
        let mut state = state_cell.borrow_mut();
        if state.is_fullscreen {
            return;
        }
        let x = chrome_logical_px(x, state.chrome_scale_dpi);
        let y = chrome_logical_px(y, state.chrome_scale_dpi);
        let geom = ChromeGeometry::compute(state.chrome_width(), state.show_bookmarks_bar);

        if y < TAB_ROW_HEIGHT_PX {
            handle_row1_click(hwnd, &mut state, &geom, x, y)
        } else if y < CHROME_STRIP_HEIGHT_PX {
            handle_row2_click(&mut state, &geom, x, y)
        } else if state.show_bookmarks_bar && y < geom.total_height_px {
            handle_row3_click(&mut state, &geom, x, y);
            ClickAction::None
        } else if state.showing_native_home && state.native_home_show_downloads {
            handle_downloads_page_click(&mut state, x, y, geom.total_height_px);
            ClickAction::None
        } else if state.showing_native_home && state.native_home_show_history {
            handle_history_page_click(&mut state, x, y, geom.total_height_px, geom.width_px)
        } else if state.showing_native_home && state.native_home_show_import_passwords {
            import_passwords_view::handle_import_page_click(&mut state, x, y, geom.total_height_px);
            ClickAction::None
        } else {
            ClickAction::None
        }
    };

    // ShowWindow can synchronously dispatch WM_SIZE, which borrows the same state.
    match action {
        ClickAction::None => {}
        ClickAction::Minimize => unsafe {
            ShowWindow(hwnd, SW_MINIMIZE);
        },
        ClickAction::ToggleMaximize => unsafe {
            let zoomed = IsZoomed(hwnd) != 0;
            ShowWindow(hwnd, if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
        },
        ClickAction::FocusEdit(edit) => {
            // SAFETY: `edit` is the child address HWND owned by this window.
            unsafe {
                if GetFocus() != edit {
                    SetFocus(edit);
                    windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(edit, 0x00B1, 0, -1);
                }
            }
        }
        ClickAction::ClearHistorySearch(edit) => {
            if !edit.is_null() {
                // SAFETY: `edit` is the child history search HWND owned by this window.
                unsafe {
                    SetWindowTextW(edit, to_wide_null("").as_ptr());
                    SetFocus(edit);
                }
            }
        }
        ClickAction::TabList(anchor_x, anchor_y) => {
            let dpi = state_cell.borrow().chrome_scale_dpi;
            show_tab_list_menu(
                hwnd,
                state_cell,
                scale_px_for_dpi(anchor_x, dpi),
                scale_px_for_dpi(anchor_y, dpi),
            );
        }
        ClickAction::DownloadsMenu(anchor_x, anchor_y) => {
            let dpi = state_cell.borrow().chrome_scale_dpi;
            show_downloads_menu(
                hwnd,
                state_cell,
                scale_px_for_dpi(anchor_x, dpi),
                scale_px_for_dpi(anchor_y, dpi),
            );
        }
        ClickAction::MainMenu(anchor_x, anchor_y) => {
            let dpi = state_cell.borrow().chrome_scale_dpi;
            show_main_menu(
                hwnd,
                state_cell,
                scale_px_for_dpi(anchor_x, dpi),
                scale_px_for_dpi(anchor_y, dpi),
            );
        }
    }
}

fn show_tab_list_menu(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    anchor_x: u32,
    anchor_y: u32,
) {
    let tabs: Vec<(TabId, String, bool)> = {
        let state = state_cell.borrow();
        let Some(model) = state.last_model.as_ref() else {
            return;
        };
        model
            .tabs
            .iter()
            .map(|t| (t.id, t.title.clone(), t.is_active))
            .collect()
    };
    if tabs.is_empty() {
        return;
    }

    let mut pt = POINT {
        x: to_i32(anchor_x).unwrap_or(0),
        y: to_i32(anchor_y).unwrap_or(0),
    };
    // SAFETY: Building and displaying a transient Win32 popup menu on the UI thread.
    let chosen = unsafe {
        ClientToScreen(hwnd, &raw mut pt);
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        for (idx, (_, title, active)) in tabs.iter().enumerate() {
            let label = to_wide_null(if title.is_empty() { "New tab" } else { title });
            let flags = MF_STRING | if *active { MF_CHECKED } else { 0 };
            AppendMenuW(menu, flags, idx + 1, label.as_ptr());
        }
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTALIGN | TPM_TOPALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            ptr::null(),
        );
        DestroyMenu(menu);
        cmd
    };

    if chosen > 0
        && let Ok(idx) = usize::try_from(chosen - 1)
        && let Some((id, _, _)) = tabs.get(idx)
    {
        state_cell
            .borrow_mut()
            .commands
            .push_back(UiCommand::SelectTab(*id));
    }
}

#[allow(clippy::cast_precision_loss)]
fn format_download_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

fn format_download_subtitle(item: &crate::DownloadViewItem) -> String {
    let size_part = match item.total_bytes {
        Some(total) if !item.is_completed && total > 0 => format!(
            "{} / {}",
            format_download_bytes(item.bytes_received),
            format_download_bytes(total)
        ),
        _ if item.bytes_received > 0 => format_download_bytes(item.bytes_received),
        _ => String::new(),
    };
    if size_part.is_empty() {
        item.status_label.clone()
    } else {
        format!("{} · {size_part}", item.status_label)
    }
}

fn history_search_box_logical(chrome_width: u32, chrome_top: u32) -> (u32, u32, u32, u32) {
    let x1 = 32;
    let x2 = chrome_width.saturating_sub(32).min(x1 + 640).max(x1 + 120);
    let y1 = chrome_top + 64;
    let y2 = chrome_top + 100;
    (x1, y1, x2, y2)
}

fn handle_history_page_click(
    state: &mut SharedWindowState,
    x: u32,
    y: u32,
    chrome_top: u32,
    chrome_width: u32,
) -> ClickAction {
    // "Clear History" button on the top-right of the History header.
    let clear_x1 = chrome_width.saturating_sub(148);
    let clear_x2 = chrome_width.saturating_sub(32);
    if !state.history.is_empty()
        && x >= clear_x1
        && x < clear_x2
        && y >= chrome_top + 22
        && y < chrome_top + 52
    {
        state.commands.push_back(UiCommand::ClearHistory);
        return ClickAction::None;
    }

    // History search input bar (including clear-search "×" button).
    let (sx1, sy1, sx2, sy2) = history_search_box_logical(chrome_width, chrome_top);
    if x >= sx1 && x < sx2 && y >= sy1 && y < sy2 {
        if !state.native_home_search.is_empty() && x >= sx2.saturating_sub(32) {
            state.native_home_search.clear();
            state
                .commands
                .push_back(UiCommand::SearchHistory(String::new()));
            return ClickAction::ClearHistorySearch(state.history_search_hwnd);
        }
        if !state.history_search_hwnd.is_null() {
            return ClickAction::FocusEdit(state.history_search_hwnd);
        }
        return ClickAction::None;
    }

    let list_top = chrome_top + 140;
    let right = chrome_width.saturating_sub(32);
    let remove_x1 = chrome_width.saturating_sub(60);
    if x < 32 || x >= right || y < list_top {
        return ClickAction::None;
    }
    let idx = usize::try_from((y - list_top) / 52).unwrap_or(usize::MAX);
    if let Some(item) = state.history.get(idx) {
        if x >= remove_x1 {
            state
                .commands
                .push_back(UiCommand::DeleteHistoryEntry(item.url.clone()));
        } else {
            state
                .commands
                .push_back(UiCommand::Navigate(item.url.clone()));
        }
    }
    ClickAction::None
}

fn handle_downloads_page_click(state: &mut SharedWindowState, x: u32, y: u32, chrome_top: u32) {
    let list_top = chrome_top + 104;
    if x < 32 || y < list_top {
        return;
    }
    let idx = usize::try_from((y - list_top) / 52).unwrap_or(usize::MAX);
    if let Some(item) = state.downloads.get(idx)
        && item.is_completed
        && !item.target_path.is_empty()
    {
        state
            .commands
            .push_back(UiCommand::OpenDownload(item.target_path.clone()));
    }
}

fn show_downloads_menu(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    anchor_x: u32,
    anchor_y: u32,
) {
    let recent: Vec<crate::DownloadViewItem> = {
        let state = state_cell.borrow();
        state.downloads.iter().take(10).cloned().collect()
    };

    let mut pt = POINT {
        x: to_i32(anchor_x).unwrap_or(0),
        y: to_i32(anchor_y).unwrap_or(0),
    };
    // SAFETY: Building and displaying a transient Win32 popup menu on the UI thread.
    let chosen = unsafe {
        ClientToScreen(hwnd, &raw mut pt);
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        if recent.is_empty() {
            let empty_label = to_wide_null("No recent downloads");
            AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, empty_label.as_ptr());
        } else {
            for (idx, item) in recent.iter().enumerate() {
                let subtitle = format_download_subtitle(item);
                let label = to_wide_null(&format!("{}  ({subtitle})", item.filename));
                let flags = MF_STRING
                    | if item.is_completed && !item.target_path.is_empty() {
                        0
                    } else {
                        MF_GRAYED
                    };
                AppendMenuW(menu, flags, idx + 1, label.as_ptr());
            }
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
        let all_label = to_wide_null("All Downloads\tCtrl+J");
        let all_cmd_id = recent.len() + 1;
        AppendMenuW(menu, MF_STRING, all_cmd_id, all_label.as_ptr());

        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTALIGN | TPM_TOPALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            ptr::null(),
        );
        DestroyMenu(menu);
        cmd
    };

    if chosen > 0
        && let Ok(idx) = usize::try_from(chosen - 1)
    {
        if idx == recent.len() {
            state_cell
                .borrow_mut()
                .commands
                .push_back(UiCommand::OpenDownloads);
        } else if let Some(item) = recent.get(idx)
            && item.is_completed
            && !item.target_path.is_empty()
        {
            state_cell
                .borrow_mut()
                .commands
                .push_back(UiCommand::OpenDownload(item.target_path.clone()));
        }
    }
}

fn show_main_menu(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    anchor_x: u32,
    anchor_y: u32,
) {
    let (menu_state, mergeable_windows) = {
        let s = state_cell.borrow();
        let mergeable = s
            .last_model
            .as_ref()
            .map(|m| m.mergeable_windows.clone())
            .unwrap_or_default();
        let state = main_menu::MenuState {
            bookmarks: s.show_bookmarks_bar,
            shields: s.last_model.as_ref().is_some_and(|m| m.shields_active),
            fullscreen: s.is_fullscreen,
            is_default_browser: default_browser::is_default_browser(),
            can_merge_windows: !mergeable.is_empty(),
        };
        (state, mergeable)
    };

    let mut pt = POINT {
        x: to_i32(anchor_x).unwrap_or(0),
        y: to_i32(anchor_y).unwrap_or(0),
    };

    // SAFETY: The live parent window owns this client point.
    unsafe { ClientToScreen(hwnd, &raw mut pt) };
    let selected = match main_menu::track(hwnd, pt, menu_state) {
        Some(UiCommand::MergeWindows) if mergeable_windows.is_empty() => None,
        Some(UiCommand::MergeWindows) if mergeable_windows.len() == 1 => {
            Some(UiCommand::MergeWindow(0))
        }
        Some(UiCommand::MergeWindows) => {
            main_menu::track_merge_picker(hwnd, pt, &mergeable_windows)
        }
        other => other,
    };
    if let Some(ui_cmd) = selected {
        state_cell.borrow_mut().commands.push_back(ui_cmd);
    }
}

unsafe fn handle_wm_nccalcsize(hwnd: HWND, lparam: LPARAM, is_fullscreen: bool) -> LRESULT {
    // SAFETY: `lparam` points to `NCCALCSIZE_PARAMS` when `wparam != 0`.
    let params = unsafe { &mut *(lparam as *mut NCCALCSIZE_PARAMS) };
    // SAFETY: Querying maximized state and DPI on the owning thread.
    if !is_fullscreen && unsafe { IsZoomed(hwnd) } != 0 {
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let eff_dpi = if dpi == 0 { DEFAULT_DPI } else { dpi };
        let pad = unsafe { GetSystemMetricsForDpi(SM_CXPADDEDBORDER, eff_dpi) };
        let fx = unsafe { GetSystemMetricsForDpi(SM_CXFRAME, eff_dpi) } + pad;
        let fy = unsafe { GetSystemMetricsForDpi(SM_CYFRAME, eff_dpi) } + pad;
        params.rgrc[0].left += fx;
        params.rgrc[0].top += fy;
        params.rgrc[0].right -= fx;
        params.rgrc[0].bottom -= fy;
    }
    0
}

unsafe fn handle_wm_mousemove(hwnd: HWND, state_cell: &RefCell<SharedWindowState>, lparam: LPARAM) {
    {
        let mut state = state_cell.borrow_mut();
        if state.tab_motion.drag.is_some() {
            move_tab_pointer(&mut state, unpack_signed_coord(lparam));
            if state
                .tab_motion
                .drag
                .as_ref()
                .is_some_and(|drag| drag.started)
            {
                state.hovered = None;
                repaint_tab_row(hwnd, &state);
            }
            return;
        }
    }
    let x = u32::try_from(lparam & 0xFFFF).unwrap_or(0);
    let y = u32::try_from((lparam >> 16) & 0xFFFF).unwrap_or(0);
    let (needs_repaint, need_track) = {
        let mut state = state_cell.borrow_mut();
        let next_hover = hit_test_chrome(&state, x, y);
        let chrome_changed = next_hover != state.hovered;
        if chrome_changed {
            state.hovered = next_hover;
            state.repaint_from_cached();
        }
        let next_import_hover = if state.showing_native_home
            && state.native_home_show_import_passwords
            && !state.is_fullscreen
        {
            let lx = chrome_logical_px(x, state.chrome_scale_dpi);
            let ly = chrome_logical_px(y, state.chrome_scale_dpi);
            let chrome_top =
                ChromeGeometry::compute(state.chrome_width(), state.show_bookmarks_bar)
                    .total_height_px;
            import_passwords_view::hit_test_import_page(&state, lx, ly, chrome_top)
        } else {
            None
        };
        let import_changed = next_import_hover != state.import_hovered;
        if import_changed {
            state.import_hovered = next_import_hover;
        }
        let track = !state.tracking_mouse;
        if track {
            state.tracking_mouse = true;
        }
        (chrome_changed || import_changed, track)
    };
    if need_track {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: u32::try_from(size_of::<TRACKMOUSEEVENT>()).unwrap_or(24),
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        // SAFETY: `tme` describes `hwnd` on this thread.
        unsafe { TrackMouseEvent(&raw mut tme) };
    }
    if needs_repaint {
        // SAFETY: `hwnd` is live on this thread.
        unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
    }
}

unsafe fn handle_wm_paint(hwnd: HWND, state_ptr: *const RefCell<SharedWindowState>) {
    // SAFETY: `PAINTSTRUCT` is a plain C struct; zero-initialization is valid before `BeginPaint`.
    let mut ps: PAINTSTRUCT = unsafe { zeroed() };
    // SAFETY: Standard Win32 `BeginPaint` / `BitBlt` / `EndPaint` double-buffer blit.
    unsafe {
        let hdc = BeginPaint(hwnd, &raw mut ps);
        if !hdc.is_null() && !state_ptr.is_null() {
            let state = (*state_ptr).borrow();
            if !state.is_fullscreen && !state.strip_dc.is_null() {
                let w = to_i32(state.strip_width_px).unwrap_or(0);
                let h = to_i32(state.strip_height_px).unwrap_or(0);
                if state.chrome_scale_dpi == DEFAULT_DPI {
                    BitBlt(hdc, 0, 0, w, h, state.strip_dc, 0, 0, SRCCOPY);
                } else if let (Some(model), Some(layout)) = (&state.last_model, &state.last_layout)
                {
                    let geom =
                        ChromeGeometry::compute(state.chrome_width(), state.show_bookmarks_bar);
                    let height = to_i32(state.chrome_height()).unwrap_or(0);
                    // Reuse the original-height DIB for consecutive bands at native resolution.
                    let mut top = 0;
                    while top < height {
                        let band_height = h.min(height - top);
                        if top < ps.rcPaint.bottom && top + band_height > ps.rcPaint.top {
                            state.paint_strip_band(model, layout, &geom, top);
                            BitBlt(hdc, 0, top, w, band_height, state.strip_dc, 0, 0, SRCCOPY);
                        }
                        top += band_height;
                    }
                }
                if GetFocus() == hwnd {
                    let (left, top, right, bottom) = match state.focus.target() {
                        FocusTarget::Tabs => (
                            1,
                            1,
                            to_i32(state.chrome_width()).unwrap_or(1) - 1,
                            to_i32(TAB_ROW_HEIGHT_PX.saturating_sub(1)).unwrap_or(37),
                        ),
                        FocusTarget::Bookmarks => (
                            1,
                            73,
                            to_i32(state.chrome_width()).unwrap_or(1) - 1,
                            to_i32(CHROME_WITH_BOOKMARKS_HEIGHT_PX.saturating_sub(1))
                                .unwrap_or(105),
                        ),
                        // The omnibox renders its own rounded focus border; Win32's
                        // rectangular DrawFocusRect would draw a dotted box around it.
                        FocusTarget::Address | FocusTarget::Web => (0, 0, 0, 0),
                    };
                    let scale = |value: i32| {
                        to_i32(scale_px_for_dpi(
                            value.unsigned_abs(),
                            state.chrome_scale_dpi,
                        ))
                        .unwrap_or(value)
                    };
                    let (left, top, right, bottom) =
                        (scale(left), scale(top), scale(right).min(w), scale(bottom));
                    if left < right && top < bottom {
                        DrawFocusRect(
                            hdc,
                            &RECT {
                                left,
                                top,
                                right,
                                bottom,
                            },
                        );
                    }
                }
            }
            if state.showing_native_home
                && (state.is_fullscreen
                    || ps.rcPaint.bottom > to_i32(state.chrome_height()).unwrap_or(0))
            {
                paint_native_home_cpu(hdc, &state);
            }
        }
        EndPaint(hwnd, &raw const ps);
    }
}

unsafe fn handle_wm_keydown(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    wparam: WPARAM,
) -> bool {
    let vk = u16::try_from(wparam & 0xFFFF).unwrap_or(0);
    // SAFETY: Reading keyboard modifier state on the UI thread.
    let (ctrl, shift, alt) = unsafe {
        (
            GetKeyState(i32::from(VK_CONTROL)) < 0,
            GetKeyState(i32::from(VK_SHIFT)) < 0,
            GetKeyState(i32::from(VK_MENU)) < 0,
        )
    };
    let mut state = state_cell.borrow_mut();
    if let Some(key) = focus_key(vk, ctrl, shift, alt) {
        let movement = state.focus.navigate(key);
        drop(state);
        if let Some(movement) = movement {
            apply_focus(hwnd, state_cell, movement);
            return true;
        }
        return false;
    }
    if let Some(cmd) = translate_accelerator(vk, ctrl, shift, alt, state.active_tab) {
        state.commands.push_back(cmd);
        return true;
    }
    false
}

fn read_edit_text(edit: HWND) -> String {
    if edit.is_null() {
        return String::new();
    }
    // SAFETY: Reading window text from a live Win32 EDIT child control on this UI thread.
    unsafe {
        let capacity = usize::try_from(GetWindowTextLengthW(edit)).unwrap_or_default() + 1;
        let mut text = vec![0u16; capacity];
        let len = GetWindowTextW(
            edit,
            text.as_mut_ptr(),
            i32::try_from(capacity).unwrap_or(i32::MAX),
        );
        String::from_utf16_lossy(&text[..usize::try_from(len.max(0)).unwrap_or(0)])
    }
}

unsafe fn handle_wm_command(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    wparam: WPARAM,
    lparam: LPARAM,
) {
    let notify_code = u32::try_from((wparam >> 16) & 0xFFFF).unwrap_or(0);
    let ctrl_hwnd = lparam as HWND;
    let changed = {
        let mut state = state_cell.borrow_mut();
        if !ctrl_hwnd.is_null() && ctrl_hwnd == state.omnibox_hwnd {
            match notify_code {
                EN_SETFOCUS_CODE | EN_KILLFOCUS_CODE => {
                    let focused = notify_code == EN_SETFOCUS_CODE;
                    if focused == state.omnibox_focused {
                        false
                    } else {
                        state.omnibox_focused = focused;
                        state.repaint_from_cached();
                        true
                    }
                }
                EN_CHANGE_CODE if !state.omnibox_programmatic => {
                    let query = read_edit_text(ctrl_hwnd);
                    let (mut start, mut end) = (0_u32, 0_u32);
                    // SAFETY: `ctrl_hwnd` is the live omnibox EDIT control on this thread.
                    unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                            ctrl_hwnd,
                            0x00B0,
                            (&raw mut start) as usize,
                            (&raw mut end) as isize,
                        );
                    }
                    let utf16_len = u32::try_from(query.encode_utf16().count()).unwrap_or(u32::MAX);
                    let caret_at_end = start == end && end == utf16_len;
                    let allow_inline =
                        state.omnibox_allow_inline && caret_at_end && !query.is_empty();
                    state.omnibox_allow_inline = false;
                    state.commands.push_back(UiCommand::OmniboxInputChanged {
                        query,
                        allow_inline,
                    });
                    false
                }
                _ => false,
            }
        } else if !ctrl_hwnd.is_null() && ctrl_hwnd == state.history_search_hwnd {
            match notify_code {
                EN_SETFOCUS_CODE if !state.history_search_focused => {
                    state.history_search_focused = true;
                    true
                }
                EN_KILLFOCUS_CODE if state.history_search_focused => {
                    state.history_search_focused = false;
                    true
                }
                EN_CHANGE_CODE => {
                    let query = read_edit_text(ctrl_hwnd);
                    if query == state.native_home_search {
                        false
                    } else {
                        state.native_home_search.clone_from(&query);
                        state.commands.push_back(UiCommand::SearchHistory(query));
                        true
                    }
                }
                _ => false,
            }
        } else {
            false
        }
    };
    if changed {
        // SAFETY: `hwnd` is live on this thread.
        unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
    }
}

unsafe fn handle_wm_mouseleave(hwnd: HWND, state_cell: &RefCell<SharedWindowState>) {
    let needs_repaint = {
        let mut state = state_cell.borrow_mut();
        state.tracking_mouse = false;
        let chrome_cleared = state.hovered.take().is_some();
        let import_cleared = state.import_hovered.take().is_some();
        if chrome_cleared {
            state.repaint_from_cached();
        }
        chrome_cleared || import_cleared
    };
    if needs_repaint {
        // SAFETY: `hwnd` is live on this thread.
        unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
    }
}

fn handle_tab_input(
    hwnd: HWND,
    state: &RefCell<SharedWindowState>,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    Some(match msg {
        WM_LBUTTONDOWN
            if press_tab(
                hwnd,
                state,
                unpack_signed_coord(lparam),
                unpack_signed_coord(lparam >> 16),
            ) =>
        {
            0
        }
        WM_LBUTTONUP => {
            let x = unpack_signed_coord(lparam);
            let y = unpack_signed_coord(lparam >> 16);
            if !finish_tab_press(hwnd, state, Some((x, y)))
                && let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y))
            {
                queue_click(hwnd, state, x, y);
            }
            0
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            finish_tab_press(hwnd, state, None);
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_TIMER if wparam == TAB_FRAME_TIMER => {
            let mut state = state.borrow_mut();
            if state.tab_timer_armed {
                state.tab_motion.advance(Instant::now());
                state.sync_tab_timer(hwnd);
                repaint_tab_row(hwnd, &state);
            }
            0
        }
        WM_SETTINGCHANGE => {
            let enabled = client_area_animations_enabled();
            let mut state = state.borrow_mut();
            state.tab_motion.enabled = enabled;
            if !enabled {
                state.tab_motion.clear_frames();
                state.sync_tab_timer(hwnd);
                repaint_tab_row(hwnd, &state);
            }
            0
        }
        _ => return None,
    })
}

unsafe fn handle_state_submessage(
    hwnd: HWND,
    state: &RefCell<SharedWindowState>,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    if let Some(result) = handle_accessibility_message(hwnd, state, msg, wparam, lparam) {
        return Some(result);
    }
    // SAFETY: Windows supplies the item structures for these owner-draw messages.
    if let Some(result) = unsafe { main_menu::handle_message(hwnd, state, msg, wparam, lparam) } {
        return Some(result);
    }
    if let Some(result) = handle_tab_input(hwnd, state, msg, wparam, lparam) {
        return Some(result);
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_COPYDATA {
        return unsafe { default_browser::handle_wm_copydata(state, lparam) };
    }
    None
}

#[allow(clippy::too_many_lines)]
unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `GWLP_USERDATA` points to `RefCell<SharedWindowState>` while `Win32ChromeWindow` is alive.
    let state_ptr =
        unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<SharedWindowState>;

    if !state_ptr.is_null()
        && let Some(result) =
            unsafe { handle_state_submessage(hwnd, &*state_ptr, msg, wparam, lparam) }
    {
        return result;
    }

    match msg {
        windows_sys::Win32::UI::WindowsAndMessaging::WM_DPICHANGED => {
            // SAFETY: Windows supplies the suggested outer rectangle for this DPI transition.
            let rect = unsafe { &*(lparam as *const RECT) };
            unsafe {
                SetWindowPos(
                    hwnd,
                    ptr::null_mut(),
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            0
        }
        WM_NCCALCSIZE if wparam != 0 => {
            let is_fullscreen =
                !state_ptr.is_null() && unsafe { (*state_ptr).borrow().is_fullscreen };
            unsafe { handle_wm_nccalcsize(hwnd, lparam, is_fullscreen) }
        }
        WM_NCHITTEST if !state_ptr.is_null() => {
            let sx = unpack_signed_coord(lparam);
            let sy = unpack_signed_coord(lparam >> 16);
            // SAFETY: `state_ptr` is valid on the UI thread.
            let state = unsafe { (*state_ptr).borrow() };
            hit_test_nc(hwnd, &state, sx, sy)
        }
        WM_CTLCOLOREDIT if !state_ptr.is_null() => {
            let edit_hwnd = lparam as HWND;
            let hdc = wparam as HDC;
            // SAFETY: `state_ptr` is valid on the UI thread.
            let mut state = unsafe { (*state_ptr).borrow_mut() };
            if !edit_hwnd.is_null()
                && (edit_hwnd == state.omnibox_hwnd || edit_hwnd == state.history_search_hwnd)
            {
                state.ensure_fonts_and_brushes();
                // SAFETY: Setting ultra-dark omnibox text/background colors on `hdc`.
                unsafe {
                    SetTextColor(hdc, color_from_u32(colors::TEXT_PRIMARY));
                    SetBkColor(hdc, color_from_u32(colors::OMNIBOX_FILL));
                }
                return state.omnibox_brush as LRESULT;
            }
            // SAFETY: Default handling for unrecognized edit controls.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_COMMAND if !state_ptr.is_null() => {
            // SAFETY: `state_ptr` is valid on the UI thread.
            unsafe { handle_wm_command(hwnd, &*state_ptr, wparam, lparam) };
            0
        }
        WM_MOUSEMOVE if !state_ptr.is_null() => {
            // SAFETY: `state_ptr` is valid on the UI thread.
            unsafe { handle_wm_mousemove(hwnd, &*state_ptr, lparam) };
            0
        }
        WM_MOUSELEAVE if !state_ptr.is_null() => {
            // SAFETY: `state_ptr` is valid on the UI thread.
            unsafe { handle_wm_mouseleave(hwnd, &*state_ptr) };
            0
        }
        0x020A if !state_ptr.is_null() => {
            // WM_MOUSEWHEEL: scroll the native Import Passwords view cleanly.
            #[allow(clippy::cast_possible_wrap)]
            let delta = i32::from(u16::try_from((wparam >> 16) & 0xFFFF).unwrap_or(0) as i16);
            let scrolled = {
                let mut state = unsafe { (*state_ptr).borrow_mut() };
                if state.showing_native_home && state.native_home_show_import_passwords {
                    let model = import_passwords_view::build_import_home_model(&state);
                    let chrome_top = if state.is_fullscreen {
                        0
                    } else {
                        ChromeGeometry::compute(state.chrome_width(), state.show_bookmarks_bar)
                            .total_height_px
                    };
                    let layout = crate::import_layout::ImportPageLayout::compute(
                        state.chrome_width(),
                        0,
                        &model,
                    );
                    let view_h = chrome_logical_px(state.client_height_px, state.chrome_scale_dpi)
                        .saturating_sub(chrome_top);
                    let max_scroll = layout.total_content_height.saturating_sub(view_h);
                    let step = (delta.abs() / 3).max(32).unsigned_abs();
                    let next = if delta < 0 {
                        state.import_scroll_y.saturating_add(step).min(max_scroll)
                    } else {
                        state.import_scroll_y.saturating_sub(step)
                    };
                    if next == state.import_scroll_y {
                        false
                    } else {
                        state.import_scroll_y = next;
                        true
                    }
                } else {
                    false
                }
            };
            if scrolled {
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            0
        }
        WM_PAINT => {
            // SAFETY: `state_ptr` is valid when non-null.
            unsafe { handle_wm_paint(hwnd, state_ptr) };
            0
        }
        WM_KEYDOWN => {
            if !state_ptr.is_null() {
                // SAFETY: `state_ptr` is valid on the UI thread.
                if unsafe { handle_wm_keydown(hwnd, &*state_ptr, wparam) } {
                    return 0;
                }
            }
            // SAFETY: Forward unhandled keys to `DefWindowProcW`.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CLOSE | WM_SIZE | WM_DESTROY if !state_ptr.is_null() => {
            let command = if msg == WM_SIZE {
                UiCommand::Resize
            } else {
                UiCommand::CloseWindow
            };
            unsafe { (*state_ptr).borrow_mut() }
                .commands
                .push_back(command);
            0
        }
        WM_DESTROY => 0,
        _ => {
            // SAFETY: Default Win32 message handling.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::cast_precision_loss)]
fn paint_chrome_pixels(
    canvas: &mut PixelCanvas<'_>,
    geom: &ChromeGeometry,
    model: &ChromeViewModel,
    tabs: &TabFrame<'_>,
    chips: &[BookmarkChipSlot],
    hovered: Option<ChromeHover>,
    omnibox_focused: bool,
    is_maximized: bool,
) {
    let w = i32::try_from(geom.width_px).unwrap_or(0);
    let row1_h = i32::try_from(TAB_ROW_HEIGHT_PX).unwrap_or(38);
    canvas.fill_rect(0, 0, w, row1_h, colors::TAB_STRIP_BG);
    canvas.fill_rect(
        0,
        row1_h,
        w,
        i32::try_from(geom.total_height_px).unwrap_or(72),
        colors::TOOLBAR_BG,
    );

    paint_tab_strip_row(canvas, geom, model, tabs, hovered, is_maximized);
    paint_toolbar_row(canvas, geom, model, hovered, omnibox_focused);

    if model.show_bookmarks_bar {
        paint_bookmarks_row(canvas, geom, model, chips, hovered);
    }

    // Bottom 1px hairline border (`#222228`) separating chrome from web viewport.
    let bottom_y = i32::try_from(geom.total_height_px.saturating_sub(1)).unwrap_or(71);
    canvas.h_line(0, bottom_y, w, colors::BORDER_SUBTLE);
}

#[allow(clippy::cast_precision_loss)]
fn paint_tab_strip_row(
    canvas: &mut PixelCanvas<'_>,
    geom: &ChromeGeometry,
    model: &ChromeViewModel,
    tabs: &TabFrame<'_>,
    hovered: Option<ChromeHover>,
    is_maximized: bool,
) {
    paint_tab_strip_tabs(canvas, model, tabs, hovered);
    paint_window_controls(canvas, geom, hovered, is_maximized);
}

#[allow(clippy::cast_precision_loss)]
fn paint_tab_strip_tabs(
    canvas: &mut PixelCanvas<'_>,
    model: &ChromeViewModel,
    tabs: &TabFrame<'_>,
    hovered: Option<ChromeHover>,
) {
    let layout = tabs.layout;
    for pill in &layout.visible_group_pills {
        let color = model
            .groups
            .iter()
            .find(|g| g.id == pill.group_id)
            .map_or(colors::ACCENT_INDIGO, |g| g.color_rgb);
        canvas.fill_rounded_rect(
            (pill.x_px + 2) as f32,
            5.0,
            (pill.x_px.saturating_add(pill.width_px).saturating_sub(2)) as f32,
            (TAB_ROW_HEIGHT_PX - 5) as f32,
            6.0,
            color,
            235,
        );
    }

    let foreground = tabs.foreground();
    for slot in &layout.visible_tabs {
        if Some(slot.tab_id) != foreground {
            paint_tab_slot(canvas, model, slot, tabs, hovered);
        }
    }
    if let Some(slot) = layout
        .visible_tabs
        .iter()
        .find(|slot| Some(slot.tab_id) == foreground)
    {
        paint_tab_slot(canvas, model, slot, tabs, None);
    }

    let plus_x1 = layout.new_tab_button_x_px as f32;
    let plus_x2 = (layout.new_tab_button_x_px + NEW_TAB_BUTTON_WIDTH_PX) as f32;
    let plus_center_x = (plus_x1 + plus_x2) * 0.5;
    let plus_center_y = (TAB_ROW_HEIGHT_PX as f32) * 0.5;
    if hovered == Some(ChromeHover::NewTabButton) {
        canvas.fill_circle(
            plus_center_x,
            plus_center_y,
            14.0,
            colors::WHITE,
            colors::HOVER_OVERLAY_ALPHA,
        );
    }
    icons::draw_plus(
        canvas,
        plus_center_x,
        plus_center_y,
        6.0,
        if hovered == Some(ChromeHover::NewTabButton) {
            colors::TEXT_PRIMARY
        } else {
            colors::TEXT_SECONDARY
        },
    );
}

#[allow(clippy::cast_precision_loss)]
fn paint_tab_slot(
    canvas: &mut PixelCanvas<'_>,
    model: &ChromeViewModel,
    slot: &VisibleTabSlot,
    tabs: &TabFrame<'_>,
    hovered: Option<ChromeHover>,
) {
    let visual = tabs.visual(slot);
    let x = visual.x as f32;
    let y = visual.y_offset as f32;
    let x1 = x + 3.0;
    let x2 = x + slot.width_px.saturating_sub(1) as f32;
    let y1 = TAB_PILL_VERTICAL_MARGIN_PX as f32 + y;
    let y2 = ((TAB_ROW_HEIGHT_PX - TAB_PILL_VERTICAL_MARGIN_PX) as f32 + y)
        .min(TAB_ROW_HEIGHT_PX as f32);

    let is_hovered = hovered == Some(ChromeHover::Tab(slot.tab_id))
        || hovered == Some(ChromeHover::MuteTab(slot.tab_id))
        || hovered == Some(ChromeHover::CloseTab(slot.tab_id));

    if tabs.is_dragging(slot.tab_id) {
        canvas.fill_rounded_rect(
            x1,
            y1,
            x2,
            y2,
            TAB_PILL_RADIUS_PX,
            colors::TAB_DRAG_FILL,
            255,
        );
    } else if slot.is_active {
        canvas.fill_rounded_rect(
            x1,
            y1,
            x2,
            y2,
            TAB_PILL_RADIUS_PX,
            colors::TAB_ACTIVE_FILL,
            visual.fill_alpha,
        );
    } else if is_hovered || tabs.foreground() == Some(slot.tab_id) {
        canvas.fill_rounded_rect(
            x1,
            y1,
            x2,
            y2,
            TAB_PILL_RADIUS_PX,
            colors::TAB_HOVER_FILL,
            255,
        );
    }

    let center_y = (TAB_ROW_HEIGHT_PX as f32) * 0.5;
    if let Some(tab) = model.tabs.get(slot.tab_index) {
        let fav_x = visual.x + if slot.is_pinned { 10 } else { 12 };
        let fav_top = to_i32(TAB_ROW_HEIGHT_PX / 2).unwrap_or(19) - 8;
        if let Some(ref rgba) = tab.favicon_rgba_16x16 {
            canvas.blit_rgba_16x16(fav_x, fav_top + visual.y_offset, rgba);
        } else {
            icons::draw_petal_favicon(canvas, (fav_x + 8) as f32, center_y + y, slot.is_active);
        }

        if !slot.is_pinned {
            if slot.audio_state != AudioState::Silent && slot.width_px >= 64 {
                let mute_pos_x = x + 36.0;
                let mute_pos_y = center_y + y;
                if hovered == Some(ChromeHover::MuteTab(slot.tab_id)) {
                    canvas.fill_circle(
                        mute_pos_x,
                        mute_pos_y,
                        9.0,
                        colors::WHITE,
                        colors::CLOSE_TAB_HOVER_ALPHA,
                    );
                }
                icons::draw_audio_badge(
                    canvas,
                    mute_pos_x,
                    mute_pos_y,
                    slot.audio_state == AudioState::Muted,
                );
            }

            if slot.width_px >= 48 {
                let close_pos_x = x + (slot.width_px - 18) as f32;
                let close_pos_y = center_y + y;
                let close_hovered = hovered == Some(ChromeHover::CloseTab(slot.tab_id));
                if close_hovered {
                    canvas.fill_circle(
                        close_pos_x,
                        close_pos_y,
                        8.5,
                        colors::WHITE,
                        colors::CLOSE_TAB_HOVER_ALPHA,
                    );
                }
                let icon_color = if close_hovered {
                    colors::TEXT_PRIMARY
                } else if slot.is_active {
                    colors::TEXT_SECONDARY
                } else {
                    colors::ICON_MUTED
                };
                icons::draw_close(canvas, close_pos_x, close_pos_y, 4.5, 1.4, icon_color);
            }
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_window_controls(
    canvas: &mut PixelCanvas<'_>,
    geom: &ChromeGeometry,
    hovered: Option<ChromeHover>,
    is_maximized: bool,
) {
    paint_hover_pill(
        canvas,
        geom.tab_list_btn,
        hovered == Some(ChromeHover::TabListButton),
    );
    icons::draw_chevron_down(
        canvas,
        geom.tab_list_btn.center_x() as f32,
        geom.tab_list_btn.center_y() as f32,
        colors::TEXT_SECONDARY,
    );

    let row1_h = i32::try_from(TAB_ROW_HEIGHT_PX).unwrap_or(38);
    if hovered == Some(ChromeHover::MinButton) {
        canvas.fill_rect(
            i32::try_from(geom.min_btn.x1).unwrap_or(0),
            0,
            i32::try_from(geom.min_btn.x2).unwrap_or(0),
            row1_h,
            0x001F_1F24,
        );
    }
    icons::draw_minimize(
        canvas,
        geom.min_btn.center_x() as f32,
        geom.min_btn.center_y() as f32,
        colors::TEXT_SECONDARY,
    );

    if hovered == Some(ChromeHover::MaxButton) {
        canvas.fill_rect(
            i32::try_from(geom.max_btn.x1).unwrap_or(0),
            0,
            i32::try_from(geom.max_btn.x2).unwrap_or(0),
            row1_h,
            0x001F_1F24,
        );
    }
    icons::draw_maximize(
        canvas,
        geom.max_btn.center_x() as f32,
        geom.max_btn.center_y() as f32,
        is_maximized,
        colors::TEXT_SECONDARY,
    );

    let close_hovered = hovered == Some(ChromeHover::CloseButton);
    if close_hovered {
        canvas.fill_rect(
            i32::try_from(geom.close_btn.x1).unwrap_or(0),
            0,
            i32::try_from(geom.close_btn.x2).unwrap_or(0),
            row1_h,
            colors::WINDOW_CLOSE_HOVER_FILL,
        );
    }
    icons::draw_close(
        canvas,
        geom.close_btn.center_x() as f32,
        geom.close_btn.center_y() as f32,
        5.6,
        1.35,
        if close_hovered {
            colors::WHITE
        } else {
            colors::TEXT_SECONDARY
        },
    );
}

#[allow(clippy::cast_precision_loss)]
fn paint_toolbar_row(
    canvas: &mut PixelCanvas<'_>,
    geom: &ChromeGeometry,
    model: &ChromeViewModel,
    hovered: Option<ChromeHover>,
    omnibox_focused: bool,
) {
    paint_toolbar_nav_and_star(canvas, geom, model, hovered);
    paint_toolbar_omnibox(canvas, geom, model, omnibox_focused);
    paint_toolbar_utility_cluster(canvas, geom, model, hovered);
}

#[allow(clippy::cast_precision_loss)]
fn paint_toolbar_nav_and_star(
    canvas: &mut PixelCanvas<'_>,
    geom: &ChromeGeometry,
    model: &ChromeViewModel,
    hovered: Option<ChromeHover>,
) {
    paint_hover_pill(
        canvas,
        geom.back_btn,
        model.can_go_back && hovered == Some(ChromeHover::BackButton),
    );
    icons::draw_chevron_left(
        canvas,
        geom.back_btn.center_x() as f32,
        geom.back_btn.center_y() as f32,
        if model.can_go_back {
            colors::TEXT_SECONDARY
        } else {
            colors::ICON_MUTED
        },
    );

    paint_hover_pill(
        canvas,
        geom.forward_btn,
        model.can_go_forward && hovered == Some(ChromeHover::ForwardButton),
    );
    icons::draw_chevron_right(
        canvas,
        geom.forward_btn.center_x() as f32,
        geom.forward_btn.center_y() as f32,
        if model.can_go_forward {
            colors::TEXT_SECONDARY
        } else {
            colors::ICON_MUTED
        },
    );

    paint_hover_pill(
        canvas,
        geom.reload_btn,
        hovered == Some(ChromeHover::ReloadButton),
    );
    if model.is_loading {
        icons::draw_close(
            canvas,
            geom.reload_btn.center_x() as f32,
            geom.reload_btn.center_y() as f32,
            4.5,
            1.3,
            colors::TEXT_SECONDARY,
        );
    } else {
        icons::draw_reload(
            canvas,
            geom.reload_btn.center_x() as f32,
            geom.reload_btn.center_y() as f32,
            colors::TEXT_SECONDARY,
        );
    }

    paint_hover_pill(
        canvas,
        geom.bookmark_star_btn,
        hovered == Some(ChromeHover::BookmarkStarButton),
    );
    icons::draw_star(
        canvas,
        geom.bookmark_star_btn.center_x() as f32,
        geom.bookmark_star_btn.center_y() as f32,
        model.current_url_bookmarked,
        if model.current_url_bookmarked {
            colors::ACCENT_INDIGO
        } else {
            colors::TEXT_SECONDARY
        },
    );
}

#[allow(clippy::cast_precision_loss)]
fn paint_toolbar_omnibox(
    canvas: &mut PixelCanvas<'_>,
    geom: &ChromeGeometry,
    model: &ChromeViewModel,
    omnibox_focused: bool,
) {
    let omni = geom.omnibox_rect;
    canvas.fill_rounded_rect(
        omni.x1 as f32,
        omni.y1 as f32,
        omni.x2 as f32,
        omni.y2 as f32,
        OMNIBOX_RADIUS_PX,
        colors::OMNIBOX_FILL,
        255,
    );
    let (stroke_w, border_color) = if omnibox_focused {
        (1.5, colors::OMNIBOX_BORDER_FOCUSED)
    } else {
        (1.0, colors::OMNIBOX_BORDER_UNFOCUSED)
    };
    canvas.stroke_rounded_rect(
        omni.x1 as f32,
        omni.y1 as f32,
        omni.x2 as f32,
        omni.y2 as f32,
        OMNIBOX_RADIUS_PX,
        stroke_w,
        border_color,
        255,
    );

    let icon_pos_x = geom.omnibox_left_icon_rect.center_x() as f32;
    let icon_pos_y = geom.omnibox_left_icon_rect.center_y() as f32;
    if model.address_bar_text.is_empty() || model.showing_native_home {
        icons::draw_search(canvas, icon_pos_x, icon_pos_y, colors::TEXT_SECONDARY);
    } else {
        let is_https = model.address_bar_text.starts_with("https://");
        icons::draw_lock(
            canvas,
            icon_pos_x,
            icon_pos_y,
            is_https,
            if is_https {
                colors::TEXT_SECONDARY
            } else {
                colors::ICON_MUTED
            },
        );
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_toolbar_utility_cluster(
    canvas: &mut PixelCanvas<'_>,
    geom: &ChromeGeometry,
    model: &ChromeViewModel,
    hovered: Option<ChromeHover>,
) {
    let import_active = model.showing_native_home && model.native_home.show_import_passwords_view;
    let import_hovered = hovered == Some(ChromeHover::ImportPasswordsButton);
    let show_import_label = geom.import_passwords_btn.width() >= 64;
    if show_import_label {
        let r = geom.import_passwords_btn;
        let (fill_rgb, fill_alpha, border_alpha) = if import_active {
            (colors::ACCENT_INDIGO, 64_u8, 220_u8)
        } else if import_hovered {
            (colors::ACCENT_INDIGO, 42, 170)
        } else {
            (colors::ACCENT_INDIGO, 22, 110)
        };
        canvas.fill_rounded_rect(
            r.x1 as f32,
            r.y1 as f32,
            r.x2 as f32,
            r.y2 as f32,
            ICON_BUTTON_RADIUS_PX,
            fill_rgb,
            fill_alpha,
        );
        canvas.stroke_rounded_rect(
            r.x1 as f32,
            r.y1 as f32,
            r.x2 as f32,
            r.y2 as f32,
            ICON_BUTTON_RADIUS_PX,
            1.0,
            colors::ACCENT_INDIGO,
            border_alpha,
        );
        icons::draw_key_import(
            canvas,
            (r.x1 + 15) as f32,
            r.center_y() as f32,
            if import_active {
                colors::WHITE
            } else {
                colors::ACCENT_INDIGO
            },
        );
    } else {
        paint_hover_pill(
            canvas,
            geom.import_passwords_btn,
            import_active || import_hovered,
        );
        icons::draw_key_import(
            canvas,
            geom.import_passwords_btn.center_x() as f32,
            geom.import_passwords_btn.center_y() as f32,
            if import_active {
                colors::ACCENT_INDIGO
            } else {
                colors::TEXT_SECONDARY
            },
        );
    }

    paint_hover_pill(
        canvas,
        geom.downloads_btn,
        hovered == Some(ChromeHover::DownloadsButton),
    );
    icons::draw_downloads(
        canvas,
        geom.downloads_btn.center_x() as f32,
        geom.downloads_btn.center_y() as f32,
        colors::TEXT_SECONDARY,
    );

    paint_hover_pill(
        canvas,
        geom.menu_btn,
        hovered == Some(ChromeHover::MenuButton),
    );
    icons::draw_hamburger(
        canvas,
        geom.menu_btn.center_x() as f32,
        geom.menu_btn.center_y() as f32,
        colors::TEXT_SECONDARY,
    );
}

#[allow(clippy::cast_precision_loss)]
fn paint_bookmarks_row(
    canvas: &mut PixelCanvas<'_>,
    geom: &ChromeGeometry,
    model: &ChromeViewModel,
    chips: &[BookmarkChipSlot],
    hovered: Option<ChromeHover>,
) {
    paint_hover_pill(
        canvas,
        geom.bookmarks_apps_btn,
        hovered == Some(ChromeHover::BookmarksAppsButton),
    );
    icons::draw_apps_grid(
        canvas,
        geom.bookmarks_apps_btn.center_x() as f32,
        geom.bookmarks_apps_btn.center_y() as f32,
        colors::TEXT_SECONDARY,
    );
    canvas.v_line(
        i32::try_from(geom.bookmarks_divider_x).unwrap_or(38),
        79,
        99,
        colors::BORDER_SUBTLE,
    );

    for chip in chips {
        let is_chip_hovered = hovered == Some(ChromeHover::BookmarkChip(chip.tile_index));
        if is_chip_hovered {
            canvas.fill_rounded_rect(
                chip.rect.x1 as f32,
                chip.rect.y1 as f32,
                chip.rect.x2 as f32,
                chip.rect.y2 as f32,
                6.0,
                colors::WHITE,
                colors::HOVER_OVERLAY_ALPHA,
            );
        }
        let tile = model.native_home.pinned_tiles.get(chip.tile_index);
        if let Some(rgba) = tile.and_then(|t| t.favicon_rgba_16x16.as_ref()) {
            let fav_x = i32::try_from(chip.rect.x1.saturating_add(6)).unwrap_or(0);
            let fav_y = i32::try_from(chip.rect.center_y().saturating_sub(8)).unwrap_or(0);
            canvas.blit_rgba_16x16(fav_x, fav_y, rgba);
        } else {
            let accent = tile.map_or(colors::ACCENT_INDIGO, |t| t.accent_rgb);
            canvas.fill_circle(
                (chip.rect.x1 + 14) as f32,
                chip.rect.center_y() as f32,
                5.0,
                accent,
                230,
            );
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_hover_pill(canvas: &mut PixelCanvas<'_>, rect: theme::RectPx, is_hovered: bool) {
    if !is_hovered {
        return;
    }
    canvas.fill_rounded_rect(
        rect.x1 as f32,
        rect.y1 as f32,
        rect.x2 as f32,
        rect.y2 as f32,
        ICON_BUTTON_RADIUS_PX,
        colors::WHITE,
        colors::HOVER_OVERLAY_ALPHA,
    );
}

fn paint_native_home_cpu(hdc: HDC, state: &SharedWindowState) {
    let top = if state.is_fullscreen {
        0
    } else {
        to_i32(state.chrome_height()).unwrap_or(72)
    };
    let w = to_i32(state.client_width_px).unwrap_or(800);
    let h = to_i32(state.client_height_px).unwrap_or(600);
    if h <= top {
        return;
    }

    if state.native_home_show_import_passwords {
        import_passwords_view::paint_native_import_passwords_cpu(hdc, state, top, w, h);
        return;
    }

    fill_solid_rect(hdc, 0, top, w, h, color_from_u32(colors::NATIVE_HOME_BG));
    let heading = if state.native_home_show_history {
        "Petal History (0 Blink Renderers)"
    } else if state.native_home_show_downloads {
        "Petal Downloads (0 Blink Renderers)"
    } else if state.native_home_show_bookmarks {
        "Petal Bookmarks (0 Blink Renderers)"
    } else {
        "Petal Home (0 Blink Renderers)"
    };
    let branded = !state.native_home_show_bookmarks
        && !state.native_home_show_downloads
        && !state.native_home_show_history
        && branding::paint_home_logo(hdc, w, h, top);
    let old_font = if state.ui_font.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: Selecting cached `ui_font` into `hdc` for native Home surface text.
        unsafe { SelectObject(hdc, state.ui_font.cast()) }
    };
    if !branded {
        let sx = to_i32(scale_px_for_dpi(32, state.chrome_scale_dpi)).unwrap_or(32);
        let sy1 = top + to_i32(scale_px_for_dpi(24, state.chrome_scale_dpi)).unwrap_or(24);
        let sy2 = top + to_i32(scale_px_for_dpi(56, state.chrome_scale_dpi)).unwrap_or(56);
        let right = if state.native_home_show_history {
            w - to_i32(scale_px_for_dpi(160, state.chrome_scale_dpi)).unwrap_or(160)
        } else {
            w - sx
        };
        draw_text_line(
            hdc,
            heading,
            sx,
            sy1,
            right.max(sx),
            sy2,
            color_from_u32(colors::TEXT_PRIMARY),
        );
    }
    if state.native_home_show_history {
        paint_native_history_cpu(hdc, state, top, w, h);
    } else if state.native_home_show_downloads {
        paint_native_downloads_cpu(hdc, state, top, w, h);
    } else {
        let summary_top = if branded { top + 156 } else { top + 64 };
        let summary = format!(
            "Search: \"{}\" | Pinned Tiles: {}",
            state.native_home_search, state.native_home_tile_count
        );
        draw_text_line(
            hdc,
            &summary,
            32,
            summary_top,
            w - 32,
            summary_top + 28,
            color_from_u32(colors::TEXT_SECONDARY),
        );
    }
    if !old_font.is_null() {
        // SAFETY: Restoring previous font on `hdc`.
        unsafe { SelectObject(hdc, old_font) };
    }
}

fn format_history_age(visited_at_secs: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(visited_at_secs);
    let delta = (now - visited_at_secs).max(0);
    if delta < 60 {
        "Just now".to_owned()
    } else if delta < 3_600 {
        format!("{}m ago", delta / 60)
    } else if delta < 86_400 {
        format!("{}h ago", delta / 3_600)
    } else {
        format!("{}d ago", delta / 86_400)
    }
}

fn paint_native_history_cpu(hdc: HDC, state: &SharedWindowState, top: i32, w: i32, h: i32) {
    let chrome_w = state.chrome_width();
    paint_history_controls(hdc, state, top, w, chrome_w);
    paint_history_rows(hdc, state, top, w, h, chrome_w);
}

fn paint_history_controls(hdc: HDC, state: &SharedWindowState, top: i32, w: i32, chrome_w: u32) {
    let scale = |v: u32| to_i32(scale_px_for_dpi(v, state.chrome_scale_dpi)).unwrap_or(0);
    let chrome_top_logical = if state.is_fullscreen {
        0
    } else if state.show_bookmarks_bar {
        CHROME_WITH_BOOKMARKS_HEIGHT_PX
    } else {
        CHROME_STRIP_HEIGHT_PX
    };
    let pad_x = scale(32);

    if !state.history.is_empty() {
        let cx1 = scale(chrome_w.saturating_sub(148));
        let cx2 = scale(chrome_w.saturating_sub(32));
        let cy1 = scale(22) + top;
        let cy2 = scale(52) + top;
        fill_solid_rect(
            hdc,
            cx1,
            cy1,
            cx2,
            cy2,
            color_from_u32(colors::BORDER_SUBTLE),
        );
        draw_text_line(
            hdc,
            "Clear History",
            cx1 + scale(14),
            cy1,
            cx2 - scale(10),
            cy2,
            color_from_u32(colors::TEXT_PRIMARY),
        );
    }

    let (bx1, by1, bx2, by2) = history_search_box_logical(chrome_w, chrome_top_logical);
    let (sx1, sy1, sx2, sy2) = (scale(bx1), scale(by1), scale(bx2), scale(by2));
    let border_color = if state.history_search_focused {
        colors::OMNIBOX_BORDER_FOCUSED
    } else {
        colors::OMNIBOX_BORDER_UNFOCUSED
    };
    fill_solid_rect(hdc, sx1, sy1, sx2, sy2, color_from_u32(border_color));
    fill_solid_rect(
        hdc,
        sx1 + 1,
        sy1 + 1,
        sx2 - 1,
        sy2 - 1,
        color_from_u32(colors::OMNIBOX_FILL),
    );
    if state.history_search_hwnd.is_null() {
        let (text, color) = if state.native_home_search.is_empty() {
            (
                "Search history by title or URL...",
                color_from_u32(colors::ICON_MUTED),
            )
        } else {
            (
                state.native_home_search.as_str(),
                color_from_u32(colors::TEXT_PRIMARY),
            )
        };
        draw_text_line(hdc, text, sx1 + scale(12), sy1, sx2 - scale(36), sy2, color);
    }
    if !state.native_home_search.is_empty() {
        draw_text_line(
            hdc,
            "×",
            sx2 - scale(24),
            sy1,
            sx2 - scale(6),
            sy2,
            color_from_u32(colors::TEXT_SECONDARY),
        );
    }

    let query = state.native_home_search.trim();
    let subtitle = if state.history.is_empty() {
        if query.is_empty() {
            "No browsing history recorded yet.".to_owned()
        } else {
            format!("No history matching \"{query}\"")
        }
    } else if query.is_empty() {
        format!(
            "{} visited page(s) — Click an entry to open",
            state.history.len()
        )
    } else {
        format!(
            "{} match(es) for \"{query}\" — Click an entry to open",
            state.history.len()
        )
    };
    draw_text_line(
        hdc,
        &subtitle,
        pad_x,
        top + scale(106),
        w - pad_x,
        top + scale(134),
        color_from_u32(colors::TEXT_SECONDARY),
    );
}

fn paint_history_rows(
    hdc: HDC,
    state: &SharedWindowState,
    top: i32,
    w: i32,
    h: i32,
    chrome_w: u32,
) {
    let scale = |v: u32| to_i32(scale_px_for_dpi(v, state.chrome_scale_dpi)).unwrap_or(0);
    let pad_x = scale(32);
    let row_h = scale(52).max(1);
    let mut row_y = top + scale(140);
    let remove_x1 = scale(chrome_w.saturating_sub(60));
    let remove_x2 = scale(chrome_w.saturating_sub(32));
    for item in &state.history {
        if row_y + row_h > h {
            break;
        }
        fill_solid_rect(
            hdc,
            pad_x,
            row_y,
            w - pad_x,
            row_y + 1,
            color_from_u32(colors::BORDER_SUBTLE),
        );
        let heading = if item.title.is_empty() {
            &item.url
        } else {
            &item.title
        };
        draw_text_line(
            hdc,
            heading,
            pad_x,
            row_y + scale(6),
            remove_x1 - scale(8),
            row_y + scale(28),
            color_from_u32(colors::TEXT_PRIMARY),
        );
        let detail = format!(
            "{}  ·  {}",
            format_history_age(item.visited_at_secs),
            item.url
        );
        if !state.small_font.is_null() {
            // SAFETY: Switching to cached small font for URL/timestamp subtitle.
            unsafe { SelectObject(hdc, state.small_font.cast()) };
        }
        draw_text_line(
            hdc,
            &detail,
            pad_x,
            row_y + scale(28),
            remove_x1 - scale(8),
            row_y + scale(48),
            color_from_u32(colors::TEXT_SECONDARY),
        );
        if !state.ui_font.is_null() {
            // SAFETY: Restoring cached UI font for entry titles and next rows.
            unsafe { SelectObject(hdc, state.ui_font.cast()) };
        }
        draw_text_line(
            hdc,
            "×",
            remove_x1 + scale(8),
            row_y + scale(12),
            remove_x2,
            row_y + scale(38),
            color_from_u32(colors::TEXT_SECONDARY),
        );
        row_y += row_h;
    }
}

fn paint_native_downloads_cpu(hdc: HDC, state: &SharedWindowState, top: i32, w: i32, h: i32) {
    let count_text = if state.downloads.is_empty() {
        "No downloads recorded yet.".to_owned()
    } else {
        format!(
            "{} download(s) — Click a completed file to open",
            state.downloads.len()
        )
    };
    draw_text_line(
        hdc,
        &count_text,
        32,
        top + 64,
        w - 32,
        top + 92,
        color_from_u32(colors::TEXT_SECONDARY),
    );
    let row_h = to_i32(scale_px_for_dpi(52, state.chrome_scale_dpi)).unwrap_or(52);
    let mut row_y = top + to_i32(scale_px_for_dpi(104, state.chrome_scale_dpi)).unwrap_or(104);
    for item in &state.downloads {
        if row_y + row_h > h {
            break;
        }
        fill_solid_rect(
            hdc,
            32,
            row_y,
            w - 32,
            row_y + 1,
            color_from_u32(colors::BORDER_SUBTLE),
        );
        draw_text_line(
            hdc,
            &item.filename,
            32,
            row_y + 6,
            w - 32,
            row_y + 28,
            color_from_u32(colors::TEXT_PRIMARY),
        );
        let detail = format!(
            "{}  ·  {}",
            format_download_subtitle(item),
            if item.url.is_empty() {
                &item.target_path
            } else {
                &item.url
            }
        );
        if !state.small_font.is_null() {
            unsafe { SelectObject(hdc, state.small_font.cast()) };
        }
        draw_text_line(
            hdc,
            &detail,
            32,
            row_y + 28,
            w - 32,
            row_y + 48,
            color_from_u32(colors::TEXT_SECONDARY),
        );
        if !state.ui_font.is_null() {
            unsafe { SelectObject(hdc, state.ui_font.cast()) };
        }
        row_y += row_h;
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

const fn color_from_u32(rgb_hex: RgbHex) -> COLORREF {
    let r = ((rgb_hex >> 16) & 0xFF) as u8;
    let g = ((rgb_hex >> 8) & 0xFF) as u8;
    let b = (rgb_hex & 0xFF) as u8;
    rgb(r, g, b)
}

fn fill_solid_rect(dc: HDC, left: i32, top: i32, right: i32, bottom: i32, color: COLORREF) {
    let rect = RECT {
        left,
        top,
        right,
        bottom,
    };
    // SAFETY: `CreateSolidBrush` / `FillRect` / `DeleteObject` with valid `dc`.
    unsafe {
        let brush = CreateSolidBrush(color);
        if !brush.is_null() {
            FillRect(dc, &raw const rect, brush);
            DeleteObject(brush.cast());
        }
    }
}

fn draw_text_line(
    dc: HDC,
    text: &str,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    color: COLORREF,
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
        DrawTextW(
            dc,
            wide.as_mut_ptr(),
            len,
            &raw mut rect,
            DT_SINGLELINE_VCENTER | DT_LEFT_ELLIPSIS,
        );
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn to_i32(v: u32) -> Result<i32, UiError> {
    i32::try_from(v)
        .map_err(|_| UiError::InvalidGeometry(format!("coordinate {v} exceeds i32::MAX")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        CHROME_WITH_BOOKMARKS_HEIGHT_PX, FAVICON_RGBA_BYTES, TabGroupMeta, TabStripItem,
    };
    use crate::native_home::NativeHomeModel;
    use petal_core::TabLifecycleState;

    #[test]
    fn win32_drag_and_open_use_tab_row_messages() {
        use windows_sys::Win32::Graphics::Gdi::GetPixel;
        use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

        let mut win =
            Win32ChromeWindow::new_with_chrome_scale("Tab motion", 1280, 720, false, 120).unwrap();
        win.state.borrow_mut().tab_motion = TabMotion::new(true);
        let mut model = sample_model(false, false);
        model.tabs[1].audio_state = AudioState::Silent;
        let mut opened = model.tabs[1].clone();
        model.tabs[1].is_active = false;
        opened.id = TabId::new(3);
        let initial = win.render(&model).unwrap();
        win.drain_commands();

        let hwnd = win.hwnd;
        let send = |message, x| {
            let real_x = scale_px_for_dpi(x, 120);
            let point = isize::try_from(real_x).unwrap() | (23 << 16);
            unsafe { SendMessageW(hwnd, message, 0, point) };
        };
        send(WM_LBUTTONUP, initial.new_tab_button_x_px + 16);
        assert_eq!(win.drain_commands(), [UiCommand::NewTab]);
        model.tabs.push(opened);
        let layout = win.render(&model).unwrap();
        assert!(win.state.borrow().tab_timer_armed);

        let source = &layout.visible_tabs[1];
        let target = &layout.visible_tabs[2];
        send(WM_LBUTTONDOWN, source.x_px + 32);
        send(WM_MOUSEMOVE, target.x_px + 45);
        {
            let state = win.state.borrow();
            let geom = ChromeGeometry::compute(state.chrome_width(), false);
            state.paint_strip_band(&model, &layout, &geom, 0);
            let x = to_i32(scale_px_for_dpi(target.x_px + target.width_px / 2, 120)).unwrap();
            assert_eq!(
                unsafe { GetPixel(state.strip_dc, x, 10) },
                color_from_u32(colors::TAB_DRAG_FILL)
            );
        }
        send(WM_LBUTTONUP, target.x_px + 45);
        assert_eq!(
            win.drain_commands(),
            [UiCommand::ReorderTab {
                tab: source.tab_id,
                index: target.tab_index,
            }]
        );
        assert!(win.state.borrow().tab_motion.drag.is_none());
        assert_ne!(unsafe { GetCapture() }, win.hwnd);
        win.state
            .borrow_mut()
            .tab_motion
            .advance(Instant::now() + std::time::Duration::from_secs(1));
        unsafe { SendMessageW(hwnd, WM_TIMER, TAB_FRAME_TIMER, 0) };
        assert!(!win.state.borrow().tab_timer_armed);
    }

    fn sample_model(show_bookmarks_bar: bool, showing_native_home: bool) -> ChromeViewModel {
        let favicon = Box::new([0xFF_u8; FAVICON_RGBA_BYTES]);
        ChromeViewModel {
            tabs: vec![
                TabStripItem {
                    id: TabId::new(1),
                    title: "Pinned".to_owned(),
                    favicon_rgba_16x16: Some(favicon),
                    group_id: None,
                    is_pinned: true,
                    is_active: false,
                    lifecycle_state: TabLifecycleState::Active,
                    audio_state: AudioState::Silent,
                    is_keep_active: false,
                },
                TabStripItem {
                    id: TabId::new(2),
                    title: "Petal Browser".to_owned(),
                    favicon_rgba_16x16: None,
                    group_id: None,
                    is_pinned: false,
                    is_active: true,
                    lifecycle_state: TabLifecycleState::Active,
                    audio_state: AudioState::Playing,
                    is_keep_active: false,
                },
            ],
            groups: Vec::<TabGroupMeta>::new(),
            scroll_offset_px: 0,
            address_bar_text: "https://example.com".to_owned(),
            can_go_back: true,
            can_go_forward: false,
            is_loading: false,
            shields_active: true,
            current_url_bookmarked: false,
            show_bookmarks_bar,
            showing_native_home,
            fullscreen: false,
            mergeable_windows: Vec::new(),
            native_home: NativeHomeModel::new(),
        }
    }

    #[test]
    fn accelerator_mapping_covers_all_required_shortcuts() {
        let active = Some(TabId::new(42));
        assert_eq!(
            translate_accelerator(u16::from(b'T'), true, false, false, active),
            Some(UiCommand::NewTab)
        );
        assert_eq!(
            translate_accelerator(u16::from(b'N'), true, false, false, active),
            Some(UiCommand::NewWindow)
        );
        assert_eq!(
            translate_accelerator(u16::from(b'M'), true, true, false, active),
            Some(UiCommand::MergeWindows)
        );
        assert_eq!(
            translate_accelerator(u16::from(b'W'), true, false, false, active),
            Some(UiCommand::CloseTab(TabId::new(42)))
        );
        assert_eq!(
            translate_accelerator(u16::from(b'W'), true, false, false, None),
            None
        );
        assert_eq!(
            translate_accelerator(u16::from(b'T'), true, true, false, active),
            Some(UiCommand::ReopenClosedTab)
        );
        assert_eq!(
            translate_accelerator(u16::from(b'L'), true, false, false, active),
            Some(UiCommand::FocusAddressBar)
        );
        assert_eq!(
            translate_accelerator(u16::from(b'H'), true, false, false, active),
            Some(UiCommand::OpenHistory)
        );
        assert_eq!(
            translate_accelerator(u16::from(b'J'), true, false, false, active),
            Some(UiCommand::OpenDownloads)
        );
        assert_eq!(
            translate_accelerator(u16::from(b'D'), true, false, false, active),
            Some(UiCommand::ToggleBookmark)
        );
        assert_eq!(
            translate_accelerator(u16::from(b'F'), true, false, false, active),
            Some(UiCommand::OpenFindInPage)
        );
        assert_eq!(
            translate_accelerator(u16::from(b'P'), true, false, false, active),
            Some(UiCommand::PrintToPdf)
        );
        assert_eq!(
            translate_accelerator(u16::from(b'S'), true, false, false, active),
            Some(UiCommand::SavePage)
        );
        assert_eq!(
            translate_accelerator(u16::from(b'R'), true, false, false, active),
            Some(UiCommand::Reload(ReloadMode::Normal))
        );
        assert_eq!(
            translate_accelerator(u16::from(b'R'), true, true, false, active),
            Some(UiCommand::Reload(ReloadMode::BypassingCache))
        );
        assert_eq!(
            translate_accelerator(VK_OEM_PLUS, true, false, false, active),
            Some(UiCommand::ZoomDelta(0.1))
        );
        assert_eq!(
            translate_accelerator(VK_OEM_MINUS, true, false, false, active),
            Some(UiCommand::ZoomDelta(-0.1))
        );
        assert_eq!(
            translate_accelerator(u16::from(b'0'), true, false, false, active),
            Some(UiCommand::ZoomReset)
        );
        assert_eq!(
            translate_accelerator(VK_F5, false, false, false, active),
            Some(UiCommand::Reload(ReloadMode::Normal))
        );
        assert_eq!(
            translate_accelerator(VK_F5, false, true, false, active),
            Some(UiCommand::Reload(ReloadMode::BypassingCache))
        );
        assert_eq!(
            translate_accelerator(VK_F11, false, false, false, active),
            Some(UiCommand::ToggleFullscreen)
        );
        assert_eq!(
            translate_accelerator(VK_F12, false, false, false, active),
            Some(UiCommand::ToggleDevTools)
        );
        assert_eq!(
            translate_accelerator(VK_ESCAPE, false, true, false, active),
            Some(UiCommand::OpenTaskManager)
        );
    }

    #[test]
    fn dpi_scaling_calculates_expected_physical_pixels() {
        assert_eq!(scale_px_for_dpi(72, 96), 72);
        assert_eq!(scale_px_for_dpi(72, 144), 108);
        assert_eq!(scale_px_for_dpi(72, 192), 144);
        assert_eq!(scale_px_for_dpi(72, 0), 72);
    }

    #[test]
    fn win32_chrome_window_smoke_render_resize_and_hit_test() {
        let mut win = Win32ChromeWindow::new("Petal Test", 800, 600, false)
            .expect("hidden Win32ChromeWindow should create cleanly");
        assert!(win.uses_cpu_rendering_only());
        assert_eq!(win.backend_name(), "win32-gdi-cpu");
        assert!(win.window_dpi() >= 96);

        let handle = win.surface_handle();
        match handle {
            NativeSurfaceHandle::Win32Hwnd(hwnd) => {
                assert_ne!(hwnd, 0);
                assert_eq!(hwnd, win.content_hwnd());
            }
            other => panic!("expected Win32Hwnd, got {other:?}"),
        }

        // 72 px chrome strip at 800 px width = 800 * 72 * 4 bytes.
        assert_eq!(win.framebuffer_bytes(), 800 * 72 * 4);
        assert_eq!(win.content_bounds_px(false), (0, 72, 800, 528));
        assert_eq!(
            win.content_bounds_px(true),
            (
                0,
                CHROME_WITH_BOOKMARKS_HEIGHT_PX,
                800,
                600 - CHROME_WITH_BOOKMARKS_HEIGHT_PX
            )
        );

        let layout = win
            .render(&sample_model(false, false))
            .expect("render 72px strip");
        assert_eq!(layout.visible_tabs.len(), 2);

        // Hit-test pinned tab body, normal tab mute, normal tab close, and adjacent '+' button.
        assert_eq!(
            win.handle_click_at(20, 20),
            Some(TabStripHit::Tab(TabId::new(1)))
        );
        let normal = layout.visible_tabs.iter().find(|s| !s.is_pinned).unwrap();
        assert_eq!(
            win.handle_click_at(normal.x_px + 36, 16),
            Some(TabStripHit::MuteToggle(TabId::new(2)))
        );
        assert_eq!(
            win.handle_click_at(normal.x_px + normal.width_px - 5, 16),
            Some(TabStripHit::CloseButton(TabId::new(2)))
        );
        assert_eq!(
            win.handle_click_at(layout.new_tab_button_x_px + 10, 16),
            Some(TabStripHit::NewTabButton)
        );

        let cmds = win.drain_commands();
        assert_eq!(
            cmds,
            vec![
                UiCommand::SelectTab(TabId::new(1)),
                UiCommand::ToggleMute(TabId::new(2)),
                UiCommand::CloseTab(TabId::new(2)),
                UiCommand::NewTab,
            ]
        );

        // Toggle bookmarks bar (98 px) and native Home surface.
        win.render(&sample_model(true, true))
            .expect("render 98px strip + native home");
        assert_eq!(
            win.framebuffer_bytes(),
            800 * (CHROME_WITH_BOOKMARKS_HEIGHT_PX as usize) * 4
        );

        // Resize viewport to 1920x1080.
        win.set_viewport_size(1920, 1080)
            .expect("resize Win32ChromeWindow");
        assert_eq!(
            win.framebuffer_bytes(),
            1920 * (CHROME_WITH_BOOKMARKS_HEIGHT_PX as usize) * 4
        );
    }

    #[test]
    fn win32_strip_dib_release_reclaims_gdi_bitmap_and_private_working_set() {
        let mut win = Win32ChromeWindow::new("Petal DIB Reclaim Test", 1920, 1080, false)
            .expect("hidden Win32ChromeWindow should create cleanly");
        let model = sample_model(true, false);
        win.render(&model).expect("initial 98px render");

        // Verify original stock bitmap handle is tracked and height-only resize reuses the DIB.
        let stable_bitmap = win.state.borrow().strip_bitmap;
        assert!(
            !win.state.borrow().strip_old_bitmap.is_null(),
            "original stock bitmap must be preserved for Win32 GDI deselection"
        );
        win.set_viewport_size(1920, 900)
            .expect("height-only resize must succeed");
        assert_eq!(
            win.state.borrow().strip_bitmap,
            stable_bitmap,
            "height-only resize must reuse the existing top-strip DIB without reallocation"
        );
        win.set_viewport_size(1920, 1080)
            .expect("restore viewport height");

        let before = petal_metrics::sample_current_process()
            .expect("win32 PROCESS_MEMORY_COUNTERS_EX2 sample");

        let mut failed_bitmap_deletes = 0usize;
        for step in 0..64u32 {
            assert!(
                !win.state.borrow().strip_bitmap.is_null(),
                "active DIB bitmap must be non-null"
            );

            // Alternate width so every iteration must replace the 1920x98 (~735 KiB) DIB section.
            let next_width = if step % 2 == 0 { 1924 } else { 1920 };
            win.set_viewport_size(next_width, 1080)
                .expect("viewport resize must succeed");
            if !win.state.borrow().last_bitmap_delete_ok {
                failed_bitmap_deletes += 1;
            }
            win.render(&model)
                .expect("render must touch newly allocated DIB pages");
        }

        let after = petal_metrics::sample_current_process()
            .expect("win32 PROCESS_MEMORY_COUNTERS_EX2 sample after resizes");
        let pws_delta_bytes = after
            .private_working_set_bytes
            .saturating_sub(before.private_working_set_bytes);
        let commit_delta_bytes = after
            .private_commit_bytes
            .saturating_sub(before.private_commit_bytes);
        eprintln!(
            "[win32-dib-reclaim] iterations=64 failed_deletes={failed_bitmap_deletes} \
             pws_before_mib={:.2} pws_after_mib={:.2} pws_delta_mib={:.2} \
             commit_delta_mib={:.2}",
            petal_metrics::bytes_to_mib(before.private_working_set_bytes),
            petal_metrics::bytes_to_mib(after.private_working_set_bytes),
            petal_metrics::bytes_to_mib(pws_delta_bytes),
            petal_metrics::bytes_to_mib(commit_delta_bytes),
        );

        assert_eq!(
            failed_bitmap_deletes, 0,
            "old strip HBITMAP must be deselected before DeleteObject so DeleteObject succeeds synchronously"
        );
        // 64 x ~735 KiB = ~45.9 MiB if leaked; reclaimed path must stay well under 4 MiB delta.
        assert!(
            commit_delta_bytes < 4 * 1024 * 1024,
            "private commit grew by {:.2} MiB across 64 strip DIB resizes (expected < 4.00 MiB)",
            petal_metrics::bytes_to_mib(commit_delta_bytes),
        );
    }

    #[test]
    fn desktop_chrome_scales_layout_and_paint_within_the_existing_dib() {
        let mut win =
            Win32ChromeWindow::new_with_chrome_scale("Petal scale test", 1920, 720, false, 120)
                .expect("create scaled window");
        for (show_bookmarks, expected_height, buffer_height) in [(false, 90, 72), (true, 133, 106)]
        {
            let model = sample_model(show_bookmarks, false);
            let layout = win.render(&model).expect("render scaled chrome");
            assert_eq!(win.content_bounds_px(show_bookmarks).1, expected_height);
            assert_eq!(win.framebuffer_bytes(), 1920 * buffer_height * 4);

            let state = win.state.borrow();
            let geom = ChromeGeometry::compute(state.chrome_width(), show_bookmarks);
            assert_eq!(
                hit_test_chrome(
                    &state,
                    scale_px_for_dpi(geom.menu_btn.center_x(), 120),
                    scale_px_for_dpi(geom.menu_btn.center_y(), 120),
                ),
                Some(ChromeHover::MenuButton)
            );

            state.paint_strip_band(
                &model,
                &layout,
                &geom,
                to_i32(state.strip_height_px).expect("band height"),
            );
            unsafe { GdiFlush() };
            let bits = unsafe { std::slice::from_raw_parts(state.dib_bits, state.dib_bytes) };
            let last_row = (expected_height as usize - buffer_height - 1) * 1920 * 4;
            assert_eq!(&bits[last_row..last_row + 3], &[0x28, 0x22, 0x22]);
        }
    }

    #[test]
    fn caption_buttons_resize_without_reentrant_borrow() {
        use windows_sys::Win32::UI::WindowsAndMessaging::IsIconic;

        let mut win = Win32ChromeWindow::new("Petal Caption Test", 1000, 700, false)
            .expect("create test window");
        let geom = ChromeGeometry::compute(1000, false);
        for maximized in [true, false] {
            queue_click(win.hwnd, &win.state, geom.max_btn.center_x(), 16);
            assert_eq!(unsafe { IsZoomed(win.hwnd) } != 0, maximized);
            assert!(win.drain_commands().contains(&UiCommand::Resize));
        }
        queue_click(win.hwnd, &win.state, geom.min_btn.center_x(), 16);
        assert_ne!(unsafe { IsIconic(win.hwnd) }, 0);
        assert!(win.drain_commands().contains(&UiCommand::Resize));
    }

    #[test]
    fn win32_rebuild_strip_dib_rejects_overflow_without_leaking_or_destroying_active_dib() {
        let mut win = Win32ChromeWindow::new("Petal DIB Overflow Guard", 1280, 720, false)
            .expect("hidden Win32ChromeWindow should create cleanly");
        let orig_dc = win.state.borrow().strip_dc;
        let orig_bitmap = win.state.borrow().strip_bitmap;
        let orig_bytes = win.framebuffer_bytes();
        assert!(!orig_dc.is_null());
        assert!(!orig_bitmap.is_null());
        assert_eq!(orig_bytes, 1280 * (CHROME_STRIP_HEIGHT_PX as usize) * 4);

        // Width exceeding `i32::MAX` must fail validation BEFORE tearing down the active DIB or
        // allocating a memory DC (preventing an `HDC` leak on error).
        let err = win
            .rebuild_strip_dib(u32::MAX, CHROME_STRIP_HEIGHT_PX)
            .expect_err("i32-overflow width must be rejected");
        assert!(matches!(err, UiError::InvalidGeometry(_)));
        assert_eq!(win.state.borrow().strip_dc, orig_dc);
        assert_eq!(win.state.borrow().strip_bitmap, orig_bitmap);
        assert_eq!(win.framebuffer_bytes(), orig_bytes);

        // Public `set_viewport_size` must also reject i32-overflow width or height atomically
        // without corrupting stored dimensions or breaking subsequent `render` calls.
        let err_w = win
            .set_viewport_size(u32::MAX, 720)
            .expect_err("set_viewport_size must reject i32-overflow width");
        assert!(matches!(err_w, UiError::InvalidGeometry(_)));
        let err_h = win
            .set_viewport_size(1280, u32::MAX)
            .expect_err("set_viewport_size must reject i32-overflow height");
        assert!(matches!(err_h, UiError::InvalidGeometry(_)));
        assert_eq!(win.width_px, 1280);
        assert_eq!(win.height_px, 720);
        assert_eq!(win.state.borrow().client_width_px, 1280);
        assert_eq!(win.state.borrow().client_height_px, 720);
        assert_eq!(win.state.borrow().strip_dc, orig_dc);
        assert_eq!(win.state.borrow().strip_bitmap, orig_bitmap);
        let model = sample_model(false, false);
        win.render(&model)
            .expect("render must continue succeeding after rejected set_viewport_size");

        // Constructor must also reject i32-overflow dimensions upfront without leaking state.
        assert!(matches!(
            Win32ChromeWindow::new("Petal Overflow New W", u32::MAX, 720, false),
            Err(UiError::InvalidGeometry(_))
        ));
        assert!(matches!(
            Win32ChromeWindow::new("Petal Overflow New H", 1280, u32::MAX, false),
            Err(UiError::InvalidGeometry(_))
        ));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn frameless_csd_obsidian_palette_nchittest_and_toolbar_clicks() {
        use crate::native_home::BookmarkTile;
        use crate::theme::{ChromeGeometry, colors};
        use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

        let mut win = Win32ChromeWindow::new("Petal Frameless Test", 1000, 700, false)
            .expect("hidden Win32ChromeWindow should create cleanly");

        let mut model = sample_model(true, false);
        model.can_go_forward = true;
        model.native_home.pinned_tiles.push(BookmarkTile {
            id: 1,
            title: "Petal Docs".to_owned(),
            url: "https://petal.invalid/docs".to_owned(),
            accent_rgb: 0x6E_7B_F2,
            favicon_rgba_16x16: None,
        });

        let layout = win.render(&model).expect("render obsidian chrome");
        let geom = ChromeGeometry::compute(1000, true);

        // Verify '+' button is immediately adjacent to the last tab (not stranded at far right).
        let last_tab = layout.visible_tabs.last().expect("last tab");
        assert_eq!(
            layout.new_tab_button_x_px,
            last_tab.x_px + last_tab.width_px + 4
        );
        assert!(layout.new_tab_button_x_px < 400);

        // Verify Ultra-Dark Obsidian palette pixels in the CPU DIB.
        {
            let state = win.state.borrow();
            let bits = unsafe { std::slice::from_raw_parts(state.dib_bits, state.dib_bytes) };
            let px_at = |x: usize, y: usize| -> [u8; 3] {
                let idx = (y * 1000 + x) * 4;
                [bits[idx + 2], bits[idx + 1], bits[idx]]
            };
            assert_eq!(px_at(600, 16), [0x09, 0x09, 0x0B]);
            let active = layout.visible_tabs.iter().find(|t| t.is_active).unwrap();
            assert_eq!(px_at((active.x_px + 60) as usize, 8), [0x24, 0x24, 0x29]);
            assert_eq!(
                px_at(500, geom.omnibox_rect.y1 as usize - 1),
                [0x12, 0x12, 0x15]
            );
            assert_eq!(px_at(500, 105), [0x22, 0x22, 0x28]);

            let omni_mid_x = geom.omnibox_rect.center_x() as usize;
            assert_eq!(
                px_at(omni_mid_x, geom.omnibox_rect.y1 as usize),
                [0x2A, 0x2A, 0x32]
            );
        }

        // Simulate omnibox focus -> border transitions to #6E7BF2.
        {
            let mut state = win.state.borrow_mut();
            state.omnibox_focused = true;
            state.repaint_from_cached();
            let bits = unsafe { std::slice::from_raw_parts(state.dib_bits, state.dib_bytes) };
            let omni_mid_x = geom.omnibox_rect.center_x() as usize;
            let idx = ((geom.omnibox_rect.y1 as usize) * 1000 + omni_mid_x) * 4;
            let rgb_px = (u32::from(bits[idx + 2]) << 16)
                | (u32::from(bits[idx + 1]) << 8)
                | u32::from(bits[idx]);
            assert_eq!(rgb_px, colors::OMNIBOX_BORDER_FOCUSED);
        }

        // Verify WM_NCHITTEST: empty Row 1 space returns HTCAPTION; tabs/controls return HTCLIENT.
        let mut wr: RECT = unsafe { zeroed() };
        assert_ne!(unsafe { GetWindowRect(win.hwnd, &raw mut wr) }, 0);
        let pack_lparam = |sx: i32, sy: i32| -> LPARAM {
            let lx =
                isize::try_from(i32::from(i16::try_from(sx).unwrap_or(0)) & 0xFFFF).unwrap_or(0);
            let ly = isize::try_from(i32::from(i16::try_from(sy).unwrap_or(0)) & 0xFFFF)
                .unwrap_or(0)
                << 16;
            lx | ly
        };
        let drag_ht = unsafe {
            SendMessageW(
                win.hwnd,
                WM_NCHITTEST,
                0,
                pack_lparam(wr.left + 600, wr.top + 16),
            )
        };
        assert_eq!(drag_ht, ht_lresult(HTCAPTION));

        let close_cx = i32::try_from(geom.close_btn.center_x()).unwrap_or(0);
        let close_ht = unsafe {
            SendMessageW(
                win.hwnd,
                WM_NCHITTEST,
                0,
                pack_lparam(wr.left + close_cx, wr.top + 16),
            )
        };
        assert_eq!(close_ht, ht_lresult(HTCLIENT));

        let edge_ht = unsafe {
            SendMessageW(
                win.hwnd,
                WM_NCHITTEST,
                0,
                pack_lparam(wr.left + 1, wr.top + 200),
            )
        };
        assert_eq!(edge_ht, ht_lresult(HTLEFT));

        // Verify Row 2 & Row 3 click dispatch via WM_LBUTTONUP.
        let click = |cx: u32, cy: u32| {
            let lp = isize::try_from(cx).unwrap_or(0) | (isize::try_from(cy).unwrap_or(0) << 16);
            unsafe { SendMessageW(win.hwnd, WM_LBUTTONUP, 0, lp) };
        };
        click(geom.back_btn.center_x(), geom.back_btn.center_y());
        click(geom.forward_btn.center_x(), geom.forward_btn.center_y());
        click(geom.reload_btn.center_x(), geom.reload_btn.center_y());
        click(
            geom.bookmark_star_btn.center_x(),
            geom.bookmark_star_btn.center_y(),
        );
        click(
            geom.import_passwords_btn.center_x(),
            geom.import_passwords_btn.center_y(),
        );
        click(
            geom.bookmarks_apps_btn.center_x(),
            geom.bookmarks_apps_btn.center_y(),
        );
        let chips = geom.bookmark_chips(&model.native_home.pinned_tiles);
        assert_eq!(chips.len(), 1);
        click(chips[0].rect.center_x(), chips[0].rect.center_y());

        assert_eq!(
            win.drain_commands(),
            vec![
                UiCommand::GoBack,
                UiCommand::GoForward,
                UiCommand::Reload(ReloadMode::Normal),
                UiCommand::ToggleBookmark,
                UiCommand::OpenImportPasswords,
                UiCommand::OpenBookmarks,
                UiCommand::Navigate("https://petal.invalid/docs".to_owned()),
            ]
        );
    }

    #[test]
    fn downloads_page_renders_and_click_dispatches_open_download() {
        let mut win = Win32ChromeWindow::new("Petal Downloads Test", 960, 640, false)
            .expect("hidden Win32ChromeWindow should create cleanly");
        let mut model = sample_model(false, true);
        model.native_home.show_downloads_view = true;
        model.native_home.downloads = vec![crate::DownloadViewItem {
            filename: "petal-setup.exe".to_owned(),
            url: "https://petal.invalid/petal-setup.exe".to_owned(),
            target_path: r"C:\Users\Test\Downloads\petal-setup.exe".to_owned(),
            bytes_received: 1_048_576,
            total_bytes: Some(1_048_576),
            status_label: "Completed".to_owned(),
            is_completed: true,
        }];
        win.render(&model).expect("render downloads view");
        win.drain_commands();

        queue_click(win.hwnd, &win.state, 100, 72 + 120);
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::OpenDownload(
                r"C:\Users\Test\Downloads\petal-setup.exe".to_owned()
            )]
        );
    }

    #[test]
    fn history_page_renders_and_dispatches_open_delete_clear_and_search_clear() {
        let mut win = Win32ChromeWindow::new("Petal History Test", 960, 640, false)
            .expect("hidden Win32ChromeWindow should create cleanly");
        let mut model = sample_model(false, true);
        model.native_home.show_history_view = true;
        model.native_home.search_query = "rust".to_owned();
        model.native_home.history = vec![crate::HistoryViewItem {
            title: "The Rust Programming Language".to_owned(),
            url: "https://www.rust-lang.org/".to_owned(),
            visited_at_secs: 1_700_000_000,
        }];
        win.render(&model).expect("render history view");
        win.drain_commands();

        // Click on the history row -> Navigate to URL.
        queue_click(win.hwnd, &win.state, 120, 72 + 156);
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::Navigate("https://www.rust-lang.org/".to_owned())]
        );

        // Click on the row's remove "×" button -> DeleteHistoryEntry.
        queue_click(win.hwnd, &win.state, 960 - 44, 72 + 156);
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::DeleteHistoryEntry(
                "https://www.rust-lang.org/".to_owned()
            )]
        );

        // Click the search bar clear button -> SearchHistory("").
        queue_click(win.hwnd, &win.state, 32 + 640 - 12, 72 + 80);
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::SearchHistory(String::new())]
        );

        // Click "Clear History" in the header -> ClearHistory.
        queue_click(win.hwnd, &win.state, 960 - 60, 72 + 36);
        assert_eq!(win.drain_commands(), vec![UiCommand::ClearHistory]);
    }

    #[test]
    fn import_passwords_page_renders_and_dispatches_selection_import_csv_reveal_and_delete() {
        let mut win = Win32ChromeWindow::new("Petal Import Passwords Test", 1000, 720, false)
            .expect("hidden Win32ChromeWindow should create cleanly");
        let mut model = sample_model(false, true);
        model.native_home.show_import_passwords_view = true;
        model.native_home.detected_browsers = vec![
            crate::DetectedBrowserItem {
                id: "chrome:Default".to_owned(),
                name: "Google Chrome".to_owned(),
                profile_label: "Default".to_owned(),
                kind: crate::BrowserKind::Chrome,
                accent_rgb: 0x42_85_F4,
                detected_logins_hint: Some(8),
                has_data: true,
                status_hint: "8 logins ready".to_owned(),
            },
            crate::DetectedBrowserItem {
                id: "firefox:default-release".to_owned(),
                name: "Mozilla Firefox".to_owned(),
                profile_label: "default-release".to_owned(),
                kind: crate::BrowserKind::Firefox,
                accent_rgb: 0xFF_71_39,
                detected_logins_hint: Some(3),
                has_data: true,
                status_hint: "3 logins ready".to_owned(),
            },
        ];
        model.native_home.selected_browser_index = Some(0);
        model.native_home.saved_passwords = vec![crate::SavedPasswordViewItem {
            id: 42,
            origin_url: "https://github.com".to_owned(),
            username: "octocat".to_owned(),
            password: "secret".to_owned(),
            source_browser: "Google Chrome".to_owned(),
        }];
        win.render(&model).expect("render import passwords view");
        win.drain_commands();

        let layout = crate::import_layout::ImportPageLayout::compute(1000, 72, &model.native_home);
        // Select second browser card -> SelectImportBrowser(1).
        let card1 = layout.browser_cards[1].1;
        queue_click(win.hwnd, &win.state, card1.center_x(), card1.center_y());
        // Click primary CTA -> ImportPasswordsFromBrowser(1).
        queue_click(
            win.hwnd,
            &win.state,
            layout.import_btn.center_x(),
            layout.import_btn.center_y(),
        );
        // Click CSV button -> ImportPasswordsFromCsv.
        queue_click(
            win.hwnd,
            &win.state,
            layout.csv_btn.center_x(),
            layout.csv_btn.center_y(),
        );
        // Click Rescan -> RefreshDetectedBrowsers.
        queue_click(
            win.hwnd,
            &win.state,
            layout.rescan_btn.center_x(),
            layout.rescan_btn.center_y(),
        );
        // Click Show Passwords -> ToggleShowPasswords.
        queue_click(
            win.hwnd,
            &win.state,
            layout.toggle_reveal_btn.center_x(),
            layout.toggle_reveal_btn.center_y(),
        );
        // Click Delete on saved password -> DeleteSavedPassword(42).
        let del = layout.password_rows[0].2;
        queue_click(win.hwnd, &win.state, del.center_x(), del.center_y());
        // Click Clear All -> ClearSavedPasswords.
        let clear = layout.clear_btn.expect("clear button visible");
        queue_click(win.hwnd, &win.state, clear.center_x(), clear.center_y());

        assert_eq!(
            win.drain_commands(),
            vec![
                UiCommand::SelectImportBrowser(1),
                UiCommand::ImportPasswordsFromBrowser(1),
                UiCommand::ImportPasswordsFromCsv,
                UiCommand::RefreshDetectedBrowsers,
                UiCommand::ToggleShowPasswords,
                UiCommand::DeleteSavedPassword(42),
                UiCommand::ClearSavedPasswords,
            ]
        );
    }

    #[test]
    fn import_passwords_page_scrolls_and_hit_tests_cleanly() {
        let mut win =
            Win32ChromeWindow::new("Petal Import Passwords Scroll Test", 1000, 720, false)
                .expect("hidden Win32ChromeWindow should create cleanly");
        let mut model = sample_model(false, true);
        model.native_home.show_import_passwords_view = true;
        model.native_home.saved_passwords = (1..=20)
            .map(|i| crate::SavedPasswordViewItem {
                id: i,
                origin_url: format!("https://site{i}.example"),
                username: format!("user{i}"),
                password: "pw".to_owned(),
                source_browser: "Chrome".to_owned(),
            })
            .collect();
        win.render(&model)
            .expect("render scrollable passwords list");
        win.drain_commands();

        let wheel_down = usize::from((-120_i16).cast_unsigned()) << 16;
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                win.hwnd, 0x020A, wheel_down, 0,
            );
        }
        let scrolled_y = win.state.borrow().import_scroll_y;
        assert!(scrolled_y > 0, "WM_MOUSEWHEEL must advance import_scroll_y");
        unsafe {
            windows_sys::Win32::Graphics::Gdi::UpdateWindow(win.hwnd);
        }
        let scrolled_layout =
            crate::import_layout::ImportPageLayout::compute(1000, 72, &model.native_home);
        let row2 = scrolled_layout.password_rows[1];
        queue_click(
            win.hwnd,
            &win.state,
            row2.2.center_x(),
            row2.2.center_y() - scrolled_y,
        );
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::DeleteSavedPassword(2)]
        );
    }

    #[test]
    fn win32_fullscreen_hides_chrome_expands_content_and_restores_placement() {
        use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

        let mut win = Win32ChromeWindow::new("Petal Fullscreen Test", 960, 640, false)
            .expect("hidden Win32ChromeWindow should create cleanly");
        win.render(&sample_model(false, false))
            .expect("initial render");
        win.drain_commands();

        let mut initial_rect: RECT = unsafe { zeroed() };
        assert_ne!(unsafe { GetWindowRect(win.hwnd, &raw mut initial_rect) }, 0);
        assert_eq!(win.content_bounds_px(false), (0, 72, 960, 568));
        assert!(!win.is_fullscreen());

        win.set_fullscreen(true).expect("enter fullscreen");
        assert!(win.is_fullscreen());
        assert_eq!(unsafe { IsWindowVisible(win.hwnd) }, 0);

        let mut fs_rect: RECT = unsafe { zeroed() };
        assert_ne!(unsafe { GetWindowRect(win.hwnd, &raw mut fs_rect) }, 0);
        let fs_w = u32::try_from(fs_rect.right - fs_rect.left).unwrap_or(0);
        let fs_h = u32::try_from(fs_rect.bottom - fs_rect.top).unwrap_or(0);
        assert_eq!(win.content_bounds_px(false), (0, 0, fs_w, fs_h));
        assert_eq!(win.content_bounds_px(true), (0, 0, fs_w, fs_h));

        let mut child_rect: RECT = unsafe { zeroed() };
        assert_ne!(
            unsafe { GetClientRect(win.content_hwnd, &raw mut child_rect) },
            0
        );
        assert_eq!(
            (
                u32::try_from(child_rect.right).unwrap_or(0),
                u32::try_from(child_rect.bottom).unwrap_or(0)
            ),
            (fs_w, fs_h)
        );

        // In fullscreen, top chrome area is pure HTCLIENT (no caption drag or resize borders)
        // and clicks in the top strip are ignored.
        let pack_lparam = |sx: i32, sy: i32| -> LPARAM {
            let lx =
                isize::try_from(i32::from(i16::try_from(sx).unwrap_or(0)) & 0xFFFF).unwrap_or(0);
            let ly = isize::try_from(i32::from(i16::try_from(sy).unwrap_or(0)) & 0xFFFF)
                .unwrap_or(0)
                << 16;
            lx | ly
        };
        let ht = unsafe {
            SendMessageW(
                win.hwnd,
                WM_NCHITTEST,
                0,
                pack_lparam(fs_rect.left + 400, fs_rect.top + 16),
            )
        };
        assert_eq!(ht, ht_lresult(HTCLIENT));
        win.drain_commands();
        queue_click(win.hwnd, &win.state, 120, 16);
        assert!(win.drain_commands().is_empty());

        // Exit fullscreen restores original dimensions and chrome offset.
        win.set_fullscreen(false).expect("exit fullscreen");
        assert!(!win.is_fullscreen());
        assert_eq!(unsafe { IsWindowVisible(win.hwnd) }, 0);
        let mut restored_rect: RECT = unsafe { zeroed() };
        assert_ne!(
            unsafe { GetWindowRect(win.hwnd, &raw mut restored_rect) },
            0
        );
        assert_eq!(restored_rect.left, initial_rect.left);
        assert_eq!(restored_rect.top, initial_rect.top);
        assert_eq!(restored_rect.right, initial_rect.right);
        assert_eq!(restored_rect.bottom, initial_rect.bottom);
        assert_eq!(win.content_bounds_px(false).1, 72);
    }
}
