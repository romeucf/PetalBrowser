//! Win32 CPU-only GDI/DIB chrome surface and child `WebContents` container `HWND`.
//!
//! Renders the 72 px (or 98 px with bookmarks bar) frameless CSD top chrome strip and
//! optional zero-renderer native Home/Bookmarks surface using pure CPU `CreateDIBSection` +
//! `BitBlt` with zero GPU, Direct3D, Vulkan, OpenGL, `wgpu`, or `WebView` contexts.

mod branding;
mod chrome_motion;
mod color_text;
mod default_browser;
mod desktop;
mod download_shell;
mod downloads_view;
mod history_view;
mod home_clock;
mod home_editor;
mod home_input;
mod home_view;
mod import_passwords_view;
mod main_menu;
mod omnibox_popup;
mod password_prompt;
mod pointer_cursor;
mod tab_favicon_motion;
mod tab_motion;
mod win_auth;
pub use default_browser::{
    is_default_browser, open_default_browser_settings, register_default_browser,
    try_forward_new_window_to_running_instance, try_forward_urls_to_running_instance,
};
pub use desktop::{DesktopChrome, attach_parent_console, dispatch_windows, show_launch_error};
pub use download_shell::{default_downloads_directory, open_download_path, reveal_download_path};
pub use history_view::copy_text_to_clipboard;
pub use home_view::pick_wallpaper_image_file;
pub use import_passwords_view::{pick_password_csv_file, pick_password_csv_save_file};
pub use win_auth::verify_windows_password;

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
    DrawFocusRect, DrawTextW, EndPaint, ExcludeClipRect, FF_SWISS, FW_NORMAL, FW_SEMIBOLD,
    FillRect, GdiFlush, GetMonitorInfoW, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect,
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
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, EVENT_OBJECT_SHOW,
    GWL_STYLE, GWLP_USERDATA, GetClientRect, GetMessageExtraInfo, GetWindowLongPtrW,
    GetWindowPlacement, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, HTBOTTOM,
    HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT,
    HTTOPRIGHT, HWND_TOP, IDC_ARROW, IsIconic, IsWindowVisible, IsZoomed, KillTimer, LoadCursorW,
    MoveWindow, NCCALCSIZE_PARAMS, OBJID_CLIENT, PostMessageW, RegisterClassExW, SIZE_MINIMIZED,
    SM_CXFRAME, SM_CXPADDEDBORDER, SM_CYFRAME, SPI_GETCLIENTAREAANIMATION, SW_HIDE, SW_MAXIMIZE,
    SW_MINIMIZE, SW_RESTORE, SW_SHOW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SetTimer, SetWindowLongPtrW, SetWindowPlacement,
    SetWindowPos, SetWindowTextW, ShowWindow, SystemParametersInfoW, WINDOWPLACEMENT, WM_APP,
    WM_CANCELMODE, WM_CAPTURECHANGED, WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_DESTROY,
    WM_GETOBJECT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NCCALCSIZE, WM_NCHITTEST, WM_PAINT, WM_SETFOCUS, WM_SETTINGCHANGE, WM_SHOWWINDOW, WM_SIZE,
    WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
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
use crate::motion::{AnimatedFloat, EaseCurve, durations, lerp_f32, lerp_rgb, lerp_u8};
use crate::tab_strip::{
    NEW_TAB_BUTTON_WIDTH_PX, TAB_CLOSE_BUTTON_MIN_WIDTH_PX, TAB_CLOSE_BUTTON_RADIUS_PX,
    TAB_CLOSE_BUTTON_RIGHT_OFFSET_PX, TAB_ROW_HEIGHT_PX, TabStripHit, TabStripLayout,
    VirtualizedTabStrip, VisibleTabSlot,
};
use crate::theme::{
    self, BookmarkChipSlot, ChromeGeometry, ICON_BUTTON_RADIUS_PX, OMNIBOX_RADIUS_PX,
    RIGHT_CONTROLS_WIDTH_PX, RgbHex, TAB_PILL_RADIUS_PX, TAB_PILL_VERTICAL_MARGIN_PX, colors,
};
use chrome_motion::ChromeMotion;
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
const DT_NOPREFIX_FLAG: u32 = 0x0000_0800;
const DT_LEFT_ELLIPSIS: u32 = 0x0000_8024 | DT_NOPREFIX_FLAG;
const EN_SETFOCUS_CODE: u32 = 0x0100;
const EN_KILLFOCUS_CODE: u32 = 0x0200;
const EN_CHANGE_CODE: u32 = 0x0300;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_MOUSEHWHEEL: u32 = 0x020E;
const TAB_FRAME_TIMER: usize = 0x5046;
const SWIPE_IDLE_TIMER: usize = 0x5047;
const TAB_FRAME_INTERVAL_MS: u32 = durations::FRAME_INTERVAL_MS;
const SWIPE_IDLE_MS: u32 = 95;
const SWIPE_INERTIA_UNLOCK_MS: u128 = 240;
const SWIPE_WHEEL_TO_PX: f32 = 100.0 / 120.0;
const SWIPE_ENGAGE_PX: f32 = 48.0;
const SWIPE_THRESHOLD_PX: f32 = 440.0;
const SWIPE_INSTANT_COMMIT_PX: f32 = 700.0;
const SWIPE_MAX_PX_PER_MS: f32 = 3.2;
const SWIPE_INERTIA_DECAY_RATIO: f32 = 0.95;
const SWIPE_INERTIA_DECAY_STREAK: u8 = 3;
const SWIPE_INERTIA_DAMPING: f32 = 0.2;
const PRIVATE_ACCENT_VIOLET: RgbHex = 0x8B_5C_F6;
const LOADING_BAR_TIP: RgbHex = 0x9C_A6_FF;

/// Tracks Precision Touchpad horizontal `WM_MOUSEHWHEEL` gestures on native GDI surfaces
/// and drives the CPU-rendered edge swipe pill animation.
struct NativeSwipeState {
    dir: i8,
    pending_px: f32,
    accum_px: f32,
    prev_step: f32,
    peak_step: f32,
    decay_streak: u8,
    last_event: Option<Instant>,
    locked_until_idle: bool,
    visual_dir: i8,
    visual_armed: bool,
    visual_progress: AnimatedFloat,
    visual_alpha: AnimatedFloat,
}

impl NativeSwipeState {
    const fn new() -> Self {
        Self {
            dir: 0,
            pending_px: 0.0,
            accum_px: 0.0,
            prev_step: 0.0,
            peak_step: 0.0,
            decay_streak: 0,
            last_event: None,
            locked_until_idle: false,
            visual_dir: 0,
            visual_armed: false,
            visual_progress: AnimatedFloat::new(0.0),
            visual_alpha: AnimatedFloat::new(0.0),
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn feed_delta(
        &mut self,
        delta: i32,
        can_go_back: bool,
        can_go_forward: bool,
        enabled: bool,
        now: Instant,
    ) -> (bool, Option<bool>) {
        let gap_ms = self.last_event.map_or(16.0_f32, |prev| {
            let elapsed = now.saturating_duration_since(prev).as_millis();
            if elapsed > SWIPE_INERTIA_UNLOCK_MS {
                self.locked_until_idle = false;
                if self.dir == 0 {
                    self.pending_px = 0.0;
                } else if self.accum_px <= 0.0 {
                    self.dir = 0;
                    self.pending_px = 0.0;
                }
            } else if elapsed > u128::from(SWIPE_IDLE_MS) && self.dir == 0 {
                self.pending_px = 0.0;
            }
            (elapsed as f32).clamp(4.0, 40.0)
        });
        self.last_event = Some(now);

        if delta == 0 || self.locked_until_idle {
            return (false, None);
        }

        // Convert Win32 horizontal wheel delta (120 per detent) into Chromium-equivalent CSS px.
        let step_px = (delta as f32) * SWIPE_WHEEL_TO_PX;
        let max_step = gap_ms * SWIPE_MAX_PX_PER_MS;

        if self.dir == 0 {
            self.pending_px += step_px;
            if self.pending_px.abs() < SWIPE_ENGAGE_PX {
                return (false, None);
            }
            let next_dir: i8 = if self.pending_px < 0.0 { -1 } else { 1 };
            let allowed = if next_dir < 0 {
                can_go_back
            } else {
                can_go_forward
            };
            if !allowed {
                self.pending_px = 0.0;
                self.locked_until_idle = true;
                return (false, None);
            }
            self.dir = next_dir;
            self.visual_dir = next_dir;
            self.accum_px = (self.pending_px.abs() - SWIPE_ENGAGE_PX).min(max_step);
            self.pending_px = 0.0;
            self.prev_step = 0.0;
            self.peak_step = 0.0;
            self.decay_streak = 0;
        } else {
            let signed = step_px * f32::from(self.dir);
            if signed > 0.0 {
                if self.prev_step > 0.0
                    && (signed <= self.prev_step * SWIPE_INERTIA_DECAY_RATIO
                        || (self.decay_streak >= SWIPE_INERTIA_DECAY_STREAK
                            && signed <= self.prev_step
                            && signed < self.peak_step * 0.6))
                {
                    self.decay_streak = self.decay_streak.saturating_add(1);
                } else {
                    self.decay_streak = 0;
                }
                self.prev_step = signed;
                if signed > self.peak_step {
                    self.peak_step = signed;
                }
                let mut contrib = signed.min(max_step);
                if self.decay_streak >= SWIPE_INERTIA_DECAY_STREAK {
                    contrib *= SWIPE_INERTIA_DAMPING;
                }
                self.accum_px += contrib;
            } else {
                self.decay_streak = 0;
                self.prev_step = 0.0;
                self.peak_step = 0.0;
                self.accum_px = (self.accum_px + signed).max(0.0);
                if self.accum_px <= 0.0 && signed < -4.0 {
                    self.cancel(enabled, now);
                    return (true, None);
                }
            }
        }

        let p = (self.accum_px / SWIPE_THRESHOLD_PX).clamp(0.0, 1.25);
        self.visual_armed = self.accum_px >= SWIPE_THRESHOLD_PX;
        self.visual_progress.snap(p);
        self.visual_alpha
            .snap((0.40 + p.min(1.0) * 0.60).clamp(0.0, 1.0));

        if self.accum_px >= SWIPE_INSTANT_COMMIT_PX {
            let forward = self.dir > 0;
            self.commit(enabled, now);
            return (true, Some(forward));
        }

        (true, None)
    }

    fn finish_idle(&mut self, enabled: bool, now: Instant) -> Option<bool> {
        self.pending_px = 0.0;
        if self.dir == 0 {
            return None;
        }
        if self.accum_px >= SWIPE_THRESHOLD_PX {
            let forward = self.dir > 0;
            self.commit(enabled, now);
            Some(forward)
        } else {
            self.cancel(enabled, now);
            None
        }
    }

    fn commit(&mut self, enabled: bool, now: Instant) {
        self.dir = 0;
        self.pending_px = 0.0;
        self.accum_px = 0.0;
        self.prev_step = 0.0;
        self.peak_step = 0.0;
        self.decay_streak = 0;
        self.locked_until_idle = true;
        self.visual_armed = true;
        self.visual_progress
            .animate_to(1.25, now, durations::FAST, EaseCurve::OutExpo, enabled);
        self.visual_alpha
            .animate_to(0.0, now, durations::FAST, EaseCurve::Exit, enabled);
    }

    fn cancel(&mut self, enabled: bool, now: Instant) {
        self.dir = 0;
        self.pending_px = 0.0;
        self.accum_px = 0.0;
        self.prev_step = 0.0;
        self.peak_step = 0.0;
        self.decay_streak = 0;
        self.visual_armed = false;
        self.visual_progress
            .animate_to(0.0, now, durations::FAST, EaseCurve::OutExpo, enabled);
        self.visual_alpha
            .animate_to(0.0, now, durations::FAST, EaseCurve::Exit, enabled);
    }

    fn advance(&mut self, now: Instant) {
        self.visual_progress.advance(now);
        self.visual_alpha.advance(now);
        if !self.visual_alpha.is_active() && self.visual_alpha.value(now) <= 0.01 && self.dir == 0 {
            self.visual_dir = 0;
            self.visual_armed = false;
        }
    }

    const fn has_frames(&self) -> bool {
        self.visual_progress.is_active() || self.visual_alpha.is_active()
    }

    fn clear_frames(&mut self) {
        self.dir = 0;
        self.pending_px = 0.0;
        self.accum_px = 0.0;
        self.prev_step = 0.0;
        self.peak_step = 0.0;
        self.decay_streak = 0;
        self.visual_dir = 0;
        self.visual_armed = false;
        self.visual_progress.snap(0.0);
        self.visual_alpha.snap(0.0);
    }

    fn is_visible(&self, now: Instant) -> bool {
        self.visual_dir != 0 && self.visual_alpha.value(now) > 0.02
    }
}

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
    DownloadsButton,
    MenuButton,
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
    chrome_motion: ChromeMotion,
    native_swipe: NativeSwipeState,
    tab_timer_armed: bool,
    window_visible: bool,
    swipe_idle_armed: bool,
    bookmark_chips: Vec<BookmarkChipSlot>,
    active_tab: Option<TabId>,
    content_hwnd: HWND,
    omnibox_hwnd: HWND,
    history_search_hwnd: HWND,
    downloads_search_hwnd: HWND,
    home_search_hwnd: HWND,
    modal_name_hwnd: HWND,
    modal_url_hwnd: HWND,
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
    title_font: HFONT,
    semibold_font: HFONT,
    omnibox_brush: HBRUSH,
    home_search_brush: HBRUSH,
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
    home_search_focused: bool,
    home_search_programmatic: bool,
    address_edited: bool,
    is_maximized: bool,
    is_fullscreen: bool,
    saved_placement: Option<SavedWindowPlacement>,
    hovered: Option<ChromeHover>,
    tracking_mouse: bool,
    reload_action: UiCommand,
    native_home_search: String,
    native_home_tile_count: usize,
    pinned_tiles: Vec<crate::BookmarkTile>,
    ntp_prefs: crate::NewTabPrefs,
    home_clock: RefCell<home_clock::ClockRuntime>,
    home_editor_hwnd: HWND,
    home_editor_bounds: [u32; 3],
    most_visited: Vec<crate::MostVisitedSite>,
    wallpaper: Option<std::sync::Arc<crate::WallpaperTexture>>,
    wallpaper_missing: bool,
    undo_removed_shortcut_title: Option<String>,
    home_scroll_y: u32,
    home_drawer_scroll_y: u32,
    home_hovered: Option<crate::home_layout::HomePageHit>,
    home_focus: Option<crate::home_layout::HomeFocusTarget>,
    home_overlay: crate::home_layout::HomeOverlayKind,
    shortcut_modal: home_view::ShortcutModalState,
    home_tile_drag: Option<home_view::TileDragState>,
    home_scrim_dragging: bool,
    home_toast: Option<home_view::HomeToast>,
    home_motion: home_view::HomeMotion,
    native_home_show_bookmarks: bool,
    native_home_show_downloads: bool,
    native_home_show_history: bool,
    native_home_show_import_passwords: bool,
    downloads: Vec<std::sync::Arc<crate::DownloadViewItem>>,
    history: std::sync::Arc<Vec<crate::HistoryViewItem>>,
    history_revision: u64,
    recently_closed: Vec<crate::ClosedTabViewItem>,
    history_state: crate::history_state::HistoryState,
    history_rows_cache: RefCell<history_view::HistoryRowsCache>,
    history_toast_timer_armed: bool,
    history_origin: Instant,
    detected_browsers: Vec<crate::DetectedBrowserItem>,
    selected_browser_index: Option<usize>,
    import_feedback: Option<crate::ImportFeedback>,
    saved_passwords: Vec<crate::SavedPasswordViewItem>,
    reveal_passwords: bool,
    import_scroll_y: u32,
    import_hovered: Option<crate::import_layout::ImportPageHit>,
    history_scroll_y: u32,
    history_hovered: Option<crate::history_layout::HistoryPageHit>,
    downloads_page: downloads_view::DownloadsPage,
}

impl SharedWindowState {
    fn new(width_px: u32, height_px: u32, chrome_scale_dpi: u32) -> Self {
        let animations = client_area_animations_enabled();
        Self {
            commands: VecDeque::new(),
            last_layout: None,
            last_model: None,
            tab_motion: TabMotion::new(animations),
            chrome_motion: ChromeMotion::new(animations),
            native_swipe: NativeSwipeState::new(),
            tab_timer_armed: false,
            window_visible: false,
            swipe_idle_armed: false,
            bookmark_chips: Vec::new(),
            active_tab: None,
            content_hwnd: ptr::null_mut(),
            omnibox_hwnd: ptr::null_mut(),
            history_search_hwnd: ptr::null_mut(),
            downloads_search_hwnd: ptr::null_mut(),
            home_search_hwnd: ptr::null_mut(),
            modal_name_hwnd: ptr::null_mut(),
            modal_url_hwnd: ptr::null_mut(),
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
            title_font: ptr::null_mut(),
            semibold_font: ptr::null_mut(),
            omnibox_brush: ptr::null_mut(),
            home_search_brush: ptr::null_mut(),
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
            home_search_focused: false,
            home_search_programmatic: false,
            address_edited: false,
            is_maximized: false,
            is_fullscreen: false,
            saved_placement: None,
            hovered: None,
            tracking_mouse: false,
            reload_action: UiCommand::Reload(ReloadMode::Normal),
            native_home_search: String::new(),
            native_home_tile_count: 0,
            pinned_tiles: Vec::new(),
            ntp_prefs: crate::NewTabPrefs::default(),
            home_clock: RefCell::default(),
            home_editor_hwnd: ptr::null_mut(),
            home_editor_bounds: [0; 3],
            most_visited: Vec::new(),
            wallpaper: None,
            wallpaper_missing: false,
            undo_removed_shortcut_title: None,
            home_scroll_y: 0,
            home_drawer_scroll_y: 0,
            home_hovered: None,
            home_focus: None,
            home_overlay: crate::home_layout::HomeOverlayKind::None,
            shortcut_modal: home_view::ShortcutModalState::default(),
            home_tile_drag: None,
            home_scrim_dragging: false,
            home_toast: None,
            home_motion: home_view::HomeMotion::new(animations),
            native_home_show_bookmarks: false,
            native_home_show_downloads: false,
            native_home_show_history: false,
            native_home_show_import_passwords: false,
            downloads: Vec::new(),
            history: std::sync::Arc::new(Vec::new()),
            history_revision: 0,
            recently_closed: Vec::new(),
            history_state: crate::history_state::HistoryState::default(),
            history_rows_cache: RefCell::new(history_view::HistoryRowsCache::default()),
            history_toast_timer_armed: false,
            history_origin: Instant::now(),
            detected_browsers: Vec::new(),
            selected_browser_index: None,
            import_feedback: None,
            saved_passwords: Vec::new(),
            reveal_passwords: false,
            import_scroll_y: 0,
            import_hovered: None,
            history_scroll_y: 0,
            history_hovered: None,
            downloads_page: downloads_view::DownloadsPage::default(),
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
                -to_i32(scale_px_for_dpi(
                    theme::PAGE_METADATA_FONT_PX,
                    self.chrome_scale_dpi,
                ))
                .unwrap_or(13),
            );
        }
        if self.title_font.is_null() {
            self.title_font = create_segoe_font_with_weight(
                -to_i32(scale_px_for_dpi(
                    theme::PAGE_TITLE_FONT_PX,
                    self.chrome_scale_dpi,
                ))
                .unwrap_or(22),
                FW_SEMIBOLD,
            );
        }
        if self.semibold_font.is_null() {
            self.semibold_font = create_segoe_font_with_weight(
                -to_i32(scale_px_for_dpi(
                    theme::PAGE_ROW_FONT_PX,
                    self.chrome_scale_dpi,
                ))
                .unwrap_or(15),
                FW_SEMIBOLD,
            );
        }
        if self.omnibox_brush.is_null() {
            // SAFETY: Creating cached `#08080A` solid brush for `WM_CTLCOLOREDIT`.
            self.omnibox_brush = unsafe { CreateSolidBrush(color_from_u32(colors::OMNIBOX_FILL)) };
        }
        if self.home_search_brush.is_null() {
            // SAFETY: Creating cached `#121217` elevated surface brush for New Tab hero search.
            self.home_search_brush =
                unsafe { CreateSolidBrush(color_from_u32(colors::SURFACE_CARD)) };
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
        if !self.title_font.is_null() {
            // SAFETY: Owned HFONT created on this thread.
            unsafe { DeleteObject(self.title_font.cast()) };
            self.title_font = ptr::null_mut();
        }
        if !self.semibold_font.is_null() {
            // SAFETY: Owned HFONT created on this thread.
            unsafe { DeleteObject(self.semibold_font.cast()) };
            self.semibold_font = ptr::null_mut();
        }
        if !self.omnibox_brush.is_null() {
            // SAFETY: Owned HBRUSH created on this thread.
            unsafe { DeleteObject(self.omnibox_brush.cast()) };
            self.omnibox_brush = ptr::null_mut();
        }
        if !self.home_search_brush.is_null() {
            // SAFETY: Owned HBRUSH created on this thread.
            unsafe { DeleteObject(self.home_search_brush.cast()) };
            self.home_search_brush = ptr::null_mut();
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

    fn set_chrome_hover(
        &mut self,
        next: Option<ChromeHover>,
        can_blossom: bool,
        now: Instant,
    ) -> bool {
        let tab = hovered_tab_id(next);
        let changed = self.hovered != next;
        if changed {
            self.hovered = next;
            self.chrome_motion.set_hovered(next, now);
            self.tab_motion.set_hovered_tab(tab, now);
        }
        let blossom_changed = self
            .tab_motion
            .set_blossom_hover(tab.filter(|_| can_blossom));
        if blossom_changed {
            self.sync_tab_blossom(now);
        }
        changed || blossom_changed
    }

    fn sync_tab_blossom(&mut self, now: Instant) {
        if let (Some(layout), Some(model)) = (&self.last_layout, &self.last_model) {
            self.tab_motion.sync_blossom(layout, model, now);
        }
    }

    fn has_motion_frames(&self) -> bool {
        self.tab_motion.has_frames()
            || (!self.is_fullscreen && self.chrome_motion.has_frames())
            || self.native_swipe.has_frames()
            || self.home_motion.has_frames()
    }

    fn restart_tab_favicons(&mut self, now: Instant) {
        if self.window_visible
            && !self.is_fullscreen
            && let (Some(layout), Some(model)) = (&self.last_layout, &self.last_model)
        {
            self.tab_motion.favicons.sync(layout, &[], &model.tabs, now);
        }
    }

    fn set_window_visible(&mut self, hwnd: HWND, visible: bool) {
        if self.window_visible == visible {
            return;
        }
        self.window_visible = visible;
        if visible {
            self.restart_tab_favicons(Instant::now());
            repaint_chrome_strip(hwnd, self);
        } else {
            self.tab_motion.clear_frames();
            self.chrome_motion.clear_frames();
            self.home_motion.clear_frames();
            self.native_swipe.clear_frames();
        }
        self.sync_tab_timer(hwnd);
        home_clock::sync_timer(hwnd, self);
    }

    fn sync_tab_timer(&mut self, hwnd: HWND) {
        let active = self.window_visible && self.has_motion_frames();
        // SAFETY: This timer belongs to the current window and runs on the UI thread.
        unsafe {
            if active && !self.tab_timer_armed {
                self.tab_timer_armed =
                    SetTimer(hwnd, TAB_FRAME_TIMER, TAB_FRAME_INTERVAL_MS, None) != 0;
                if !self.tab_timer_armed {
                    self.tab_motion.clear_frames();
                    self.chrome_motion.clear_frames();
                    self.native_swipe.clear_frames();
                    self.home_motion.clear_frames();
                }
            } else if !active && self.tab_timer_armed {
                KillTimer(hwnd, TAB_FRAME_TIMER);
                self.tab_timer_armed = false;
            }
        }
    }

    fn paint_strip_to_dib(&mut self, model: &ChromeViewModel, layout: &TabStripLayout) {
        self.ensure_fonts_and_brushes();
        let geom = ChromeGeometry::compute(self.chrome_width(), model.show_bookmarks_bar);
        self.bookmark_chips = if model.show_bookmarks_bar {
            geom.bookmark_chips(model.bookmarks_bar_tiles())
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
        let now = Instant::now();
        let tabs = self.tab_motion.frame(layout, now);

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
            &self.chrome_motion,
            now,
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
    let tab_font = if small_font.is_null() {
        ui_font
    } else {
        small_font
    };
    let old_font = if tab_font.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: Selecting cached `small_font` (or `ui_font` fallback) into `dc`.
        unsafe { SelectObject(dc, tab_font.cast()) }
    };

    paint_tab_labels(dc, model, tabs, scale, draw);

    if draw_omnibox_fallback {
        if !ui_font.is_null() {
            // SAFETY: Selecting cached `ui_font` into `dc` for omnibox fallback text.
            unsafe { SelectObject(dc, ui_font.cast()) };
        }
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

    if model.show_bookmarks_bar {
        if !small_font.is_null() {
            // SAFETY: Selecting cached `small_font` into `dc`.
            unsafe { SelectObject(dc, small_font.cast()) };
        }
        for chip in chips {
            if let Some(tile) = model.bookmarks_bar_tiles().get(chip.tile_index) {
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
            let x2 = visual.x + to_i32(visual.width_px).unwrap_or(0);
            let has_audio = slot.audio_state != AudioState::Silent && visual.width_px >= 64;
            let text_left = visual.x + if has_audio { 48 } else { 32 };
            let text_right = (x2 - 32).max(text_left);
            let fg = color_from_u32(lerp_rgb(
                colors::TEXT_SECONDARY,
                colors::TEXT_PRIMARY,
                visual.active_t,
            ));
            draw(
                dc,
                &tab.title,
                text_left,
                1 + visual.y_offset,
                text_right,
                37 + visual.y_offset,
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

        let state = Rc::new(RefCell::new(SharedWindowState {
            window_visible: visible,
            ..SharedWindowState::new(width_px, height_px, scale_dpi)
        }));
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

    /// Triggers a brief indigo directional pulse on the Back or Forward toolbar button.
    pub fn trigger_nav_pulse(&self, forward: bool) {
        self.guard.assert_same_thread();
        let mut state = self.state.borrow_mut();
        state
            .chrome_motion
            .trigger_nav_pulse(forward, Instant::now());
        state.sync_tab_timer(self.hwnd);
        repaint_chrome_strip(self.hwnd, &state);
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
        if !ctrl && !alt && handle_downloads_key(self.hwnd, &self.state, vk, shift) {
            return None;
        }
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
        let (downloads_edit, show_downloads, downloads_bounds, downloads_top) = {
            let state = self.state.borrow();
            (
                state.downloads_search_hwnd,
                showing_native_home && state.native_home_show_downloads,
                state.downloads_page.search_bounds(state.client_width_px),
                to_i32(downloads_view::body_top(&state)).unwrap_or(0),
            )
        };
        if !downloads_edit.is_null() {
            // SAFETY: The editor belongs to this UI thread and no state borrow is held.
            unsafe {
                if show_downloads {
                    MoveWindow(
                        downloads_edit,
                        downloads_bounds.left,
                        downloads_bounds.top + downloads_top,
                        (downloads_bounds.right - downloads_bounds.left).max(1),
                        (downloads_bounds.bottom - downloads_bounds.top).max(1),
                        1,
                    );
                    ShowWindow(downloads_edit, SW_SHOW);
                } else {
                    ShowWindow(downloads_edit, SW_HIDE);
                }
            }
        }
        let (history_hwnd, show_history, is_fullscreen, logical_w, dpi, has_query) = {
            let state = self.state.borrow();
            (
                state.history_search_hwnd,
                showing_native_home
                    && state.native_home_show_history
                    && state.history_state.dialog.is_none(),
                state.is_fullscreen,
                state.chrome_width(),
                state.chrome_scale_dpi,
                !state.history_state.query.is_empty(),
            )
        };
        if !history_hwnd.is_null() {
            if show_history && !is_fullscreen {
                let top_logical = if show_bookmarks_bar {
                    CHROME_WITH_BOOKMARKS_HEIGHT_PX
                } else {
                    CHROME_STRIP_HEIGHT_PX
                };
                let (_, edit_rect, _) =
                    crate::history_layout::history_search_bounds(logical_w, top_logical, has_query);
                let ex1 = scale_px_for_dpi(edit_rect.x1, dpi);
                let ey1 = scale_px_for_dpi(edit_rect.y1, dpi);
                let ex2 = scale_px_for_dpi(edit_rect.x2, dpi);
                let ey2 = scale_px_for_dpi(edit_rect.y2, dpi);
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
        home_input::sync_home_edits(&self.state);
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

        // Keep downloads in their own cache so byte updates can bypass the chrome repaint.
        let mut cached_model = model.clone();
        let downloads = std::mem::take(&mut cached_model.native_home.downloads);
        let downloads_dpi = self.window_dpi();
        {
            let mut state = self.state.borrow_mut();
            if !needs_dib_rebuild
                && model.showing_native_home
                && model.native_home.show_downloads_view
                && state.downloads_page.at_dpi(downloads_dpi)
                && state.last_model.as_ref() == Some(&cached_model)
                && state.downloads != downloads
                && downloads_view::same_layout(&state.downloads, &downloads)
                && let Some(layout) = state.last_layout.clone()
            {
                downloads_view::update_progress(self.hwnd, &mut state, downloads);
                return Ok(layout);
            }
        }

        let layout = VirtualizedTabStrip::compute_layout_with_reserve(
            self.state.borrow().chrome_width(),
            RIGHT_CONTROLS_WIDTH_PX,
            model.scroll_offset_px,
            &model.tabs,
            &model.groups,
        );

        let active_tab = model.tabs.iter().find(|t| t.is_active).map(|t| t.id);
        let is_private = model
            .tabs
            .iter()
            .find(|t| t.is_active)
            .is_some_and(|t| t.title.starts_with("Private · "));
        let (events, search_to_clear) = {
            let mut state = self.state.borrow_mut();
            let mut search_to_clear = ptr::null_mut();
            let now = Instant::now();
            let draw_tab_icons = state.window_visible && !state.is_fullscreen;
            let SharedWindowState {
                last_layout,
                last_model,
                tab_motion,
                chrome_motion,
                ..
            } = &mut *state;
            if let Some(previous) = last_layout {
                let opened = active_tab.filter(|id| {
                    last_model.as_ref().is_some_and(|old| {
                        old.tabs.len() < model.tabs.len()
                            && !old.tabs.iter().any(|tab| tab.id == *id)
                    })
                });
                tab_motion.sync_layout(previous, &layout, opened, now);
            }
            if draw_tab_icons {
                let previous = last_model
                    .as_ref()
                    .map_or(&[][..], |old| old.tabs.as_slice());
                tab_motion
                    .favicons
                    .sync(&layout, previous, &model.tabs, now);
            }
            chrome_motion.sync_model_state(
                model.current_url_bookmarked,
                model.is_loading,
                is_private,
                now,
            );
            state.last_layout = Some(layout.clone());
            state.last_model = Some(cached_model);
            state.sync_tab_blossom(now);
            state.sync_tab_timer(self.hwnd);
            let was_plain_home = home_view::is_plain_new_tab(&state);
            let prev_tab = state.active_tab;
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
            state.native_home_tile_count = model.native_home.pinned_tiles.len();
            state
                .pinned_tiles
                .clone_from(&model.native_home.pinned_tiles);
            state.ntp_prefs = model.native_home.ntp_prefs.clone();
            state
                .most_visited
                .clone_from(&model.native_home.most_visited);
            state.wallpaper.clone_from(&model.native_home.wallpaper);
            state.wallpaper_missing = model.native_home.wallpaper_missing;
            state
                .undo_removed_shortcut_title
                .clone_from(&model.native_home.undo_removed_shortcut_title);
            state.native_home_show_bookmarks = model.native_home.show_bookmarks_view;
            let was_downloads = state.native_home_show_downloads;
            state.native_home_show_downloads = model.native_home.show_downloads_view;
            state.native_home_show_history = model.native_home.show_history_view;
            state.native_home_show_import_passwords = model.native_home.show_import_passwords_view;
            let now_plain_home = home_view::is_plain_new_tab(&state);
            if prev_tab != active_tab && !state.home_editor_hwnd.is_null() {
                state.home_overlay = crate::home_layout::HomeOverlayKind::None;
            }
            if now_plain_home {
                if state.home_search_hwnd.is_null() {
                    state
                        .native_home_search
                        .clone_from(&model.native_home.search_query);
                } else if !was_plain_home || prev_tab != active_tab {
                    state.native_home_search.clear();
                    search_to_clear = state.home_search_hwnd;
                }
                let chrome_top = if state.is_fullscreen {
                    0
                } else {
                    model.chrome_height_px()
                };
                let max_scroll = home_view::home_max_scroll(&state, chrome_top);
                state.home_scroll_y = state.home_scroll_y.min(max_scroll);
                let max_drawer_scroll = home_view::drawer_max_scroll(&state, chrome_top);
                state.home_drawer_scroll_y = state.home_drawer_scroll_y.min(max_drawer_scroll);
            } else {
                state
                    .native_home_search
                    .clone_from(&model.native_home.search_query);
                if was_plain_home {
                    state.home_scroll_y = 0;
                    state.home_drawer_scroll_y = 0;
                    state.home_hovered = None;
                    state.home_motion.set_hovered(None, Instant::now());
                    state.home_focus = None;
                    state.home_overlay = crate::home_layout::HomeOverlayKind::None;
                    state.home_tile_drag = None;
                    state.home_scrim_dragging = false;
                }
            }
            if state.native_home_show_downloads {
                let body_height = state
                    .client_height_px
                    .saturating_sub(downloads_view::body_top(&state));
                let SharedWindowState { downloads_page, .. } = &mut *state;
                downloads_page.set_dpi(downloads_dpi);
                downloads_page
                    .feedback
                    .clone_from(&model.native_home.downloads_feedback);
                if !was_downloads || !downloads_view::same_layout(&state.downloads, &downloads) {
                    state.downloads_page.rebuild(&downloads);
                }
                state.downloads_page.clamp_scroll(body_height);
            } else if was_downloads {
                let scroll_grab = state.downloads_page.scroll_grab;
                state.downloads_page.release_layout();
                state.downloads_page.scroll_grab = scroll_grab;
                // SAFETY: The timer belongs to the live parent HWND.
                unsafe {
                    KillTimer(self.hwnd, downloads_view::PROGRESS_TIMER);
                    KillTimer(self.hwnd, downloads_view::FEEDBACK_TIMER);
                    KillTimer(self.hwnd, downloads_view::SCROLL_TIMER);
                };
            }
            state.downloads = downloads;
            downloads_view::sync_timer(self.hwnd, &mut state);
            let history_changed =
                !std::sync::Arc::ptr_eq(&state.history, &model.native_home.history)
                    || (model.native_home.history_revision != 0
                        && state.history_revision != model.native_home.history_revision);
            if history_changed {
                state.history = std::sync::Arc::clone(&model.native_home.history);
                state.history_revision = if model.native_home.history_revision != 0 {
                    model.native_home.history_revision
                } else {
                    state.history_revision.wrapping_add(1)
                };
                let items = std::sync::Arc::clone(&state.history);
                state.history_state.sync_with_items(&items);
            }
            state
                .recently_closed
                .clone_from(&model.native_home.recently_closed);
            if model.native_home.show_history_view
                && state.history_state.query != model.native_home.search_query
                && !state.history_search_focused
            {
                state
                    .history_state
                    .query
                    .clone_from(&model.native_home.search_query);
                state.history_state.revision = state.history_state.revision.wrapping_add(1);
            }
            history_view::sync_toast_timer(self.hwnd, &mut state);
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
            if model.native_home.show_history_view {
                let chrome_top = if state.is_fullscreen {
                    0
                } else {
                    model.chrome_height_px()
                };
                let max_scroll = history_view::history_max_scroll(&state, chrome_top);
                state.history_scroll_y = state.history_scroll_y.min(max_scroll);
            } else {
                state.history_scroll_y = 0;
                state.history_hovered = None;
            }
            state.focus.configure(
                model.show_bookmarks_bar,
                active_tab.is_some() && !model.showing_native_home,
            );
            home_clock::sync_timer(self.hwnd, &mut state);
            state.paint_strip_to_dib(model, &layout);
            (state.sync_accessibility(), search_to_clear)
        };
        home_input::clear_home_search(&self.state, search_to_clear);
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
                home_clock::sync_timer(self.hwnd, &mut state);
                state.set_chrome_hover(None, false, Instant::now());
                state.tab_motion.favicons.clear();
                state.sync_tab_timer(self.hwnd);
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
                home_clock::sync_timer(self.hwnd, &mut state);
                state.restart_tab_favicons(Instant::now());
                state.sync_tab_timer(self.hwnd);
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
            state.chrome_motion.clear_frames();
            state.native_swipe.clear_frames();
            if state.swipe_idle_armed {
                // SAFETY: `self.hwnd` is still valid during Drop before `DestroyWindow`.
                unsafe {
                    KillTimer(self.hwnd, SWIPE_IDLE_TIMER);
                }
                state.swipe_idle_armed = false;
            }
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
    create_segoe_font_with_weight(height, FW_NORMAL)
}

fn create_segoe_font_with_weight(height: i32, weight: u32) -> HFONT {
    create_segoe_font_variant(height, weight, false)
}

fn create_segoe_font_variant(height: i32, weight: u32, strikeout: bool) -> HFONT {
    let face = to_wide_null("Segoe UI");
    // SAFETY: `CreateFontW` creates a standard ClearType GDI font owned by caller.
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            i32::try_from(weight).unwrap_or(400),
            0,
            0,
            u32::from(strikeout),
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
        if geom.downloads_btn.contains(x, y) {
            return Some(ChromeHover::DownloadsButton);
        }
        if geom.menu_btn.contains(x, y) {
            return Some(ChromeHover::MenuButton);
        }
        return None;
    }

    if state.show_bookmarks_bar && y < geom.total_height_px {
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

fn repaint_chrome_strip(hwnd: HWND, state: &SharedWindowState) {
    state.repaint_from_cached();
    let rect = RECT {
        left: 0,
        top: 0,
        right: to_i32(state.strip_width_px).unwrap_or(0),
        bottom: to_i32(state.chrome_height()).unwrap_or(0),
    };
    // SAFETY: Invalidate only the top chrome strip band on the owning HWND.
    unsafe { InvalidateRect(hwnd, &raw const rect, 0) };
}

fn hovered_tab_id(hover: Option<ChromeHover>) -> Option<TabId> {
    match hover {
        Some(ChromeHover::Tab(id) | ChromeHover::MuteTab(id) | ChromeHover::CloseTab(id)) => {
            Some(id)
        }
        _ => None,
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn is_touch_mouse_message() -> bool {
    // Win32 synthesizes mouse messages for touch input. Bit 7 of the tablet signature marks touch.
    // SAFETY: Reads the current mouse message metadata on the window thread.
    let extra = unsafe { GetMessageExtraInfo() } as u32;
    extra & 0xFFFF_FF80 == 0xFF51_5780
}

fn press_chrome_control(hwnd: HWND, state_cell: &RefCell<SharedWindowState>, x: i32, y: i32) {
    let (Ok(ux), Ok(uy)) = (u32::try_from(x), u32::try_from(y)) else {
        return;
    };
    let mut state = state_cell.borrow_mut();
    if let Some(hit) = hit_test_chrome(&state, ux, uy) {
        let now = Instant::now();
        state.chrome_motion.press(hit, now);
        state.sync_tab_timer(hwnd);
        repaint_chrome_strip(hwnd, &state);
    }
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
    let now = Instant::now();
    let clicked = last_layout
        .as_ref()
        .and_then(|layout| tab_motion.finish_drag(layout, now));
    let hover = release
        .and_then(|(x, y)| Some((u32::try_from(x).ok()?, u32::try_from(y).ok()?)))
        .and_then(|(x, y)| hit_test_chrome(&state, x, y));
    if let Some(id) = clicked
        && hover == Some(ChromeHover::Tab(id))
    {
        state.commands.push_back(UiCommand::SelectTab(id));
    }
    state.set_chrome_hover(hover, !is_touch_mouse_message(), now);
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
    ClearHomeSearch(HWND),
    SubmitHomeSearch(HWND),
    EditHomeClock,
    EditHomeBackground,
    SyncHomeEdits,
    SpeedDialMenu(usize, u32, u32),
    OpenShortcutModal(Option<usize>),
    SubmitShortcutModal,
    CloseHomeOverlay,
    BlurToParent,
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
            state.chrome_motion.trigger_nav_pulse(false, Instant::now());
            state.commands.push_back(UiCommand::GoBack);
        }
    } else if geom.forward_btn.contains(x, y) {
        if state.last_model.as_ref().is_none_or(|m| m.can_go_forward) {
            state.chrome_motion.trigger_nav_pulse(true, Instant::now());
            state.commands.push_back(UiCommand::GoForward);
        }
    } else if geom.reload_btn.contains(x, y) {
        let cmd = state.reload_action.clone();
        if !matches!(cmd, UiCommand::Stop) {
            state.chrome_motion.trigger_reload_spin(Instant::now());
        }
        state.commands.push_back(cmd);
    } else if geom.bookmark_star_btn.contains(x, y) {
        state.commands.push_back(UiCommand::ToggleBookmark);
    } else if geom.omnibox_rect.contains(x, y) {
        if state.omnibox_hwnd.is_null() {
            state.commands.push_back(UiCommand::FocusAddressBar);
        } else {
            return ClickAction::FocusEdit(state.omnibox_hwnd);
        }
    } else if geom.downloads_btn.contains(x, y) {
        return ClickAction::DownloadsMenu(geom.downloads_btn.x2, geom.downloads_btn.y2);
    } else if geom.menu_btn.contains(x, y) {
        return ClickAction::MainMenu(geom.menu_btn.x2, geom.menu_btn.y2);
    }
    ClickAction::None
}

fn bookmark_url_at(state: &SharedWindowState, x: u32, y: u32) -> Option<&str> {
    if !state.show_bookmarks_bar || state.is_fullscreen {
        return None;
    }
    let chip = state
        .bookmark_chips
        .iter()
        .find(|c| c.rect.contains(x, y))?;
    let tile = state
        .last_model
        .as_ref()?
        .bookmarks_bar_tiles()
        .get(chip.tile_index)?;
    Some(&tile.url)
}

fn show_bookmark_context_menu(
    hwnd: HWND,
    state: &RefCell<SharedWindowState>,
    x: u32,
    y: u32,
    anchor: POINT,
) -> bool {
    let url = {
        let state = state.borrow();
        let x = chrome_logical_px(x, state.chrome_scale_dpi);
        let y = chrome_logical_px(y, state.chrome_scale_dpi);
        bookmark_url_at(&state, x, y).map(str::to_owned)
    };
    let Some(url) = url else {
        return false;
    };
    let actions = [
        (
            "Remove bookmark",
            UiCommand::RemoveBookmark(url.clone()),
            true,
        ),
        (
            "Open in another tab",
            UiCommand::OpenUrlInNewTab {
                url: url.clone(),
                background: false,
            },
            true,
        ),
        (
            "Open in another window",
            UiCommand::NewWindowWithUrls(vec![url]),
            true,
        ),
    ];
    if let Some(command) = main_menu::track_actions(hwnd, anchor, actions) {
        state.borrow_mut().commands.push_back(command);
    }
    true
}

#[allow(clippy::too_many_lines)]
fn queue_click(hwnd: HWND, state_cell: &RefCell<SharedWindowState>, x: u32, y: u32) {
    if handle_downloads_click(hwnd, state_cell, x, y, false) {
        return;
    }
    let action = {
        let mut state = state_cell.borrow_mut();
        state.downloads_page.clear_focus();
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
            if let Some(url) = bookmark_url_at(&state, x, y).map(str::to_owned) {
                state.commands.push_back(UiCommand::Navigate(url));
            }
            ClickAction::None
        } else if state.showing_native_home && state.native_home_show_history {
            // SAFETY: Reading keyboard modifier state on the UI thread.
            let (ctrl, shift) = unsafe {
                (
                    GetKeyState(i32::from(VK_CONTROL)) < 0,
                    GetKeyState(i32::from(VK_SHIFT)) < 0,
                )
            };
            let act = history_view::handle_history_page_click(
                hwnd,
                &mut state,
                x,
                y,
                geom.total_height_px,
                ctrl,
                shift,
            );
            let edit = state.history_search_hwnd;
            let show_edit = state.showing_native_home
                && state.native_home_show_history
                && !state.is_fullscreen
                && state.history_state.dialog.is_none();
            drop(state);
            if !edit.is_null() {
                // SAFETY: `edit` is the owned history search child HWND on this UI thread.
                unsafe {
                    ShowWindow(edit, if show_edit { SW_SHOW } else { SW_HIDE });
                }
            }
            // SAFETY: `hwnd` is live on this thread; repaint immediately for local UI state changes.
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            act
        } else if state.showing_native_home && state.native_home_show_import_passwords {
            import_passwords_view::handle_import_page_click(&mut state, x, y, geom.total_height_px);
            ClickAction::None
        } else if home_view::is_plain_new_tab(&state) {
            // SAFETY: Reading Ctrl modifier state on the UI thread.
            let ctrl = unsafe { GetKeyState(i32::from(VK_CONTROL)) < 0 };
            home_input::handle_home_page_click(hwnd, &mut state, x, y, geom.total_height_px, ctrl)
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
            if !edit.is_null() {
                // SAFETY: `edit` is an owned child EDIT HWND on this window.
                unsafe {
                    if GetFocus() != edit {
                        SetFocus(edit);
                        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                            edit, 0x00B1, 0, -1,
                        );
                    }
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
        ClickAction::SubmitHomeSearch(edit) => {
            if !edit.is_null() {
                use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;
                use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

                // SAFETY: The owned EDIT handles Enter for both text and suggestions.
                unsafe { SendMessageW(edit, WM_KEYDOWN, usize::from(VK_RETURN), 0) };
            }
        }
        ClickAction::ClearHomeSearch(edit) => {
            home_input::clear_home_search(state_cell, edit);
            home_input::sync_home_edits(state_cell);
            if !edit.is_null() {
                // SAFETY: `edit` is the owned Home search control on this thread.
                unsafe { SetFocus(edit) };
            }
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
        }
        ClickAction::SyncHomeEdits => {
            home_input::sync_home_edits(state_cell);
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
        }
        ClickAction::EditHomeClock => home_input::edit_clock(hwnd, state_cell),
        ClickAction::EditHomeBackground => home_input::edit_background(hwnd, state_cell),
        ClickAction::SpeedDialMenu(idx, lx, ly) => {
            home_input::show_speed_dial_menu(hwnd, state_cell, idx, lx, ly);
        }
        ClickAction::OpenShortcutModal(editing_index) => {
            home_input::open_shortcut_modal(hwnd, state_cell, editing_index);
        }
        ClickAction::SubmitShortcutModal => {
            home_input::submit_shortcut_modal(hwnd, state_cell);
        }
        ClickAction::CloseHomeOverlay => {
            home_input::close_overlay(hwnd, state_cell);
        }
        ClickAction::BlurToParent => unsafe {
            SetFocus(hwnd);
            InvalidateRect(hwnd, ptr::null(), 0);
        },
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
    // SAFETY: The live parent window owns this client point.
    unsafe { ClientToScreen(hwnd, &raw mut pt) };
    if let Some(ui_cmd) = main_menu::track_tab_list(hwnd, pt, &tabs) {
        state_cell.borrow_mut().commands.push_back(ui_cmd);
    }
}

#[allow(clippy::cast_precision_loss)]
fn format_download_subtitle(item: &crate::DownloadViewItem) -> String {
    let size_part = match item.total_bytes {
        Some(total) if !item.can_open() && total > 0 => format!(
            "{} / {}",
            downloads_view::format_bytes(item.bytes_received),
            downloads_view::format_bytes(total)
        ),
        _ if item.bytes_received > 0 => downloads_view::format_bytes(item.bytes_received),
        _ => String::new(),
    };
    let label = item.status.label();
    if size_part.is_empty() {
        label.to_owned()
    } else {
        format!("{label} · {size_part}")
    }
}

fn show_downloads_menu(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    anchor_x: u32,
    anchor_y: u32,
) {
    let items: Vec<(String, String, bool)> = {
        let state = state_cell.borrow();
        state
            .downloads
            .iter()
            .take(10)
            .map(|item| {
                let subtitle = format_download_subtitle(item);
                let label = format!("{}  ({subtitle})", item.filename);
                let enabled = item.can_open();
                (label, item.target_path.clone(), enabled)
            })
            .collect()
    };

    let mut pt = POINT {
        x: to_i32(anchor_x).unwrap_or(0),
        y: to_i32(anchor_y).unwrap_or(0),
    };
    // SAFETY: The live parent window owns this client point.
    unsafe { ClientToScreen(hwnd, &raw mut pt) };
    if let Some(ui_cmd) = main_menu::track_downloads(hwnd, pt, &items) {
        state_cell.borrow_mut().commands.push_back(ui_cmd);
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

fn update_native_surface_hover(
    state: &mut SharedWindowState,
    x: u32,
    y: u32,
    pointer_hover: bool,
) -> bool {
    let lx = chrome_logical_px(x, state.chrome_scale_dpi);
    let ly = chrome_logical_px(y, state.chrome_scale_dpi);
    let chrome_top =
        ChromeGeometry::compute(state.chrome_width(), state.show_bookmarks_bar).total_height_px;

    let next_import_hover = if state.showing_native_home
        && state.native_home_show_import_passwords
        && !state.is_fullscreen
    {
        import_passwords_view::hit_test_import_page(state, lx, ly, chrome_top)
    } else {
        None
    };
    let import_changed = next_import_hover != state.import_hovered;
    if import_changed {
        state.import_hovered = next_import_hover;
    }

    let next_history_hover =
        if state.showing_native_home && state.native_home_show_history && !state.is_fullscreen {
            history_view::hit_test_history_page(state, lx, ly, chrome_top)
        } else {
            None
        };
    let history_changed = next_history_hover != state.history_hovered;
    if history_changed {
        state.history_hovered = next_history_hover;
    }

    let next_list_hover = if state.showing_native_home && state.native_home_show_downloads {
        y.checked_sub(downloads_view::body_top(state))
            .and_then(|body_y| state.downloads_page.hit(x, body_y, state.client_width_px))
    } else {
        None
    };
    let list_changed = next_list_hover != state.downloads_page.hovered;
    if list_changed {
        state.downloads_page.hovered = next_list_hover;
    }

    let next_home_hover = if home_view::is_plain_new_tab(state) && !state.is_fullscreen {
        home_view::hit_test_home_page(state, lx, ly, chrome_top)
            .filter(|hit| pointer_hover || *hit != crate::home_layout::HomePageHit::SubmitSearch)
    } else {
        None
    };
    let home_changed = next_home_hover != state.home_hovered;
    if home_changed {
        state.home_hovered = next_home_hover;
        state
            .home_motion
            .set_hovered(next_home_hover, Instant::now());
    }

    import_changed || history_changed || list_changed || home_changed
}

fn points_at_action(state: &SharedWindowState, x: u32, y: u32) -> bool {
    use crate::{history_layout::HistoryPageHit, home_layout::HomePageHit};

    if let Some(hit) = hit_test_chrome(state, x, y) {
        return match hit {
            ChromeHover::BackButton => state.last_model.as_ref().is_none_or(|m| m.can_go_back),
            ChromeHover::ForwardButton => {
                state.last_model.as_ref().is_none_or(|m| m.can_go_forward)
            }
            _ => true,
        };
    }
    if !state.showing_native_home || y >= state.client_height_px {
        return false;
    }
    if state.native_home_show_downloads {
        let top = downloads_view::body_top(state);
        return y.checked_sub(top).is_some_and(|body_y| {
            state.downloads_page.points_at_action(
                x,
                body_y,
                state.client_width_px,
                state.client_height_px - top,
                &state.downloads,
            )
        });
    }
    if state.is_fullscreen {
        return false;
    }
    let x = chrome_logical_px(x, state.chrome_scale_dpi);
    let y = chrome_logical_px(y, state.chrome_scale_dpi);
    let top = state.strip_height_px;
    if y < top {
        return false;
    }
    if state.native_home_show_history {
        return history_view::hit_test_history_page(state, x, y, top).is_some_and(|hit| {
            !matches!(
                hit,
                HistoryPageHit::SearchBox
                    | HistoryPageHit::Inert
                    | HistoryPageHit::DialogBackdrop
                    | HistoryPageHit::MenuBackdrop
            )
        });
    }
    if state.native_home_show_import_passwords {
        return import_passwords_view::hit_test_import_page(state, x, y, top).is_some();
    }
    home_view::is_plain_new_tab(state)
        && home_view::hit_test_home_page(state, x, y, top).is_some_and(|hit| {
            !matches!(
                hit,
                HomePageHit::SearchBox
                    | HomePageHit::ModalNameField
                    | HomePageHit::ModalUrlField
                    | HomePageHit::ModalBackdrop
                    | HomePageHit::ModalBody
                    | HomePageHit::DrawerBackdrop
                    | HomePageHit::DrawerBody
            )
        })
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
                if state.set_chrome_hover(None, false, Instant::now()) {
                    state.sync_tab_timer(hwnd);
                }
                repaint_tab_row(hwnd, &state);
            }
            return;
        }
    }
    let x = u32::try_from(lparam & 0xFFFF).unwrap_or(0);
    let y = u32::try_from((lparam >> 16) & 0xFFFF).unwrap_or(0);
    let (needs_repaint, need_track) = {
        let mut state = state_cell.borrow_mut();
        let now = Instant::now();
        let next_hover = hit_test_chrome(&state, x, y);
        let pointer_hover = !is_touch_mouse_message();
        let chrome_changed = state.set_chrome_hover(next_hover, pointer_hover, now);
        if chrome_changed {
            state.sync_tab_timer(hwnd);
            state.repaint_from_cached();
        }
        let surface_changed = update_native_surface_hover(&mut state, x, y, pointer_hover);
        if surface_changed {
            state.sync_tab_timer(hwnd);
        }
        let track = !state.tracking_mouse;
        if track {
            state.tracking_mouse = true;
        }
        (chrome_changed || surface_changed, track)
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
            if !state.is_fullscreen
                && !state.strip_dc.is_null()
                && ps.rcPaint.top < to_i32(state.chrome_height()).unwrap_or(0)
            {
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
                if state.native_home_show_downloads {
                    let top = to_i32(downloads_view::body_top(&state)).unwrap_or(0);
                    downloads_view::paint(hdc, hwnd, &state, top, &ps.rcPaint);
                    paint_native_swipe_pill(
                        hdc,
                        &state,
                        top,
                        to_i32(state.client_width_px).unwrap_or(0),
                        to_i32(state.client_height_px).unwrap_or(0),
                    );
                } else {
                    paint_native_home_cpu(hdc, &state);
                }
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
    if handle_downloads_command_key(hwnd, state_cell, vk, ctrl, shift, alt) {
        return true;
    }
    if !ctrl && !alt && handle_downloads_key(hwnd, state_cell, vk, shift) {
        return true;
    }
    if home_input::handle_home_keydown(hwnd, state_cell, vk, ctrl, shift, alt) {
        return true;
    }
    let mut state = state_cell.borrow_mut();
    if state.showing_native_home && state.native_home_show_history && !state.is_fullscreen {
        let chrome_top =
            ChromeGeometry::compute(state.chrome_width(), state.show_bookmarks_bar).total_height_px;
        if let Some(action) =
            history_view::handle_history_keydown(hwnd, &mut state, vk, ctrl, alt, chrome_top)
        {
            let edit = state.history_search_hwnd;
            let show_edit = state.history_state.dialog.is_none();
            drop(state);
            if !edit.is_null() {
                // SAFETY: `edit` is the owned history search child HWND on this UI thread.
                unsafe {
                    ShowWindow(edit, if show_edit { SW_SHOW } else { SW_HIDE });
                }
            }
            match action {
                ClickAction::FocusEdit(target) => unsafe {
                    if !target.is_null() {
                        SetFocus(target);
                        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                            target, 0x00B1, 0, -1,
                        );
                    }
                },
                ClickAction::ClearHistorySearch(target) => unsafe {
                    if !target.is_null() {
                        SetWindowTextW(target, to_wide_null("").as_ptr());
                    }
                },
                _ => {}
            }
            // SAFETY: `hwnd` is live on this thread.
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            return true;
        }
    }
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
        match cmd {
            UiCommand::GoBack => {
                state.chrome_motion.trigger_nav_pulse(false, Instant::now());
                state.sync_tab_timer(hwnd);
            }
            UiCommand::GoForward => {
                state.chrome_motion.trigger_nav_pulse(true, Instant::now());
                state.sync_tab_timer(hwnd);
            }
            _ => {}
        }
        state.commands.push_back(cmd);
        return true;
    }
    false
}

fn handle_downloads_click(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    x: u32,
    y: u32,
    context_menu: bool,
) -> bool {
    use downloads_view::PageAction;
    let (action, item, clear_rows, edit) = {
        let mut state = state_cell.borrow_mut();
        let top = downloads_view::body_top(&state);
        if !state.showing_native_home
            || !state.native_home_show_downloads
            || y < top
            || y >= state.client_height_px
        {
            return false;
        }
        let width = state.client_width_px;
        let height = state.client_height_px - top;
        let edit = state.downloads_search_hwnd;
        let SharedWindowState {
            downloads,
            downloads_page,
            ..
        } = &mut *state;
        let action = if context_menu {
            let Some(index) = downloads_page.hit(x, y - top, width) else {
                return true;
            };
            PageAction::RowMenu(index)
        } else {
            downloads_page.click(x, y - top, width, height, downloads)
        };
        let item = if let PageAction::RowMenu(index) = action {
            downloads.get(index).cloned()
        } else {
            None
        };
        let clear_rows = matches!(action, PageAction::ClearMenu).then(|| downloads.clone());
        (action, item, clear_rows, edit)
    };
    let mut point = POINT {
        x: to_i32(x).unwrap_or(0),
        y: to_i32(y).unwrap_or(0),
    };
    // SAFETY: The edits and point are owned by this thread. No RefCell borrow spans a modal call.
    unsafe {
        SetFocus(if matches!(action, PageAction::Search) && !edit.is_null() {
            edit
        } else {
            hwnd
        });
        ClientToScreen(hwnd, &raw mut point);
    }
    let command = match action {
        PageAction::Command(command) => Some(command),
        PageAction::RowMenu(_) => {
            item.and_then(|item| downloads_view::row_menu(hwnd, point, &item))
        }
        PageAction::ClearMenu => {
            clear_rows.and_then(|rows| downloads_view::clear_menu(hwnd, point, &rows))
        }
        PageAction::Search | PageAction::None => None,
    };
    if let Some(command) = command {
        state_cell.borrow_mut().commands.push_back(command);
    }
    // SAFETY: The parent is live on this thread.
    unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
    true
}

fn handle_downloads_context_key(hwnd: HWND, state_cell: &RefCell<SharedWindowState>) -> bool {
    let (item, mut point) = {
        let state = state_cell.borrow();
        if !state.showing_native_home || !state.native_home_show_downloads {
            return false;
        }
        let Some(id) = state.downloads_page.focused() else {
            return false;
        };
        (
            state.downloads.iter().find(|row| row.id == id).cloned(),
            POINT {
                x: to_i32(state.client_width_px / 2).unwrap_or(0),
                y: to_i32(downloads_view::body_top(&state)).unwrap_or(0) + 184,
            },
        )
    };
    // SAFETY: The client point belongs to the live parent HWND.
    unsafe { ClientToScreen(hwnd, &raw mut point) };
    if let Some(command) = item.and_then(|row| downloads_view::row_menu(hwnd, point, &row)) {
        state_cell.borrow_mut().commands.push_back(command);
    }
    true
}

fn handle_downloads_command_key(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    vk: u16,
    ctrl: bool,
    shift: bool,
    alt: bool,
) -> bool {
    use crate::DownloadAction as Action;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DELETE, VK_RETURN};
    if alt {
        return false;
    }
    let mut state = state_cell.borrow_mut();
    if !state.showing_native_home || !state.native_home_show_downloads {
        return false;
    }
    let edit = state.downloads_search_hwnd;
    // SAFETY: GetFocus only reads the current UI thread's focus.
    let focused = unsafe { GetFocus() };
    match (vk, ctrl, shift) {
        (0x46, true, false) if !edit.is_null() => {
            drop(state);
            // SAFETY: The native Downloads search edit is a live child owned by this thread.
            unsafe { SetFocus(edit) };
        }
        (VK_ESCAPE, false, _) if (focused == edit || focused == hwnd) && !edit.is_null() => {
            drop(state);
            // SAFETY: Setting EDIT text may synchronously dispatch EN_CHANGE, after the borrow.
            unsafe { SetWindowTextW(edit, to_wide_null("").as_ptr()) };
        }
        (VK_F5, false, _) => state.commands.push_back(UiCommand::RefreshDownloads),
        (0x5A, true, false) if focused == hwnd => {
            state.commands.push_back(UiCommand::UndoDownloads);
        }
        (VK_RETURN, false, _) | (VK_DELETE, false, false) | (0x4F, true, false)
            if focused == hwnd =>
        {
            let Some(id) = state.downloads_page.focused() else {
                return false;
            };
            let action = match (vk, shift) {
                (VK_RETURN, false) => Action::Open,
                (VK_DELETE, _) => Action::Remove,
                _ => Action::Reveal,
            };
            if state
                .downloads
                .iter()
                .find(|row| row.id == id)
                .is_some_and(|row| {
                    if action == Action::Remove {
                        !row.status.is_active()
                    } else {
                        row.can_open()
                    }
                })
            {
                state
                    .commands
                    .push_back(UiCommand::DownloadAction(id, action));
            }
        }
        _ => return false,
    }
    true
}

fn handle_downloads_key(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    vk: u16,
    shift: bool,
) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_UP};

    let mut state = state_cell.borrow_mut();
    if !state.showing_native_home || !state.native_home_show_downloads {
        return false;
    }
    // SAFETY: GetFocus reads the current UI thread's focus without dispatching messages.
    if unsafe { GetFocus() } != hwnd {
        state.downloads_page.clear_focus();
    }
    let focused = state.downloads_page.focused();
    let enter_or_step = match vk {
        VK_F6 => focused.is_none(),
        VK_TAB if focused.is_some() => true,
        VK_TAB if shift => state.focus.target() == FocusTarget::Tabs,
        VK_TAB => {
            let last = if state.show_bookmarks_bar {
                FocusTarget::Bookmarks
            } else {
                FocusTarget::Address
            };
            state.focus.target() == last
        }
        VK_UP | VK_DOWN => true,
        _ => return false,
    };
    let body_height = state
        .client_height_px
        .saturating_sub(downloads_view::body_top(&state));
    let animate = state.chrome_motion.enabled;
    let SharedWindowState {
        downloads,
        downloads_page,
        ..
    } = &mut *state;
    let previous_scroll = downloads_page.scroll_offset();
    let moved = if enter_or_step {
        downloads_page.focus_step(downloads, shift || vk == VK_UP, body_height)
    } else {
        downloads_page.clear_focus();
        false
    };
    if focused.is_some() && !moved && matches!(vk, VK_UP | VK_DOWN) {
        downloads_page.focus_step(downloads, vk == VK_DOWN, body_height);
    }
    if animate {
        downloads_page.animate_focus_scroll(hwnd, previous_scroll);
    }
    drop(state);
    if moved || focused.is_some() {
        // SAFETY: The HWND belongs to the current thread. The state borrow is released.
        unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
    }
    if moved {
        // SAFETY: SetFocus can synchronously dispatch messages, after the state borrow above.
        unsafe { SetFocus(hwnd) };
    }
    moved || (focused.is_some() && matches!(vk, VK_UP | VK_DOWN))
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

fn handle_downloads_edit(state: &mut SharedWindowState, ctrl_hwnd: HWND, notify_code: u32) -> bool {
    match notify_code {
        EN_CHANGE_CODE => {
            let query = read_edit_text(ctrl_hwnd);
            let SharedWindowState {
                downloads,
                downloads_page,
                ..
            } = state;
            downloads_page.set_query(query, downloads)
        }
        EN_SETFOCUS_CODE | EN_KILLFOCUS_CODE => {
            state.downloads_page.search_focused = notify_code == EN_SETFOCUS_CODE;
            true
        }
        _ => false,
    }
}

#[allow(clippy::too_many_lines)]
unsafe fn handle_wm_command(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    wparam: WPARAM,
    lparam: LPARAM,
) {
    let notify_code = u32::try_from((wparam >> 16) & 0xFFFF).unwrap_or(0);
    let ctrl_hwnd = lparam as HWND;
    let mut resize_home_search = false;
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
                        state
                            .chrome_motion
                            .set_omnibox_focused(focused, Instant::now());
                        state.sync_tab_timer(hwnd);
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
        } else if !ctrl_hwnd.is_null() && ctrl_hwnd == state.downloads_search_hwnd {
            handle_downloads_edit(&mut state, ctrl_hwnd, notify_code)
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
                    if query == state.history_state.query {
                        false
                    } else {
                        state.native_home_search.clone_from(&query);
                        let time = history_view::time_ctx(&state);
                        let items = std::sync::Arc::clone(&state.history);
                        let _ = state.history_state.apply(
                            &items,
                            &time,
                            crate::history_state::HistoryAction::SetQuery(query.clone()),
                        );
                        state.history_scroll_y = 0;
                        state.commands.push_back(UiCommand::SearchHistory(query));
                        true
                    }
                }
                _ => false,
            }
        } else if !ctrl_hwnd.is_null() && ctrl_hwnd == state.home_search_hwnd {
            match notify_code {
                EN_SETFOCUS_CODE if !state.home_search_focused => {
                    state.home_search_focused = true;
                    state.home_focus = None;
                    state.home_motion.set_search_focused(true, Instant::now());
                    state.sync_tab_timer(hwnd);
                    true
                }
                EN_KILLFOCUS_CODE if state.home_search_focused => {
                    state.home_search_focused = false;
                    state.home_motion.set_search_focused(false, Instant::now());
                    state.sync_tab_timer(hwnd);
                    true
                }
                EN_CHANGE_CODE if !state.home_search_programmatic => {
                    let query = read_edit_text(ctrl_hwnd);
                    let was_non_empty = !state.native_home_search.is_empty();
                    let is_non_empty = !query.is_empty();
                    state.native_home_search.clone_from(&query);
                    resize_home_search = was_non_empty != is_non_empty;
                    state
                        .commands
                        .push_back(UiCommand::HomeSearchInputChanged { query });
                    true
                }
                _ => false,
            }
        } else if !ctrl_hwnd.is_null()
            && (ctrl_hwnd == state.modal_name_hwnd || ctrl_hwnd == state.modal_url_hwnd)
        {
            match notify_code {
                EN_SETFOCUS_CODE => {
                    state.shortcut_modal.focused_field = if ctrl_hwnd == state.modal_name_hwnd {
                        home_view::ShortcutModalField::Name
                    } else {
                        home_view::ShortcutModalField::Url
                    };
                    true
                }
                EN_CHANGE_CODE => state.shortcut_modal.error.take().is_some(),
                _ => false,
            }
        } else {
            false
        }
    };
    if resize_home_search {
        home_input::sync_home_edits(state_cell);
    }
    if changed {
        // SAFETY: `hwnd` is live on this thread.
        unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
    }
}

unsafe fn handle_wm_mouseleave(hwnd: HWND, state_cell: &RefCell<SharedWindowState>) {
    let needs_repaint = {
        let mut state = state_cell.borrow_mut();
        let now = Instant::now();
        state.tracking_mouse = false;
        let chrome_cleared = state.set_chrome_hover(None, false, now);
        let import_cleared = state.import_hovered.take().is_some();
        let history_cleared = state.history_hovered.take().is_some();
        let list_cleared = state.downloads_page.hovered.take().is_some();
        let home_cleared = state.home_hovered.take().is_some();
        if home_cleared {
            state.home_motion.set_hovered(None, now);
            state.sync_tab_timer(hwnd);
        }
        if chrome_cleared {
            state.sync_tab_timer(hwnd);
            state.repaint_from_cached();
        }
        chrome_cleared || import_cleared || history_cleared || list_cleared || home_cleared
    };
    if needs_repaint {
        // SAFETY: `hwnd` is live on this thread.
        unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
    }
}

unsafe fn handle_wm_mousehwheel(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    delta: i32,
) -> bool {
    let mut state = state_cell.borrow_mut();
    if !state.showing_native_home || state.is_fullscreen {
        return false;
    }
    let now = Instant::now();
    let enabled = state.chrome_motion.enabled;
    let (can_go_back, can_go_forward) = state
        .last_model
        .as_ref()
        .map_or((false, false), |m| (m.can_go_back, m.can_go_forward));
    let (engaged, committed) =
        state
            .native_swipe
            .feed_delta(delta, can_go_back, can_go_forward, enabled, now);
    if let Some(forward) = committed {
        if state.swipe_idle_armed {
            // SAFETY: `hwnd` owns `SWIPE_IDLE_TIMER` on this thread.
            unsafe { KillTimer(hwnd, SWIPE_IDLE_TIMER) };
            state.swipe_idle_armed = false;
        }
        state.chrome_motion.trigger_nav_pulse(forward, now);
        state.commands.push_back(if forward {
            UiCommand::GoForward
        } else {
            UiCommand::GoBack
        });
    } else if engaged {
        // SAFETY: Setting/resetting one-shot idle release timer for the active horizontal swipe.
        state.swipe_idle_armed =
            unsafe { SetTimer(hwnd, SWIPE_IDLE_TIMER, SWIPE_IDLE_MS, None) } != 0;
    }
    state.sync_tab_timer(hwnd);
    engaged || committed.is_some()
}

#[allow(clippy::too_many_lines)]
fn handle_tab_input(
    hwnd: HWND,
    state: &RefCell<SharedWindowState>,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    Some(match msg {
        WM_LBUTTONDOWN => {
            let x = unpack_signed_coord(lparam);
            let y = unpack_signed_coord(lparam >> 16);
            if press_tab(hwnd, state, x, y) {
                return Some(0);
            }
            press_chrome_control(hwnd, state, x, y);
            return None;
        }
        WM_LBUTTONUP => {
            let x = unpack_signed_coord(lparam);
            let y = unpack_signed_coord(lparam >> 16);
            if !finish_tab_press(hwnd, state, Some((x, y))) {
                if let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y)) {
                    queue_click(hwnd, state, x, y);
                }
                let mut st = state.borrow_mut();
                st.chrome_motion.release_press(Instant::now());
                st.sync_tab_timer(hwnd);
                repaint_chrome_strip(hwnd, &st);
            }
            0
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            finish_tab_press(hwnd, state, None);
            {
                let mut st = state.borrow_mut();
                st.chrome_motion.release_press(Instant::now());
                st.sync_tab_timer(hwnd);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_TIMER if wparam == TAB_FRAME_TIMER => {
            let (showing_native, body_animating) = {
                let mut state = state.borrow_mut();
                if state.tab_timer_armed {
                    let now = Instant::now();
                    let tab_only = state.tab_motion.has_frames()
                        && !state.chrome_motion.has_frames()
                        && !state.native_swipe.has_frames()
                        && !state.home_motion.has_frames();
                    state.tab_motion.advance(now);
                    state.chrome_motion.advance(now);
                    let was_swipe_active = state.native_swipe.has_frames();
                    state.native_swipe.advance(now);
                    let was_home_active = state.home_motion.has_frames();
                    state.home_motion.advance(now);
                    state.sync_tab_timer(hwnd);
                    if tab_only {
                        repaint_tab_row(hwnd, &state);
                    } else {
                        repaint_chrome_strip(hwnd, &state);
                    }
                    (
                        state.showing_native_home,
                        was_swipe_active
                            || state.native_swipe.has_frames()
                            || was_home_active
                            || state.home_motion.has_frames(),
                    )
                } else {
                    (false, false)
                }
            };
            if showing_native && body_animating {
                // SAFETY: `hwnd` is valid on the UI thread.
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            0
        }
        WM_TIMER if wparam == SWIPE_IDLE_TIMER => {
            let need_repaint = {
                let mut st = state.borrow_mut();
                if st.swipe_idle_armed {
                    // SAFETY: `hwnd` owns `SWIPE_IDLE_TIMER` on this thread.
                    unsafe { KillTimer(hwnd, SWIPE_IDLE_TIMER) };
                    st.swipe_idle_armed = false;
                }
                let now = Instant::now();
                let enabled = st.chrome_motion.enabled;
                let was_visible = st.native_swipe.is_visible(now);
                if let Some(forward) = st.native_swipe.finish_idle(enabled, now) {
                    st.chrome_motion.trigger_nav_pulse(forward, now);
                    st.commands.push_back(if forward {
                        UiCommand::GoForward
                    } else {
                        UiCommand::GoBack
                    });
                }
                st.sync_tab_timer(hwnd);
                was_visible || st.native_swipe.has_frames()
            };
            if need_repaint {
                // SAFETY: `hwnd` is valid on the UI thread.
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            0
        }
        WM_SETTINGCHANGE => {
            let enabled = client_area_animations_enabled();
            let mut state = state.borrow_mut();
            let changed = state.tab_motion.enabled != enabled;
            state.tab_motion.enabled = enabled;
            state.chrome_motion.enabled = enabled;
            state.home_motion.enabled = enabled;
            downloads_view::sync_timer(hwnd, &mut state);
            if !enabled {
                state.tab_motion.clear_frames();
                state.chrome_motion.clear_frames();
                state.home_motion.clear_frames();
                state.native_swipe.clear_frames();
            } else if changed {
                state.sync_tab_blossom(Instant::now());
            }
            if !enabled || changed {
                state.restart_tab_favicons(Instant::now());
                state.sync_tab_timer(hwnd);
                repaint_chrome_strip(hwnd, &state);
            }
            0
        }
        _ => return None,
    })
}

fn handle_downloads_scrollbar(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    msg: u32,
    lparam: LPARAM,
) -> bool {
    if !matches!(
        msg,
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_CAPTURECHANGED | WM_CANCELMODE
    ) {
        return false;
    }
    let mut state = state_cell.borrow_mut();
    let top = to_i32(downloads_view::body_top(&state)).unwrap_or(0);
    let client_y = unpack_signed_coord(lparam >> 16);
    let y = u32::try_from(client_y.saturating_sub(top)).unwrap_or(0);
    let width = state.client_width_px;
    let height = state
        .client_height_px
        .saturating_sub(u32::try_from(top).unwrap_or(0));
    let page_active = state.showing_native_home && state.native_home_show_downloads;
    let page = &mut state.downloads_page;
    match msg {
        WM_LBUTTONDOWN if page_active && client_y >= top => {
            let x = u32::try_from(unpack_signed_coord(lparam)).unwrap_or(0);
            if !page.grab_scrollbar(x, y, width, height) {
                return false;
            }
        }
        WM_MOUSEMOVE | WM_LBUTTONUP if page.scroll_grab.is_some() => {
            if page_active {
                page.drag_scrollbar(y, width, height);
            }
            if msg == WM_LBUTTONUP {
                page.scroll_grab = None;
            }
        }
        WM_CAPTURECHANGED | WM_CANCELMODE if page.scroll_grab.is_some() => {
            page.scroll_grab = None;
        }
        _ => return false,
    }
    drop(state);
    // SAFETY: This parent belongs to the current UI thread. Capture changes can dispatch messages.
    unsafe {
        if msg == WM_LBUTTONDOWN {
            SetCapture(hwnd);
        } else if matches!(msg, WM_LBUTTONUP | WM_CANCELMODE) && GetCapture() == hwnd {
            ReleaseCapture();
        }
        InvalidateRect(hwnd, ptr::null(), 0);
    }
    !matches!(msg, WM_CAPTURECHANGED | WM_CANCELMODE)
}

#[allow(clippy::too_many_lines)]
fn handle_downloads_message(
    hwnd: HWND,
    state: &RefCell<SharedWindowState>,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    if handle_downloads_scrollbar(hwnd, state, msg, lparam) {
        return Some(0);
    }
    if msg == WM_TIMER && wparam == downloads_view::SCROLL_TIMER {
        let mut state = state.borrow_mut();
        let height = state
            .client_height_px
            .saturating_sub(downloads_view::body_top(&state));
        let enabled = state.chrome_motion.enabled;
        state
            .downloads_page
            .tick_focus_scroll(hwnd, height, enabled);
        return Some(0);
    }
    if home_input::handle_home_drag_message(hwnd, state, msg, lparam) {
        return Some(0);
    }
    if msg == WM_TIMER && wparam == home_clock::CLOCK_TIMER {
        home_clock::tick(hwnd, &mut state.borrow_mut());
        return Some(0);
    }
    if msg == home_editor::EDITOR_RESULT {
        home_input::home_editor_result(hwnd, state, lparam as HWND, wparam != 0);
        return Some(0);
    }
    if msg == WM_TIMER && wparam == home_input::HOME_TOAST_TIMER {
        let repaint = home_input::tick_toast_timer(hwnd, &mut state.borrow_mut());
        if repaint {
            // SAFETY: `hwnd` is live on this thread.
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
        }
        return Some(0);
    }
    if msg == WM_TIMER && wparam == downloads_view::FEEDBACK_TIMER {
        // SAFETY: This timer and invalidation target are owned by this window.
        unsafe {
            KillTimer(hwnd, downloads_view::FEEDBACK_TIMER);
            InvalidateRect(hwnd, ptr::null(), 0);
        }
        return Some(0);
    }
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_CONTEXTMENU {
        let mut point = POINT {
            x: unpack_signed_coord(lparam),
            y: unpack_signed_coord(lparam >> 16),
        };
        if point.x == -1 && point.y == -1 {
            if handle_downloads_context_key(hwnd, state) {
                return Some(0);
            }
        } else {
            let anchor = point;
            // SAFETY: The menu coordinates are screen-relative and hwnd is live.
            if unsafe { ScreenToClient(hwnd, &raw mut point) } != 0
                && let (Ok(x), Ok(y)) = (u32::try_from(point.x), u32::try_from(point.y))
                && (show_bookmark_context_menu(hwnd, state, x, y, anchor)
                    || handle_downloads_click(hwnd, state, x, y, true))
            {
                return Some(0);
            }
        }
    }
    if msg == WM_TIMER && wparam == downloads_view::PROGRESS_TIMER {
        downloads_view::tick(hwnd, &state.borrow());
        return Some(0);
    }
    if msg == WM_TIMER && wparam == history_view::HISTORY_TOAST_TIMER {
        let repaint = history_view::tick_toast_timer(hwnd, &mut state.borrow_mut());
        if repaint {
            // SAFETY: `hwnd` is live on this thread.
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
        }
        return Some(0);
    }
    if msg == 0x0208 || msg == 0x0205 {
        // WM_MBUTTONUP (0x0208) / WM_RBUTTONUP (0x0205) on native History and New Tab surfaces.
        let x = unpack_signed_coord(lparam);
        let y = unpack_signed_coord(lparam >> 16);
        let mut plain_home_right: Option<(u32, u32, u32)> = None;
        let handled = {
            let mut st = state.borrow_mut();
            if st.showing_native_home && st.native_home_show_history && !st.is_fullscreen {
                if let (Ok(px), Ok(py)) = (u32::try_from(x), u32::try_from(y)) {
                    let lx = chrome_logical_px(px, st.chrome_scale_dpi);
                    let ly = chrome_logical_px(py, st.chrome_scale_dpi);
                    let chrome_top =
                        ChromeGeometry::compute(st.chrome_width(), st.show_bookmarks_bar)
                            .total_height_px;
                    if msg == 0x0208 {
                        history_view::handle_history_middle_click(hwnd, &mut st, lx, ly, chrome_top)
                    } else {
                        history_view::handle_history_right_click(hwnd, &mut st, lx, ly, chrome_top)
                    }
                } else {
                    false
                }
            } else if home_view::is_plain_new_tab(&st) && !st.is_fullscreen {
                if let (Ok(px), Ok(py)) = (u32::try_from(x), u32::try_from(y)) {
                    let lx = chrome_logical_px(px, st.chrome_scale_dpi);
                    let ly = chrome_logical_px(py, st.chrome_scale_dpi);
                    let chrome_top =
                        ChromeGeometry::compute(st.chrome_width(), st.show_bookmarks_bar)
                            .total_height_px;
                    if msg == 0x0208 {
                        home_input::handle_home_middle_click(&mut st, lx, ly, chrome_top)
                    } else {
                        plain_home_right = Some((lx, ly, chrome_top));
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            }
        };
        if let Some((lx, ly, chrome_top)) = plain_home_right
            && home_input::handle_home_right_click(hwnd, state, lx, ly, chrome_top)
        {
            // SAFETY: `hwnd` is live on this thread.
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            return Some(0);
        }
        if handled {
            // SAFETY: `hwnd` is live on this thread.
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            return Some(0);
        }
    }
    None
}

#[allow(clippy::too_many_lines)]
unsafe fn handle_state_submessage(
    hwnd: HWND,
    state: &RefCell<SharedWindowState>,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    if let Some(result) = handle_downloads_message(hwnd, state, msg, wparam, lparam) {
        return Some(result);
    }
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
        windows_sys::Win32::UI::WindowsAndMessaging::WM_SETCURSOR if !state_ptr.is_null() => {
            // SAFETY: state_ptr is valid on the UI thread.
            let handled =
                pointer_cursor::client_point(hwnd, wparam, lparam).is_some_and(|(x, y)| {
                    unsafe { (*state_ptr).try_borrow() }
                        .is_ok_and(|state| points_at_action(&state, x, y))
                });
            if handled {
                pointer_cursor::show(hwnd);
                1
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_CTLCOLOREDIT if !state_ptr.is_null() => {
            let edit_hwnd = lparam as HWND;
            let hdc = wparam as HDC;
            // SAFETY: `state_ptr` is valid on the UI thread.
            let mut state = unsafe { (*state_ptr).borrow_mut() };
            if !edit_hwnd.is_null() && edit_hwnd == state.home_search_hwnd {
                state.ensure_fonts_and_brushes();
                // SAFETY: Setting elevated card fill and primary text color for New Tab hero search.
                unsafe {
                    SetTextColor(hdc, color_from_u32(colors::TEXT_PRIMARY));
                    SetBkColor(hdc, color_from_u32(colors::SURFACE_CARD));
                }
                return state.home_search_brush as LRESULT;
            }
            if !edit_hwnd.is_null()
                && (edit_hwnd == state.omnibox_hwnd
                    || edit_hwnd == state.history_search_hwnd
                    || edit_hwnd == state.downloads_search_hwnd
                    || edit_hwnd == state.modal_name_hwnd
                    || edit_hwnd == state.modal_url_hwnd)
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
            // WM_MOUSEWHEEL: scroll the active native page.
            #[allow(clippy::cast_possible_wrap)]
            let delta = i32::from(u16::try_from((wparam >> 16) & 0xFFFF).unwrap_or(0) as i16);
            let mut home_scrolled = false;
            let scrolled = {
                let mut state = unsafe { (*state_ptr).borrow_mut() };
                let step = (delta.abs() / 3).max(36).unsigned_abs();
                if state.showing_native_home && state.native_home_show_downloads {
                    let body_height = state
                        .client_height_px
                        .saturating_sub(downloads_view::body_top(&state));
                    let delta = (delta / 3).saturating_neg();
                    state.downloads_page.scroll(delta, body_height)
                } else if state.showing_native_home && state.native_home_show_import_passwords {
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
                } else if state.showing_native_home && state.native_home_show_history {
                    let chrome_top = if state.is_fullscreen {
                        0
                    } else {
                        ChromeGeometry::compute(state.chrome_width(), state.show_bookmarks_bar)
                            .total_height_px
                    };
                    let max_scroll = history_view::history_max_scroll(&state, chrome_top);
                    let next = if delta < 0 {
                        state.history_scroll_y.saturating_add(step).min(max_scroll)
                    } else {
                        state.history_scroll_y.saturating_sub(step)
                    };
                    if next == state.history_scroll_y {
                        false
                    } else {
                        state.history_scroll_y = next;
                        true
                    }
                } else if home_view::is_plain_new_tab(&state)
                    && state.home_overlay == crate::home_layout::HomeOverlayKind::CustomizeDrawer
                    && state.home_editor_hwnd.is_null()
                {
                    let chrome_top = if state.is_fullscreen {
                        0
                    } else {
                        ChromeGeometry::compute(state.chrome_width(), state.show_bookmarks_bar)
                            .total_height_px
                    };
                    let max_scroll = home_view::drawer_max_scroll(&state, chrome_top);
                    let next = if delta < 0 {
                        state
                            .home_drawer_scroll_y
                            .saturating_add(step)
                            .min(max_scroll)
                    } else {
                        state.home_drawer_scroll_y.saturating_sub(step)
                    };
                    if next == state.home_drawer_scroll_y {
                        false
                    } else {
                        state.home_drawer_scroll_y = next;
                        true
                    }
                } else if home_view::is_plain_new_tab(&state)
                    && state.home_overlay == crate::home_layout::HomeOverlayKind::None
                {
                    let chrome_top = if state.is_fullscreen {
                        0
                    } else {
                        ChromeGeometry::compute(state.chrome_width(), state.show_bookmarks_bar)
                            .total_height_px
                    };
                    let max_scroll = home_view::home_max_scroll(&state, chrome_top);
                    let next = if delta < 0 {
                        state.home_scroll_y.saturating_add(step).min(max_scroll)
                    } else {
                        state.home_scroll_y.saturating_sub(step)
                    };
                    if next == state.home_scroll_y {
                        false
                    } else {
                        state.home_scroll_y = next;
                        home_scrolled = true;
                        true
                    }
                } else {
                    false
                }
            };
            if home_scrolled {
                // SAFETY: `state_ptr` is live on this UI thread; the mutable borrow above is released.
                home_input::sync_home_edits(unsafe { &*state_ptr });
            }
            if scrolled {
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            0
        }
        WM_MOUSEHWHEEL if !state_ptr.is_null() => {
            #[allow(clippy::cast_possible_wrap)]
            let delta = i32::from(u16::try_from((wparam >> 16) & 0xFFFF).unwrap_or(0) as i16);
            // SAFETY: `state_ptr` is valid on the UI thread.
            let need_repaint = unsafe { handle_wm_mousehwheel(hwnd, &*state_ptr, delta) };
            if need_repaint {
                // SAFETY: `hwnd` is valid on the UI thread.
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
        WM_SHOWWINDOW | WM_SIZE if !state_ptr.is_null() => {
            // SAFETY: Reading visibility on the owner thread while processing a live HWND.
            let visible = if msg == WM_SHOWWINDOW {
                wparam != 0 && unsafe { IsIconic(hwnd) } == 0
            } else {
                wparam != SIZE_MINIMIZED as usize && unsafe { IsWindowVisible(hwnd) } != 0
            };
            let mut state = unsafe { (*state_ptr).borrow_mut() };
            state.set_window_visible(hwnd, visible);
            if msg == WM_SIZE {
                state.commands.push_back(UiCommand::Resize);
            }
            0
        }
        WM_CLOSE | WM_DESTROY if !state_ptr.is_null() => {
            unsafe { (*state_ptr).borrow_mut() }
                .commands
                .push_back(UiCommand::CloseWindow);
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
    motion: &ChromeMotion,
    now: Instant,
    chips: &[BookmarkChipSlot],
    hovered: Option<ChromeHover>,
    omnibox_focused: bool,
    is_maximized: bool,
) {
    let w = i32::try_from(geom.width_px).unwrap_or(0);
    let row1_h = i32::try_from(TAB_ROW_HEIGHT_PX).unwrap_or(38);
    let is_private = model
        .tabs
        .iter()
        .find(|t| t.is_active)
        .is_some_and(|t| t.title.starts_with("Private · "));
    let private_t = motion.private_tint_t(is_private, now);
    let strip_bg = lerp_rgb(colors::TAB_STRIP_BG, 0x000E_0B16, private_t);
    let toolbar_bg = lerp_rgb(colors::TOOLBAR_BG, 0x0015_121E, private_t);

    canvas.fill_rect(0, 0, w, row1_h, strip_bg);
    canvas.fill_rect(
        0,
        row1_h,
        w,
        i32::try_from(geom.total_height_px).unwrap_or(72),
        toolbar_bg,
    );

    let load_bar = motion.load_bar(now);
    paint_tab_strip_row(
        canvas,
        geom,
        model,
        tabs,
        motion,
        now,
        hovered,
        is_maximized,
        private_t,
    );
    paint_toolbar_row(
        canvas,
        geom,
        model,
        motion,
        now,
        hovered,
        omnibox_focused,
        private_t,
    );

    if model.show_bookmarks_bar {
        paint_bookmarks_row(canvas, geom, model, motion, now, chips, hovered);
    }

    // Smooth thin top-chrome loading progress bar positioned cleanly above the bottom hairline.
    if let Some(bar) = load_bar
        && bar.alpha > 0
        && bar.fraction > 0.0
    {
        let bar_y2 = geom.total_height_px.saturating_sub(1) as f32;
        let bar_y1 = (bar_y2 - 2.0).max(0.0);
        let bar_w = (geom.width_px as f32 * bar.fraction).clamp(2.0, geom.width_px as f32);
        let accent = lerp_rgb(colors::ACCENT_INDIGO, PRIVATE_ACCENT_VIOLET, private_t);
        canvas.fill_rounded_rect(0.0, bar_y1, bar_w, bar_y2, 1.0, accent, bar.alpha);
        let tip_start = (bar_w - 32.0).max(0.0);
        canvas.fill_rounded_rect(
            tip_start,
            bar_y1,
            bar_w,
            bar_y2,
            1.0,
            LOADING_BAR_TIP,
            lerp_u8(0, 175, f32::from(bar.alpha) / 255.0),
        );
    }

    // Bottom 1px hairline border (`#222228`) separating chrome from web viewport.
    let bottom_y = i32::try_from(geom.total_height_px.saturating_sub(1)).unwrap_or(71);
    canvas.h_line(
        0,
        bottom_y,
        w,
        lerp_rgb(colors::BORDER_SUBTLE, 0x2F_27_47, private_t),
    );
}

#[allow(clippy::too_many_arguments, clippy::cast_precision_loss)]
fn paint_tab_strip_row(
    canvas: &mut PixelCanvas<'_>,
    geom: &ChromeGeometry,
    model: &ChromeViewModel,
    tabs: &TabFrame<'_>,
    motion: &ChromeMotion,
    now: Instant,
    hovered: Option<ChromeHover>,
    is_maximized: bool,
    private_t: f32,
) {
    paint_tab_strip_tabs(canvas, model, tabs, motion, now, hovered, private_t);
    paint_window_controls(canvas, geom, motion, now, hovered, is_maximized);
}

#[allow(clippy::too_many_arguments, clippy::cast_precision_loss)]
fn paint_tab_strip_tabs(
    canvas: &mut PixelCanvas<'_>,
    model: &ChromeViewModel,
    tabs: &TabFrame<'_>,
    motion: &ChromeMotion,
    now: Instant,
    hovered: Option<ChromeHover>,
    private_t: f32,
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

    // Paint collapsing closing-tab ghosts behind live tabs so siblings glide cleanly over them.
    for ghost in tabs.closing_ghosts() {
        let gx1 = ghost.x + 3.0;
        let gx2 = (ghost.x + ghost.width - 1.0).max(gx1 + 4.0);
        let gy1 = TAB_PILL_VERTICAL_MARGIN_PX as f32 + ghost.y_offset;
        let gy2 = ((TAB_ROW_HEIGHT_PX - TAB_PILL_VERTICAL_MARGIN_PX) as f32 + ghost.y_offset)
            .min(TAB_ROW_HEIGHT_PX as f32);
        let fill = if ghost.was_active {
            colors::TAB_ACTIVE_FILL
        } else {
            colors::TAB_HOVER_FILL
        };
        canvas.fill_rounded_rect(gx1, gy1, gx2, gy2, TAB_PILL_RADIUS_PX, fill, ghost.alpha);
    }

    let foreground = tabs.foreground();
    for slot in &layout.visible_tabs {
        if Some(slot.tab_id) != foreground {
            paint_tab_slot(canvas, model, slot, tabs, motion, now, hovered, private_t);
        }
    }
    if let Some(slot) = layout
        .visible_tabs
        .iter()
        .find(|slot| Some(slot.tab_id) == foreground)
    {
        paint_tab_slot(canvas, model, slot, tabs, motion, now, None, private_t);
    }

    let plus_x1 = tabs.new_tab_button_x();
    let plus_x2 = plus_x1 + NEW_TAB_BUTTON_WIDTH_PX as f32;
    let plus_center_x = (plus_x1 + plus_x2) * 0.5;
    let plus_center_y = (TAB_ROW_HEIGHT_PX as f32) * 0.5;
    let plus_hover_t = motion.hover_t(ChromeHover::NewTabButton, hovered, now);
    let plus_press_t = motion.press_t(ChromeHover::NewTabButton, now);
    let plus_scale = motion.press_scale(ChromeHover::NewTabButton, now);
    if plus_hover_t > 0.005 || plus_press_t > 0.005 {
        let alpha = lerp_u8(0, colors::HOVER_OVERLAY_ALPHA, plus_hover_t).saturating_add(lerp_u8(
            0,
            14,
            plus_press_t,
        ));
        canvas.fill_circle(
            plus_center_x,
            plus_center_y,
            14.0 * plus_scale,
            colors::WHITE,
            alpha,
        );
    }
    icons::draw_plus(
        canvas,
        plus_center_x,
        plus_center_y,
        6.0 * plus_scale,
        lerp_rgb(colors::TEXT_SECONDARY, colors::TEXT_PRIMARY, plus_hover_t),
    );
}

#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::cast_precision_loss
)]
fn paint_tab_slot(
    canvas: &mut PixelCanvas<'_>,
    model: &ChromeViewModel,
    slot: &VisibleTabSlot,
    tabs: &TabFrame<'_>,
    motion: &ChromeMotion,
    now: Instant,
    hovered: Option<ChromeHover>,
    private_t: f32,
) {
    let visual = tabs.visual(slot);
    let x = visual.x as f32;
    let y = visual.y_offset as f32;
    let x1 = x + 3.0;
    let x2 = x + visual.width_px.saturating_sub(1) as f32;
    let y1 = TAB_PILL_VERTICAL_MARGIN_PX as f32 + y;
    let y2 = ((TAB_ROW_HEIGHT_PX - TAB_PILL_VERTICAL_MARGIN_PX) as f32 + y)
        .min(TAB_ROW_HEIGHT_PX as f32);

    let active_fill = lerp_rgb(colors::TAB_ACTIVE_FILL, 0x2B_24_3C, private_t);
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
    } else if visual.active_t > 0.01 {
        let pill_color = if visual.active_t >= 0.995 {
            active_fill
        } else {
            let base = if visual.hover_t > 0.01 {
                colors::TAB_HOVER_FILL
            } else {
                colors::TAB_STRIP_BG
            };
            lerp_rgb(base, active_fill, visual.active_t)
        };
        let alpha = if slot.is_active {
            visual.fill_alpha
        } else {
            lerp_u8(0, 255, visual.active_t.max(visual.hover_t))
        };
        canvas.fill_rounded_rect(x1, y1, x2, y2, TAB_PILL_RADIUS_PX, pill_color, alpha);
        // Subtle private-mode accent indicator bar along top of active tab pill.
        if slot.is_active && private_t > 0.02 && x2 - x1 > 20.0 {
            canvas.fill_rounded_rect(
                x1 + 12.0,
                y1 + 1.0,
                x2 - 12.0,
                y1 + 2.6,
                1.0,
                PRIVATE_ACCENT_VIOLET,
                lerp_u8(0, 210, private_t),
            );
        }
    } else if visual.hover_t > 0.005 || tabs.foreground() == Some(slot.tab_id) {
        let hover_alpha = if tabs.foreground() == Some(slot.tab_id) {
            255
        } else {
            lerp_u8(0, 255, visual.hover_t)
        };
        canvas.fill_rounded_rect(
            x1,
            y1,
            x2,
            y2,
            TAB_PILL_RADIUS_PX,
            colors::TAB_HOVER_FILL,
            hover_alpha,
        );
    }

    let center_y = (TAB_ROW_HEIGHT_PX as f32) * 0.5;
    if let Some(tab) = model.tabs.get(slot.tab_index) {
        let fav_x = visual.x + if slot.is_pinned { 10 } else { 12 };
        let fav_top = to_i32(TAB_ROW_HEIGHT_PX / 2).unwrap_or(19) - 8;
        tabs.paint_favicon(canvas, tab, (fav_x, fav_top + visual.y_offset));

        if !slot.is_pinned {
            if slot.audio_state != AudioState::Silent && visual.width_px >= 64 {
                let mute_pos_x = x + 36.0;
                let mute_pos_y = center_y + y;
                let mute_hover_t = motion.hover_t(ChromeHover::MuteTab(slot.tab_id), hovered, now);
                if mute_hover_t > 0.005 {
                    canvas.fill_circle(
                        mute_pos_x,
                        mute_pos_y,
                        9.0,
                        colors::WHITE,
                        lerp_u8(0, colors::CLOSE_TAB_HOVER_ALPHA, mute_hover_t),
                    );
                }
                icons::draw_audio_badge(
                    canvas,
                    mute_pos_x,
                    mute_pos_y,
                    slot.audio_state == AudioState::Muted,
                );
            }

            if visual.width_px >= TAB_CLOSE_BUTTON_MIN_WIDTH_PX {
                let close_pos_x = x + (visual.width_px - TAB_CLOSE_BUTTON_RIGHT_OFFSET_PX) as f32;
                let close_pos_y = center_y + y;
                let close_hover_t =
                    motion.hover_t(ChromeHover::CloseTab(slot.tab_id), hovered, now);
                let close_scale = motion.press_scale(ChromeHover::CloseTab(slot.tab_id), now);
                if close_hover_t > 0.005 {
                    canvas.fill_circle(
                        close_pos_x,
                        close_pos_y,
                        TAB_CLOSE_BUTTON_RADIUS_PX * close_scale,
                        colors::WHITE,
                        lerp_u8(0, colors::CLOSE_TAB_HOVER_ALPHA, close_hover_t),
                    );
                }
                let base_color = if slot.is_active {
                    colors::TEXT_SECONDARY
                } else {
                    colors::ICON_MUTED
                };
                let icon_color = lerp_rgb(base_color, colors::TEXT_PRIMARY, close_hover_t);
                icons::draw_close(
                    canvas,
                    close_pos_x,
                    close_pos_y,
                    4.5 * close_scale,
                    1.4,
                    icon_color,
                );
            }
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_window_controls(
    canvas: &mut PixelCanvas<'_>,
    geom: &ChromeGeometry,
    motion: &ChromeMotion,
    now: Instant,
    hovered: Option<ChromeHover>,
    is_maximized: bool,
) {
    let tab_list_hover = motion.hover_t(ChromeHover::TabListButton, hovered, now);
    let tab_list_press = motion.press_t(ChromeHover::TabListButton, now);
    paint_hover_pill_animated(canvas, geom.tab_list_btn, tab_list_hover, tab_list_press);
    icons::draw_chevron_down(
        canvas,
        geom.tab_list_btn.center_x() as f32,
        geom.tab_list_btn.center_y() as f32,
        lerp_rgb(colors::TEXT_SECONDARY, colors::TEXT_PRIMARY, tab_list_hover),
    );

    let row1_h = TAB_ROW_HEIGHT_PX as f32;
    let min_hover = motion.hover_t(ChromeHover::MinButton, hovered, now);
    let min_press = motion.press_t(ChromeHover::MinButton, now);
    if min_hover > 0.005 || min_press > 0.005 {
        canvas.fill_rounded_rect(
            geom.min_btn.x1 as f32,
            0.0,
            geom.min_btn.x2 as f32,
            row1_h,
            0.0,
            0x001F_1F24,
            lerp_u8(0, 255, (min_hover + min_press * 0.25).min(1.0)),
        );
    }
    icons::draw_minimize(
        canvas,
        geom.min_btn.center_x() as f32,
        geom.min_btn.center_y() as f32,
        lerp_rgb(colors::TEXT_SECONDARY, colors::TEXT_PRIMARY, min_hover),
    );

    let max_hover = motion.hover_t(ChromeHover::MaxButton, hovered, now);
    let max_press = motion.press_t(ChromeHover::MaxButton, now);
    if max_hover > 0.005 || max_press > 0.005 {
        canvas.fill_rounded_rect(
            geom.max_btn.x1 as f32,
            0.0,
            geom.max_btn.x2 as f32,
            row1_h,
            0.0,
            0x001F_1F24,
            lerp_u8(0, 255, (max_hover + max_press * 0.25).min(1.0)),
        );
    }
    icons::draw_maximize(
        canvas,
        geom.max_btn.center_x() as f32,
        geom.max_btn.center_y() as f32,
        is_maximized,
        lerp_rgb(colors::TEXT_SECONDARY, colors::TEXT_PRIMARY, max_hover),
    );

    let close_hover = motion.hover_t(ChromeHover::CloseButton, hovered, now);
    let close_press = motion.press_t(ChromeHover::CloseButton, now);
    if close_hover > 0.005 || close_press > 0.005 {
        let close_bg = lerp_rgb(colors::WINDOW_CLOSE_HOVER_FILL, 0xC5_0E_1F, close_press);
        canvas.fill_rounded_rect(
            geom.close_btn.x1 as f32,
            0.0,
            geom.close_btn.x2 as f32,
            row1_h,
            0.0,
            close_bg,
            lerp_u8(0, 255, close_hover.max(close_press)),
        );
    }
    let close_scale = motion.press_scale(ChromeHover::CloseButton, now);
    icons::draw_close(
        canvas,
        geom.close_btn.center_x() as f32,
        geom.close_btn.center_y() as f32,
        5.6 * close_scale,
        1.35,
        lerp_rgb(colors::TEXT_SECONDARY, colors::WHITE, close_hover),
    );
}

#[allow(clippy::too_many_arguments, clippy::cast_precision_loss)]
fn paint_toolbar_row(
    canvas: &mut PixelCanvas<'_>,
    geom: &ChromeGeometry,
    model: &ChromeViewModel,
    motion: &ChromeMotion,
    now: Instant,
    hovered: Option<ChromeHover>,
    omnibox_focused: bool,
    private_t: f32,
) {
    paint_toolbar_nav_and_star(canvas, geom, model, motion, now, hovered);
    paint_toolbar_omnibox(canvas, geom, model, motion, now, omnibox_focused, private_t);
    paint_toolbar_utility_cluster(canvas, geom, motion, now, hovered);
}

#[allow(clippy::cast_precision_loss)]
fn paint_nav_direction_button(
    canvas: &mut PixelCanvas<'_>,
    rect: theme::RectPx,
    enabled: bool,
    forward: bool,
    motion: &ChromeMotion,
    now: Instant,
    hovered: Option<ChromeHover>,
) {
    let target = if forward {
        ChromeHover::ForwardButton
    } else {
        ChromeHover::BackButton
    };
    let hover = if enabled {
        motion.hover_t(target, hovered, now)
    } else {
        0.0
    };
    let press = if enabled {
        motion.press_t(target, now)
    } else {
        0.0
    };
    let pulse = motion.nav_pulse_t(forward, now);
    paint_hover_pill_animated(canvas, rect, hover, press);
    if pulse > 0.005 {
        canvas.fill_rounded_rect(
            rect.x1 as f32,
            rect.y1 as f32,
            rect.x2 as f32,
            rect.y2 as f32,
            ICON_BUTTON_RADIUS_PX,
            colors::ACCENT_INDIGO,
            lerp_u8(0, 72, pulse),
        );
    }
    let dir_sign = if forward { 1.0 } else { -1.0 };
    let nudge = dir_sign * (1.2 * press + 2.4 * pulse);
    let base = if enabled {
        lerp_rgb(colors::TEXT_SECONDARY, colors::TEXT_PRIMARY, hover)
    } else {
        colors::ICON_MUTED
    };
    let color = lerp_rgb(base, colors::WHITE, pulse * 0.8);
    if forward {
        icons::draw_chevron_right(
            canvas,
            rect.center_x() as f32 + nudge,
            rect.center_y() as f32,
            color,
        );
    } else {
        icons::draw_chevron_left(
            canvas,
            rect.center_x() as f32 + nudge,
            rect.center_y() as f32,
            color,
        );
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_toolbar_nav_and_star(
    canvas: &mut PixelCanvas<'_>,
    geom: &ChromeGeometry,
    model: &ChromeViewModel,
    motion: &ChromeMotion,
    now: Instant,
    hovered: Option<ChromeHover>,
) {
    paint_nav_direction_button(
        canvas,
        geom.back_btn,
        model.can_go_back,
        false,
        motion,
        now,
        hovered,
    );
    paint_nav_direction_button(
        canvas,
        geom.forward_btn,
        model.can_go_forward,
        true,
        motion,
        now,
        hovered,
    );

    let reload_hover = motion.hover_t(ChromeHover::ReloadButton, hovered, now);
    let reload_press = motion.press_t(ChromeHover::ReloadButton, now);
    let reload_scale = motion.press_scale(ChromeHover::ReloadButton, now);
    paint_hover_pill_animated(canvas, geom.reload_btn, reload_hover, reload_press);
    let reload_color = lerp_rgb(colors::TEXT_SECONDARY, colors::TEXT_PRIMARY, reload_hover);
    if model.is_loading {
        icons::draw_close(
            canvas,
            geom.reload_btn.center_x() as f32,
            geom.reload_btn.center_y() as f32,
            4.5 * reload_scale,
            1.3,
            reload_color,
        );
    } else {
        icons::draw_reload_rotated(
            canvas,
            geom.reload_btn.center_x() as f32,
            geom.reload_btn.center_y() as f32,
            motion.reload_angle_deg(now),
            reload_scale,
            reload_color,
        );
    }

    let star_hover = motion.hover_t(ChromeHover::BookmarkStarButton, hovered, now);
    let star_press = motion.press_t(ChromeHover::BookmarkStarButton, now);
    let star_press_scale = motion.press_scale(ChromeHover::BookmarkStarButton, now);
    paint_hover_pill_animated(canvas, geom.bookmark_star_btn, star_hover, star_press);
    let (pop_scale, star_color_t) = motion.star_visual(model.current_url_bookmarked, now);
    let star_base = lerp_rgb(colors::TEXT_SECONDARY, colors::TEXT_PRIMARY, star_hover);
    let star_color = lerp_rgb(star_base, colors::ACCENT_INDIGO, star_color_t);
    icons::draw_star_scaled(
        canvas,
        geom.bookmark_star_btn.center_x() as f32,
        geom.bookmark_star_btn.center_y() as f32,
        pop_scale * star_press_scale,
        model.current_url_bookmarked,
        star_color,
    );
}

#[allow(clippy::cast_precision_loss)]
fn paint_toolbar_omnibox(
    canvas: &mut PixelCanvas<'_>,
    geom: &ChromeGeometry,
    model: &ChromeViewModel,
    motion: &ChromeMotion,
    now: Instant,
    omnibox_focused: bool,
    private_t: f32,
) {
    let omni = geom.omnibox_rect;
    let focus_t = motion.omnibox_focus_t(omnibox_focused, now);
    canvas.fill_rounded_rect(
        omni.x1 as f32,
        omni.y1 as f32,
        omni.x2 as f32,
        omni.y2 as f32,
        OMNIBOX_RADIUS_PX,
        colors::OMNIBOX_FILL,
        255,
    );
    let focused_border = lerp_rgb(
        colors::OMNIBOX_BORDER_FOCUSED,
        PRIVATE_ACCENT_VIOLET,
        private_t,
    );
    let stroke_w = lerp_f32(1.0, 1.5, focus_t);
    let border_color = lerp_rgb(colors::OMNIBOX_BORDER_UNFOCUSED, focused_border, focus_t);
    // Soft expanding inner halo while focused (drawn strictly inside the pill so outer pixels match).
    if focus_t > 0.02 {
        canvas.stroke_rounded_rect(
            omni.x1 as f32 + 1.0,
            omni.y1 as f32 + 1.0,
            omni.x2 as f32 - 1.0,
            omni.y2 as f32 - 1.0,
            (OMNIBOX_RADIUS_PX - 1.0).max(2.0),
            2.2,
            focused_border,
            lerp_u8(0, 46, focus_t),
        );
    }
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
        icons::draw_search(
            canvas,
            icon_pos_x,
            icon_pos_y,
            lerp_rgb(colors::TEXT_SECONDARY, focused_border, focus_t * 0.65),
        );
    } else {
        let is_https = model.address_bar_text.starts_with("https://");
        let base_lock = if is_https {
            colors::TEXT_SECONDARY
        } else {
            colors::ICON_MUTED
        };
        icons::draw_lock(
            canvas,
            icon_pos_x,
            icon_pos_y,
            is_https,
            lerp_rgb(base_lock, colors::TEXT_PRIMARY, focus_t * 0.5),
        );
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_toolbar_utility_cluster(
    canvas: &mut PixelCanvas<'_>,
    geom: &ChromeGeometry,
    motion: &ChromeMotion,
    now: Instant,
    hovered: Option<ChromeHover>,
) {
    let dl_hover = motion.hover_t(ChromeHover::DownloadsButton, hovered, now);
    let dl_press = motion.press_t(ChromeHover::DownloadsButton, now);
    paint_hover_pill_animated(canvas, geom.downloads_btn, dl_hover, dl_press);
    icons::draw_downloads(
        canvas,
        geom.downloads_btn.center_x() as f32,
        geom.downloads_btn.center_y() as f32 + dl_press * 0.8,
        lerp_rgb(colors::TEXT_SECONDARY, colors::TEXT_PRIMARY, dl_hover),
    );

    let menu_hover = motion.hover_t(ChromeHover::MenuButton, hovered, now);
    let menu_press = motion.press_t(ChromeHover::MenuButton, now);
    paint_hover_pill_animated(canvas, geom.menu_btn, menu_hover, menu_press);
    icons::draw_hamburger(
        canvas,
        geom.menu_btn.center_x() as f32,
        geom.menu_btn.center_y() as f32,
        lerp_rgb(colors::TEXT_SECONDARY, colors::TEXT_PRIMARY, menu_hover),
    );
}

#[allow(clippy::cast_precision_loss)]
fn paint_bookmarks_row(
    canvas: &mut PixelCanvas<'_>,
    _geom: &ChromeGeometry,
    model: &ChromeViewModel,
    motion: &ChromeMotion,
    now: Instant,
    chips: &[BookmarkChipSlot],
    hovered: Option<ChromeHover>,
) {
    for chip in chips {
        let chip_hover = motion.hover_t(ChromeHover::BookmarkChip(chip.tile_index), hovered, now);
        let chip_press = motion.press_t(ChromeHover::BookmarkChip(chip.tile_index), now);
        if chip_hover > 0.005 || chip_press > 0.005 {
            let inset = chip_press * 1.0;
            let alpha = lerp_u8(0, colors::HOVER_OVERLAY_ALPHA, chip_hover)
                .saturating_add(lerp_u8(0, 12, chip_press));
            canvas.fill_rounded_rect(
                chip.rect.x1 as f32 + inset,
                chip.rect.y1 as f32 + inset,
                chip.rect.x2 as f32 - inset,
                chip.rect.y2 as f32 - inset,
                6.0,
                colors::WHITE,
                alpha,
            );
        }
        let tile = model.bookmarks_bar_tiles().get(chip.tile_index);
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
fn paint_hover_pill_animated(
    canvas: &mut PixelCanvas<'_>,
    rect: theme::RectPx,
    hover_t: f32,
    press_t: f32,
) {
    if hover_t <= 0.005 && press_t <= 0.005 {
        return;
    }
    let inset = press_t * 1.25;
    let alpha =
        lerp_u8(0, colors::HOVER_OVERLAY_ALPHA, hover_t).saturating_add(lerp_u8(0, 14, press_t));
    canvas.fill_rounded_rect(
        rect.x1 as f32 + inset,
        rect.y1 as f32 + inset,
        rect.x2 as f32 - inset,
        rect.y2 as f32 - inset,
        ICON_BUTTON_RADIUS_PX,
        colors::WHITE,
        alpha,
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
        paint_native_swipe_pill(hdc, state, top, w, h);
        return;
    }

    if state.native_home_show_history {
        history_view::paint_native_history_cpu(hdc, state, top, w, h);
        paint_native_swipe_pill(hdc, state, top, w, h);
        return;
    }

    if !state.native_home_show_bookmarks {
        home_view::paint_native_home_surface_cpu(hdc, state, top, w, h);
        paint_native_swipe_pill(hdc, state, top, w, h);
        return;
    }

    fill_solid_rect(hdc, 0, top, w, h, color_from_u32(colors::NATIVE_HOME_BG));
    let old_font = if state.ui_font.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: Selecting cached `ui_font` into `hdc` for native Bookmarks surface text.
        unsafe { SelectObject(hdc, state.ui_font.cast()) }
    };
    let sx = to_i32(scale_px_for_dpi(32, state.chrome_scale_dpi)).unwrap_or(32);
    let sy1 = top + to_i32(scale_px_for_dpi(24, state.chrome_scale_dpi)).unwrap_or(24);
    let sy2 = top + to_i32(scale_px_for_dpi(56, state.chrome_scale_dpi)).unwrap_or(56);
    let right = w - sx;
    draw_text_line(
        hdc,
        "Petal Bookmarks (0 Blink Renderers)",
        sx,
        sy1,
        right.max(sx),
        sy2,
        color_from_u32(colors::TEXT_PRIMARY),
    );
    let summary_top = top + to_i32(scale_px_for_dpi(64, state.chrome_scale_dpi)).unwrap_or(64);
    let summary = format!("Saved Bookmarks: {}", state.native_home_tile_count);
    draw_text_line(
        hdc,
        &summary,
        sx,
        summary_top,
        right.max(sx),
        summary_top + to_i32(scale_px_for_dpi(28, state.chrome_scale_dpi)).unwrap_or(28),
        color_from_u32(colors::TEXT_SECONDARY),
    );
    if !old_font.is_null() {
        // SAFETY: Restoring previous font on `hdc`.
        unsafe { SelectObject(hdc, old_font) };
    }
    paint_native_swipe_pill(hdc, state, top, w, h);
}

#[allow(clippy::cast_precision_loss)]
fn draw_swipe_pill_pixels(
    pixels: &mut [u8],
    size_px: u32,
    eased: f32,
    alpha_t: f32,
    is_back: bool,
    armed: bool,
) {
    let mut canvas = PixelCanvas::new(pixels, size_px, size_px);
    canvas.clear(colors::NATIVE_HOME_BG);

    let center = (size_px as f32) * 0.5;
    let radius = if armed { 24.0 } else { 21.0 + 1.5 * eased };
    let ring_color = if armed {
        colors::WHITE
    } else {
        colors::ACCENT_INDIGO
    };
    let fill_color = if armed {
        colors::ACCENT_INDIGO
    } else {
        colors::SURFACE_CARD
    };
    canvas.fill_circle(
        center,
        center,
        radius + 1.5,
        ring_color,
        lerp_u8(0, 220, alpha_t),
    );
    canvas.fill_circle(center, center, radius, fill_color, lerp_u8(0, 245, alpha_t));

    let chevron_color = if armed {
        colors::WHITE
    } else {
        lerp_rgb(colors::NATIVE_HOME_BG, colors::TEXT_PRIMARY, alpha_t)
    };
    if is_back {
        icons::draw_chevron_left(&mut canvas, center, center, chevron_color);
    } else {
        icons::draw_chevron_right(&mut canvas, center, center, chevron_color);
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn paint_native_swipe_pill(hdc: HDC, state: &SharedWindowState, top: i32, w: i32, h: i32) {
    let now = Instant::now();
    if !state.native_swipe.is_visible(now) {
        return;
    }
    let size_px = 56_i32;
    let progress = state
        .native_swipe
        .visual_progress
        .value(now)
        .clamp(0.0, 1.25);
    let alpha_t = state.native_swipe.visual_alpha.value(now).clamp(0.0, 1.0);
    let is_back = state.native_swipe.visual_dir < 0;
    let armed = state.native_swipe.visual_armed || progress >= 1.0;

    let eased = 1.0 - (1.0 - progress.min(1.0)).powf(1.5);
    let over = (progress - 1.0).max(0.0);
    let edge_inset = (-44.0 + eased * 66.0 + over * 24.0).round() as i32;
    let dest_x = if is_back {
        edge_inset
    } else {
        w - size_px - edge_inset
    };
    let dest_y = top + (h - top - size_px) / 2;
    if dest_x + size_px <= 0 || dest_x >= w || dest_y + size_px <= top || dest_y >= h {
        return;
    }

    // SAFETY: Creating a small transient 56x56 top-down DIB for anti-aliased pill compositing.
    unsafe {
        let mem_dc = CreateCompatibleDC(hdc);
        if mem_dc.is_null() {
            return;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
                biWidth: size_px,
                biHeight: -size_px,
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
        let bmp = CreateDIBSection(
            mem_dc,
            &raw const bmi,
            DIB_RGB_COLORS,
            &raw mut bits_ptr,
            ptr::null_mut(),
            0,
        );
        if bmp.is_null() || bits_ptr.is_null() {
            if !bmp.is_null() {
                DeleteObject(bmp.cast());
            }
            DeleteDC(mem_dc);
            return;
        }
        let old_bmp = SelectObject(mem_dc, bmp.cast());
        let byte_len = (size_px as usize) * (size_px as usize) * 4;
        let pixels = std::slice::from_raw_parts_mut(bits_ptr.cast::<u8>(), byte_len);
        draw_swipe_pill_pixels(pixels, size_px as u32, eased, alpha_t, is_back, armed);

        GdiFlush();
        BitBlt(hdc, dest_x, dest_y, size_px, size_px, mem_dc, 0, 0, SRCCOPY);
        SelectObject(mem_dc, old_bmp);
        DeleteObject(bmp.cast());
        DeleteDC(mem_dc);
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
    // Color emoji cannot be drawn by GDI; route them through DirectWrite (CPU software target).
    if color_text::contains_emoji(text)
        && color_text::draw_color_text(dc, text, (left, top, right, bottom), color)
    {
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
        {
            let mut state = win.state.borrow_mut();
            state.tab_motion = TabMotion::new(true);
            state.window_visible = true;
        }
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
        {
            let mut state = win.state.borrow_mut();
            let settled = Instant::now() + std::time::Duration::from_secs(1);
            state.tab_motion.advance(settled);
            state.chrome_motion.advance(settled);
        }
        unsafe { SendMessageW(hwnd, WM_TIMER, TAB_FRAME_TIMER, 0) };
        assert!(!win.state.borrow().tab_timer_armed);
    }

    #[test]
    fn petal_blossom_follows_parent_hover_and_retargets_from_the_current_pose() {
        use std::time::Duration;

        let mut state = SharedWindowState::new(1280, 720, DEFAULT_DPI);
        state.tab_motion = TabMotion::new(true);
        let model = sample_model(false, false);
        let layout = VirtualizedTabStrip::compute_layout_with_reserve(
            1280,
            RIGHT_CONTROLS_WIDTH_PX,
            0,
            &model.tabs,
            &model.groups,
        );
        state.last_model = Some(model);
        state.last_layout = Some(layout.clone());
        let [site, flower] = layout.visible_tabs.as_slice() else {
            panic!("expected a site favicon and a flower tab");
        };
        let hover_at = |x| hit_test_chrome(&state, x, TAB_ROW_HEIGHT_PX / 2);
        let body = hover_at(flower.x_px + 75);
        let close = hover_at(flower.x_px + flower.width_px - TAB_CLOSE_BUTTON_RIGHT_OFFSET_PX);
        let mute = hover_at(flower.x_px + 36);
        let site_hover = hover_at(site.x_px + 18);
        assert_eq!(body, Some(ChromeHover::Tab(flower.tab_id)));
        assert_eq!(close, Some(ChromeHover::CloseTab(flower.tab_id)));
        assert_eq!(mute, Some(ChromeHover::MuteTab(flower.tab_id)));

        let pose = |state: &SharedWindowState, now| {
            state
                .tab_motion
                .frame(&layout, now)
                .petal_blossom(flower.tab_id)
        };
        let start = Instant::now();
        state.set_chrome_hover(body, true, start);
        let opening = start + Duration::from_millis(70);
        let opening_pose = pose(&state, opening);
        assert!((0.0..1.0).contains(&opening_pose.0));
        state.set_chrome_hover(close, true, opening);
        state.set_chrome_hover(mute, true, opening);
        assert_eq!(pose(&state, opening), opening_pose);

        state.set_chrome_hover(site_hover, true, opening);
        assert_eq!(pose(&state, opening), opening_pose);
        let closing = opening + Duration::from_millis(70);
        let closing_pose = pose(&state, closing);
        assert!((0.0..opening_pose.0).contains(&closing_pose.0));
        assert_eq!(
            state
                .tab_motion
                .frame(&layout, closing)
                .petal_blossom(site.tab_id),
            (0.0, 0.0)
        );
        state.set_chrome_hover(body, true, closing);
        assert_eq!(pose(&state, closing), closing_pose);

        let open = closing + durations::SLOW;
        state.tab_motion.advance(open);
        assert_eq!(pose(&state, open), (1.0, 1.0));
        assert!(!state.tab_motion.has_frames());
        state.last_model.as_mut().unwrap().tabs[1].is_loading = true;
        state.sync_tab_blossom(open);
        assert_eq!(pose(&state, open), (1.0, 1.0));
        assert_eq!(pose(&state, open + durations::NORMAL), (0.0, 0.0));
        state.last_model.as_mut().unwrap().tabs[1].is_loading = false;
        state.tab_motion.enabled = false;
        state.tab_motion.clear_frames();
        assert_eq!(pose(&state, open), (0.0, 0.65));
        assert!(!state.tab_motion.has_frames());
        state.set_chrome_hover(body, false, open);
        assert_eq!(pose(&state, open), (0.0, 0.0));
    }

    #[test]
    fn loading_background_tab_replaces_its_favicon_and_pauses_when_the_window_hides() {
        use std::time::Duration;
        use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

        let mut win = Win32ChromeWindow::new("Loading flowers", 1280, 720, false).unwrap();
        let mut model = sample_model(false, false);
        let resting_layout = win.render(&model).unwrap();
        model.tabs[0].is_loading = true;
        let layout = win.render(&model).unwrap();
        assert_eq!(layout, resting_layout);
        assert!(!win.state.borrow().tab_timer_armed);

        let hwnd = win.hwnd;
        let send = |msg, wparam| unsafe { SendMessageW(hwnd, msg, wparam, 0) };
        send(WM_SHOWWINDOW, 1);
        {
            let state = win.state.borrow();
            assert!(state.tab_timer_armed);
            let mut pixels = [0; FAVICON_RGBA_BYTES];
            let mut canvas = PixelCanvas::new(&mut pixels, 16, 16);
            let now = Instant::now() + Duration::from_millis(450);
            state
                .tab_motion
                .frame(&layout, now)
                .paint_favicon(&mut canvas, &model.tabs[0], (0, 0));
            assert_eq!(pixels[0..4], [0; 4], "flower leaves the slot corners clear");
            let center = (8 * 16 + 8) * 4;
            assert_ne!(pixels[center..center + 4], [0; 4]);
        }
        send(WM_SIZE, SIZE_MINIMIZED as usize);
        assert!(!win.state.borrow().tab_timer_armed);
        assert!(!win.state.borrow().tab_motion.favicons.has_frames());
        send(WM_SHOWWINDOW, 1);
        assert!(win.state.borrow().tab_timer_armed);

        model.tabs[0].is_loading = false;
        win.render(&model).unwrap();
        {
            let mut state = win.state.borrow_mut();
            assert!(state.tab_motion.favicons.has_frames());
            state
                .tab_motion
                .advance(Instant::now() + Duration::from_millis(180));
            assert!(!state.tab_motion.favicons.has_frames());
        }
        send(WM_TIMER, TAB_FRAME_TIMER);
        assert!(!win.state.borrow().tab_timer_armed);
    }

    #[test]
    fn loading_handoff_reverses_in_place_and_accepts_a_late_favicon() {
        use std::time::Duration;

        let mut motion = TabMotion::new(true);
        let mut model = sample_model(false, false);
        let layout = VirtualizedTabStrip::compute_layout(1280, 0, &model.tabs, &model.groups);
        let paint = |motion: &TabMotion, tab: &TabStripItem, now| {
            let mut pixels = [0; FAVICON_RGBA_BYTES];
            let mut canvas = PixelCanvas::new(&mut pixels, 16, 16);
            canvas.clear(colors::TAB_ACTIVE_FILL);
            motion
                .frame(&layout, now)
                .paint_favicon(&mut canvas, tab, (0, 0));
            pixels
        };
        let start = Instant::now();
        model.tabs[1].is_loading = true;
        motion.favicons.sync(&layout, &[], &model.tabs, start);

        let done = start + Duration::from_millis(802);
        model.tabs[1].is_loading = false;
        motion.favicons.sync(&layout, &[], &model.tabs, done);
        let restart = done + Duration::from_millis(60);
        let fading = paint(&motion, &model.tabs[1], restart);
        model.tabs[1].is_loading = true;
        motion.favicons.sync(&layout, &[], &model.tabs, restart);
        assert_eq!(paint(&motion, &model.tabs[1], restart), fading);

        let done = restart + Duration::from_millis(800);
        model.tabs[1].is_loading = false;
        motion.favicons.sync(&layout, &[], &model.tabs, done);
        let resolved = done + Duration::from_millis(190);
        motion.advance(resolved);
        assert!(!motion.has_frames());
        let fallback = paint(&motion, &model.tabs[1], resolved);

        let previous = model.tabs.clone();
        model.tabs[1].favicon_rgba_16x16 = Some(Box::new([255; FAVICON_RGBA_BYTES]));
        motion
            .favicons
            .sync(&layout, &previous, &model.tabs, resolved);
        assert_eq!(paint(&motion, &model.tabs[1], resolved), fallback);
        let settled = resolved + Duration::from_millis(180);
        motion.advance(settled);
        assert_eq!(
            paint(&motion, &model.tabs[1], settled),
            [255; FAVICON_RGBA_BYTES]
        );
        assert!(!motion.has_frames());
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
                    is_loading: false,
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
                    is_loading: false,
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
            bookmarks_bar_tiles: None,
            showing_native_home,
            fullscreen: false,
            mergeable_windows: Vec::new(),
            native_home: NativeHomeModel::new(),
            password_prompt: None,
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
        let close_x = normal.x_px + normal.width_px - TAB_CLOSE_BUTTON_RIGHT_OFFSET_PX;
        let close_y = TAB_ROW_HEIGHT_PX / 2;
        assert_eq!(
            win.handle_click_at(normal.x_px + normal.width_px - 3, 4),
            Some(TabStripHit::Tab(TabId::new(2)))
        );
        assert_eq!(
            win.handle_click_at(close_x, close_y),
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
                UiCommand::SelectTab(TabId::new(2)),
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
        {
            let state = win.state.borrow();
            let at = |rect: crate::theme::RectPx| {
                points_at_action(
                    &state,
                    scale_px_for_dpi(rect.center_x(), state.chrome_scale_dpi),
                    scale_px_for_dpi(rect.center_y(), state.chrome_scale_dpi),
                )
            };
            assert!(at(geom.forward_btn));
            assert!(at(geom.menu_btn));
            assert!(!at(geom.omnibox_rect));
            assert_eq!(at(geom.back_btn), model.can_go_back);
        }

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
            assert_eq!(geom.omnibox_rect.height(), 28);
            assert_eq!(
                px_at(geom.omnibox_rect.x1 as usize, geom.omnibox_rect.y1 as usize),
                [0x12, 0x12, 0x15]
            );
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
        model.native_home.downloads = vec![std::sync::Arc::new(crate::DownloadViewItem {
            id: 1,
            operation_id: None,
            can_resume: false,
            private: false,
            mime_type: String::new(),
            started_at_secs: history_view::current_unix_secs(),
            filename: "petal-setup.exe".to_owned(),
            url: "https://petal.invalid/petal-setup.exe".to_owned(),
            target_path: r"C:\Users\Test\Downloads\petal-setup.exe".to_owned(),
            bytes_received: 1_048_576,
            total_bytes: Some(1_048_576),
            status: crate::DownloadViewStatus::Completed,
            timestamp_secs: history_view::current_unix_secs(),
            bytes_per_second: None,
        })];
        win.render(&model).expect("render downloads view");
        win.drain_commands();

        let dpi = win.window_dpi();
        let y = win.state.borrow().chrome_height() + scale_px_for_dpi(231, dpi);
        assert!(points_at_action(&win.state.borrow(), 100, y));
        queue_click(win.hwnd, &win.state, 100, y);
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::DownloadAction(1, crate::DownloadAction::Open)]
        );
    }

    #[test]
    fn history_page_renders_and_dispatches_open_delete_clear_and_search_clear() {
        let mut win = Win32ChromeWindow::new("Petal History Test", 960, 640, false)
            .expect("hidden Win32ChromeWindow should create cleanly");
        let now = history_view::current_unix_secs();
        let mut model = sample_model(false, true);
        model.native_home.show_history_view = true;
        model.native_home.search_query = "rust".to_owned();
        model.native_home.history = std::sync::Arc::new(vec![crate::HistoryViewItem {
            title: "Rust & Cargo Documentation".to_owned(),
            url: "https://www.rust-lang.org/?a=1&b=2".to_owned(),
            visited_at_secs: now - 120,
            visit_count: 3,
            favicon_rgba_16x16: Some(std::sync::Arc::new([0xFF_u8; FAVICON_RGBA_BYTES])),
        }]);
        win.render(&model).expect("render history view");
        unsafe {
            windows_sys::Win32::Graphics::Gdi::UpdateWindow(win.hwnd);
        }
        win.drain_commands();

        let layout = history_view::compute_history_layout(&win.state.borrow(), 72);
        let row = &layout.sections[0].rows[0];
        assert!(points_at_action(
            &win.state.borrow(),
            scale_px_for_dpi(row.row_rect.x1 + 80, win.window_dpi()),
            scale_px_for_dpi(row.row_rect.center_y(), win.window_dpi()),
        ));

        // Click on the history row -> Navigate to URL.
        queue_click(
            win.hwnd,
            &win.state,
            row.row_rect.x1 + 80,
            row.row_rect.center_y(),
        );
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::Navigate(
                "https://www.rust-lang.org/?a=1&b=2".to_owned()
            )]
        );

        // Click on the row's trailing delete "×" button -> DeleteHistoryEntry + undo toast.
        queue_click(
            win.hwnd,
            &win.state,
            row.delete_btn.center_x(),
            row.delete_btn.center_y(),
        );
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::DeleteHistoryEntry(
                "https://www.rust-lang.org/?a=1&b=2".to_owned()
            )]
        );
        let toast_layout = history_view::compute_history_layout(&win.state.borrow(), 72);
        let toast = toast_layout.toast.expect("undo toast visible after delete");
        queue_click(
            win.hwnd,
            &win.state,
            toast.undo_rect.center_x(),
            toast.undo_rect.center_y(),
        );
        let undo_cmds = win.drain_commands();
        assert!(
            matches!(undo_cmds.as_slice(), [UiCommand::RestoreHistoryEntries(v)] if v.len() == 1),
            "expected RestoreHistoryEntries, got {undo_cmds:?}"
        );

        // Click the search bar clear button -> SearchHistory("").
        let search_clear = layout.search_clear_btn.expect("search clear visible");
        queue_click(
            win.hwnd,
            &win.state,
            search_clear.center_x(),
            search_clear.center_y(),
        );
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::SearchHistory(String::new())]
        );

        // Click "Clear History" -> opens confirmation dialog -> pick All time -> confirm -> ClearHistory.
        let clear_btn = layout.clear_btn.expect("clear history visible");
        queue_click(
            win.hwnd,
            &win.state,
            clear_btn.center_x(),
            clear_btn.center_y(),
        );
        assert!(
            win.drain_commands().is_empty(),
            "Clear History must open confirmation dialog instead of wiping immediately"
        );
        let dlg_layout = history_view::compute_history_layout(&win.state.borrow(), 72);
        let dlg = dlg_layout.dialog.expect("clear dialog open");
        let all_time_rect = dlg.options[4].0;
        queue_click(
            win.hwnd,
            &win.state,
            all_time_rect.center_x(),
            all_time_rect.center_y(),
        );
        queue_click(
            win.hwnd,
            &win.state,
            dlg.confirm.center_x(),
            dlg.confirm.center_y(),
        );
        assert_eq!(win.drain_commands(), vec![UiCommand::ClearHistory]);
    }

    #[test]
    fn history_page_scrolls_and_empty_search_state_clears_query() {
        let mut win = Win32ChromeWindow::new("Petal History Scroll Test", 1040, 640, false)
            .expect("hidden Win32ChromeWindow should create cleanly");
        let now = history_view::current_unix_secs();
        let mut model = sample_model(false, true);
        model.native_home.show_history_view = true;
        model.native_home.history = std::sync::Arc::new(
            (0..24)
                .map(|i| crate::HistoryViewItem {
                    title: format!("Site & Page {i}"),
                    url: format!("https://site{i}.example/?x=1&y={i}"),
                    visited_at_secs: now - i64::from(i) * 14_400,
                    visit_count: 1,
                    favicon_rgba_16x16: None,
                })
                .collect(),
        );
        win.render(&model).expect("render scrollable history view");
        win.drain_commands();

        let wheel_down = usize::from((-120_i16).cast_unsigned()) << 16;
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                win.hwnd, 0x020A, wheel_down, 0,
            );
            windows_sys::Win32::Graphics::Gdi::UpdateWindow(win.hwnd);
        }
        let scrolled_y = win.state.borrow().history_scroll_y;
        assert!(
            scrolled_y > 0,
            "WM_MOUSEWHEEL must advance history_scroll_y"
        );

        let layout = history_view::compute_history_layout(&win.state.borrow(), 72);
        // Find a row comfortably visible in the scrolled viewport and click its delete button.
        let target_row = layout
            .sections
            .iter()
            .flat_map(|s| s.rows.iter())
            .find(|r| {
                r.row_rect.y1 >= layout.header_bottom_y + scrolled_y + 20
                    && r.row_rect.y2 < 640 + scrolled_y
            })
            .expect("should find a visible scrolled history row");
        queue_click(
            win.hwnd,
            &win.state,
            target_row.delete_btn.center_x(),
            target_row.delete_btn.center_y() - scrolled_y,
        );
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::DeleteHistoryEntry(
                model.native_home.history[target_row.entry_index]
                    .url
                    .clone()
            )]
        );

        // Render no-matches empty state and verify "Clear filters" CTA clears query.
        model.native_home.search_query = "unmatched-token".to_owned();
        win.render(&model).expect("render empty search state");
        unsafe {
            windows_sys::Win32::Graphics::Gdi::UpdateWindow(win.hwnd);
        }
        win.drain_commands();
        let empty_layout = history_view::compute_history_layout(&win.state.borrow(), 72);
        let reset = empty_layout
            .empty_clear_search_btn
            .expect("empty search CTA visible");
        queue_click(win.hwnd, &win.state, reset.center_x(), reset.center_y());
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::SearchHistory(String::new())]
        );
    }

    #[test]
    fn history_page_middle_click_context_menu_and_keyboard_nav() {
        let mut win = Win32ChromeWindow::new("Petal History Interactive Test", 1040, 640, false)
            .expect("hidden Win32ChromeWindow should create cleanly");
        let now = history_view::current_unix_secs();
        let mut model = sample_model(false, true);
        model.native_home.show_history_view = true;
        model.native_home.history = std::sync::Arc::new(vec![
            crate::HistoryViewItem {
                title: "First".to_owned(),
                url: "https://first.example/a".to_owned(),
                visited_at_secs: now - 60,
                visit_count: 2,
                favicon_rgba_16x16: None,
            },
            crate::HistoryViewItem {
                title: "Second".to_owned(),
                url: "https://second.example/b".to_owned(),
                visited_at_secs: now - 120,
                visit_count: 1,
                favicon_rgba_16x16: None,
            },
        ]);
        win.render(&model).expect("render history view");
        win.drain_commands();

        let layout = history_view::compute_history_layout(&win.state.borrow(), 72);
        let row0 = &layout.sections[0].rows[0];
        let dpi = win.window_dpi();
        let pack = |lx: u32, ly: u32| -> LPARAM {
            let px = scale_px_for_dpi(lx, dpi);
            let py = scale_px_for_dpi(ly, dpi);
            isize::try_from(px).unwrap_or(0) | (isize::try_from(py).unwrap_or(0) << 16)
        };

        // Middle-click -> OpenUrlInNewTab (background).
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                win.hwnd,
                0x0208,
                0,
                pack(row0.row_rect.x1 + 80, row0.row_rect.center_y()),
            );
        }
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::OpenUrlInNewTab {
                url: "https://first.example/a".to_owned(),
                background: true,
            }]
        );

        // Right-click opens context menu; clicking "Open in incognito" (index 1) dispatches OpenUrlInIncognito.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                win.hwnd,
                0x0205,
                0,
                pack(row0.row_rect.x1 + 80, row0.row_rect.center_y()),
            );
        }
        let menu_layout = history_view::compute_history_layout(&win.state.borrow(), 72);
        let incog_rect = menu_layout.menu.expect("context menu open").items[1].rect;
        queue_click(
            win.hwnd,
            &win.state,
            incog_rect.center_x(),
            incog_rect.center_y(),
        );
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::OpenUrlInIncognito(
                "https://first.example/a".to_owned()
            )]
        );

        // Right-click focused row0; Down advances to row1 -> Enter opens row1.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                win.hwnd, WM_KEYDOWN, 0x28, 0,
            );
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                win.hwnd, WM_KEYDOWN, 0x0D, 0,
            );
        }
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::Navigate("https://second.example/b".to_owned())]
        );
    }

    #[test]
    fn draw_text_left_ellipsis_preserves_literal_ampersands_without_mnemonic_parsing() {
        const DT_CALCRECT: u32 = 0x0000_0400;
        const DT_NOPREFIX: u32 = 0x0000_0800;

        assert_ne!(
            DT_LEFT_ELLIPSIS & DT_NOPREFIX,
            0,
            "DT_LEFT_ELLIPSIS must include DT_NOPREFIX so '&' is never parsed as a mnemonic"
        );

        let measure_width = |text: &str| -> i32 {
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 2000,
                bottom: 40,
            };
            let len = i32::try_from(wide.len()).unwrap_or(i32::MAX);
            unsafe {
                let dc = CreateCompatibleDC(ptr::null_mut());
                let font = create_segoe_font(-16);
                let old = SelectObject(dc, font.cast());
                DrawTextW(
                    dc,
                    wide.as_mut_ptr(),
                    len,
                    &raw mut rect,
                    DT_LEFT_ELLIPSIS | DT_CALCRECT,
                );
                SelectObject(dc, old);
                DeleteObject(font.cast());
                DeleteDC(dc);
            }
            rect.right - rect.left
        };

        let with_amp = measure_width("Barnes & Noble — Books?a=1&b=2");
        let without_amp = measure_width("Barnes  Noble — Books?a=1b=2");
        assert!(
            with_amp > without_amp,
            "literal '&' glyphs must contribute pixel width ({with_amp} > {without_amp})"
        );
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

    #[test]
    fn win32_trackpad_hwheel_swipe_navigates_and_animates_on_native_surface() {
        use std::time::Duration;
        use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

        let mut win = Win32ChromeWindow::new("Petal Swipe Test", 960, 640, false)
            .expect("hidden Win32ChromeWindow should create cleanly");
        let mut model = sample_model(false, true);
        model.can_go_back = true;
        model.can_go_forward = true;
        win.render(&model).expect("render native home");
        win.drain_commands();

        let pack_delta =
            |d: i16| -> WPARAM { usize::from(u16::from_ne_bytes(d.to_ne_bytes())) << 16 };

        // 1. Tiny accidental horizontal jitter stays inside the deadzone without showing the pill.
        unsafe { SendMessageW(win.hwnd, WM_MOUSEHWHEEL, pack_delta(-30), 0) };
        assert!(win.drain_commands().is_empty());
        assert!(!win.state.borrow().native_swipe.is_visible(Instant::now()));

        // 2. Past engagement deadzone, visual swipe pill appears without firing yet.
        unsafe { SendMessageW(win.hwnd, WM_MOUSEHWHEEL, pack_delta(-60), 0) };
        assert!(win.drain_commands().is_empty());
        assert!(win.state.borrow().native_swipe.is_visible(Instant::now()));

        // 3. A simple casual swipe + decaying inertia tail must NOT trigger navigation.
        let mut t = Instant::now();
        {
            let mut st = win.state.borrow_mut();
            st.native_swipe.clear_frames();
            st.native_swipe.locked_until_idle = false;
            st.native_swipe.last_event = None;
            // Active casual flick (~260 logical px) + decaying inertia tail (~140 logical px).
            for d in [-25, -45, -70, -85, -75, -60, -45, -34, -24, -16, -10, -6] {
                t += Duration::from_millis(16);
                let (_, committed) = st.native_swipe.feed_delta(d, true, true, true, t);
                assert_eq!(committed, None, "casual swipe must not instant-commit");
            }
            assert_eq!(
                st.native_swipe.finish_idle(true, t),
                None,
                "casual swipe with inertia tail must cancel rather than navigate"
            );
        }

        // 4. Sustained full-trackpad drag commits GoBack once past the full over-pull threshold.
        {
            let mut st = win.state.borrow_mut();
            st.native_swipe.clear_frames();
            st.native_swipe.locked_until_idle = false;
            st.native_swipe.last_event = None;
            let mut committed_dir = None;
            for _ in 0..24 {
                t += Duration::from_millis(16);
                let (_, committed) = st.native_swipe.feed_delta(-42, true, true, true, t);
                if committed.is_some() {
                    committed_dir = committed;
                    break;
                }
            }
            assert_eq!(committed_dir, Some(false));

            // 5. Leftover inertia events right after commit are ignored until unlock gap elapses.
            t += Duration::from_millis(16);
            let (engaged, committed) = st.native_swipe.feed_delta(-60, true, true, true, t);
            assert!(!engaged);
            assert_eq!(committed, None);
        }

        // 6. Full-trackpad drag reaching threshold commits GoForward on idle release.
        {
            let mut st = win.state.borrow_mut();
            st.native_swipe.clear_frames();
            st.native_swipe.locked_until_idle = false;
            st.native_swipe.last_event = None;
            for _ in 0..16 {
                t += Duration::from_millis(16);
                let (_, committed) = st.native_swipe.feed_delta(40, true, true, true, t);
                assert_eq!(committed, None);
            }
            assert_eq!(st.native_swipe.finish_idle(true, t), Some(true));
        }

        // 7. Swiping in a disabled direction is ignored.
        model.can_go_back = false;
        win.render(&model).expect("render without back history");
        win.drain_commands();
        win.state.borrow_mut().native_swipe.clear_frames();
        win.state.borrow_mut().native_swipe.locked_until_idle = false;
        win.state.borrow_mut().native_swipe.last_event = None;
        for _ in 0..4 {
            unsafe { SendMessageW(win.hwnd, WM_MOUSEHWHEEL, pack_delta(-120), 0) };
        }
        assert!(win.drain_commands().is_empty());
        assert!(!win.state.borrow().native_swipe.is_visible(Instant::now()));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn native_home_page_renders_transparent_brand_and_dispatches_speed_dial_quick_access_and_customize()
     {
        use crate::home_layout::{HomeOverlayKind, QuickAccessKind};
        use crate::ntp_state::{AmbientPreset, MostVisitedSite, NewTabBackground};
        use windows_sys::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, RGBQUAD, SelectObject,
        };

        let mut win = Win32ChromeWindow::new("Petal Home Visual Test", 1280, 800, false)
            .expect("hidden Win32ChromeWindow should create cleanly");
        let mut model = sample_model(false, true);
        model.native_home.pinned_tiles = vec![
            crate::BookmarkTile {
                id: 1,
                title: "Docs & Specs".to_owned(),
                url: "https://docs.example.com".to_owned(),
                accent_rgb: 0x6E_7B_F2,
                favicon_rgba_16x16: None,
            },
            crate::BookmarkTile {
                id: 2,
                title: "Rust".to_owned(),
                url: "https://www.rust-lang.org".to_owned(),
                accent_rgb: 0xF5_9E_0B,
                favicon_rgba_16x16: None,
            },
        ];
        model.native_home.ntp_prefs.show_most_visited = true;
        model.native_home.most_visited = vec![MostVisitedSite {
            title: "Wikipedia".to_owned(),
            url: "https://en.wikipedia.org/".to_owned(),
            host: "en.wikipedia.org".to_owned(),
            visit_count: 14,
            favicon_rgba_16x16: None,
        }];
        win.render(&model).expect("render native new tab");
        win.drain_commands();

        // Render the native New Tab surface into an off-screen 32bpp DIB and verify zero white logo box.
        let (w, h, top) = (1280_i32, 800_i32, 72_i32);
        unsafe {
            let mem_dc = CreateCompatibleDC(ptr::null_mut());
            assert!(!mem_dc.is_null());
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
                    biWidth: w,
                    biHeight: -h,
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
            let bmp = CreateDIBSection(
                mem_dc,
                &raw const bmi,
                DIB_RGB_COLORS,
                &raw mut bits_ptr,
                ptr::null_mut(),
                0,
            );
            assert!(!bmp.is_null() && !bits_ptr.is_null());
            let old = SelectObject(mem_dc, bmp.cast());
            {
                let st = win.state.borrow();
                home_view::paint_native_home_surface_cpu(mem_dc, &st, top, w, h);
            }
            let w_usize = usize::try_from(w).unwrap_or(0);
            let h_usize = usize::try_from(h).unwrap_or(0);
            let pixels = std::slice::from_raw_parts(bits_ptr.cast::<u8>(), w_usize * h_usize * 4);
            // The logo region must contain zero solid white (#FFFFFF) background box pixels.
            let layout = home_view::compute_home_layout(&win.state.borrow(), 72);
            let logo = layout.logo_rect;
            let corner_off = ((logo.y1 + 1) as usize * w_usize + (logo.x1 + 1) as usize) * 4;
            assert_eq!(
                &pixels[corner_off..corner_off + 3],
                &[0x0F, 0x0C, 0x0C],
                "logo corner must be transparent over #0C0C0F obsidian canvas"
            );
            let mut pure_white_in_logo = 0_usize;
            for y in logo.y1..logo.y2 {
                for x in logo.x1..logo.x2 {
                    let off = (y as usize * w_usize + x as usize) * 4;
                    if pixels[off] == 255 && pixels[off + 1] == 255 && pixels[off + 2] == 255 {
                        pure_white_in_logo += 1;
                    }
                }
            }
            assert_eq!(pure_white_in_logo, 0, "no white box pixels in brand lockup");

            SelectObject(mem_dc, old);
            DeleteObject(bmp.cast());
            DeleteDC(mem_dc);
        }

        // Left-click first Speed Dial tile navigates in current tab.
        let layout = home_view::compute_home_layout(&win.state.borrow(), 72);
        {
            let state = win.state.borrow();
            let at = |rect: crate::theme::RectPx| {
                points_at_action(
                    &state,
                    scale_px_for_dpi(rect.center_x(), state.chrome_scale_dpi),
                    scale_px_for_dpi(rect.center_y(), state.chrome_scale_dpi),
                )
            };
            assert!(at(layout.pinned_tiles[0].card_rect));
            assert!(at(layout.pinned_tiles[0].menu_btn_rect));
            assert!(at(layout.add_tile_rect.expect("add shortcut tile")));
            assert!(at(layout.customize_btn));
            assert!(!at(layout.search_rect.expect("search field")));
        }
        let tile0 = layout.pinned_tiles[0].card_rect;
        queue_click(win.hwnd, &win.state, tile0.center_x(), tile0.center_y());
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::Navigate("https://docs.example.com".to_owned())]
        );

        // Middle-click second Speed Dial tile opens in new background tab.
        let tile1 = layout.pinned_tiles[1].card_rect;
        assert!(home_input::handle_home_middle_click(
            &mut win.state.borrow_mut(),
            tile1.center_x(),
            tile1.center_y(),
            72,
        ));
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::OpenUrlInNewTab {
                url: "https://www.rust-lang.org".to_owned(),
                background: true,
            }]
        );

        // Clicking Most Visited pin button emits PinMostVisitedSite.
        let mv_pin = layout.most_visited[0].pin_btn_rect;
        queue_click(win.hwnd, &win.state, mv_pin.center_x(), mv_pin.center_y());
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::PinMostVisitedSite {
                title: "Wikipedia".to_owned(),
                url: "https://en.wikipedia.org/".to_owned(),
            }]
        );

        // Clicking Quick Access "History" emits OpenHistory.
        let hist_pill = layout
            .quick_access
            .iter()
            .find(|s| s.kind == QuickAccessKind::History)
            .expect("history quick access pill")
            .rect;
        queue_click(
            win.hwnd,
            &win.state,
            hist_pill.center_x(),
            hist_pill.center_y(),
        );
        assert_eq!(win.drain_commands(), vec![UiCommand::OpenHistory]);

        // Clicking Customize opens the drawer; selecting an ambient gradient emits UpdateNewTabPrefs.
        queue_click(
            win.hwnd,
            &win.state,
            layout.customize_btn.center_x(),
            layout.customize_btn.center_y(),
        );
        assert_eq!(
            win.state.borrow().home_overlay,
            HomeOverlayKind::CustomizeDrawer
        );
        let drawer_layout = home_view::compute_home_layout(&win.state.borrow(), 72);
        let indigo_swatch = drawer_layout.drawer.bg_ambient_rects[0].1;
        queue_click(
            win.hwnd,
            &win.state,
            indigo_swatch.center_x(),
            indigo_swatch.center_y(),
        );
        let cmds = win.drain_commands();
        assert!(cmds.iter().any(|c| matches!(
            c,
            UiCommand::UpdateNewTabPrefs(p)
                if p.background == NewTabBackground::Ambient(AmbientPreset::MidnightIndigo)
        )));

        // Clicking inert empty space inside the drawer panel keeps it open.
        queue_click(
            win.hwnd,
            &win.state,
            drawer_layout.drawer.panel_rect.x1 + 24,
            drawer_layout.drawer.panel_rect.y1 + 20,
        );
        assert_eq!(
            win.state.borrow().home_overlay,
            HomeOverlayKind::CustomizeDrawer
        );

        // Clicking Reset to defaults restores NewTabPrefs::default() and triggers toast.
        queue_click(
            win.hwnd,
            &win.state,
            drawer_layout.drawer.reset_btn.center_x(),
            drawer_layout.drawer.reset_btn.center_y(),
        );
        let reset_cmds = win.drain_commands();
        assert!(reset_cmds.iter().any(|c| matches!(
            c,
            UiCommand::UpdateNewTabPrefs(p) if *p == crate::NewTabPrefs::default()
        )));
    }

    #[test]
    fn native_home_page_keyboard_navigation_modal_validation_and_undo() {
        use crate::home_layout::{HomeFocusTarget, HomeOverlayKind};
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            VK_DELETE, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_RIGHT,
        };

        let mut win = Win32ChromeWindow::new("Petal Home Keyboard Test", 1200, 780, false)
            .expect("hidden Win32ChromeWindow should create cleanly");
        let mut model = sample_model(false, true);
        model.native_home.pinned_tiles = vec![
            crate::BookmarkTile {
                id: 1,
                title: "GitHub".to_owned(),
                url: "https://github.com".to_owned(),
                accent_rgb: 0x6E_7B_F2,
                favicon_rgba_16x16: None,
            },
            crate::BookmarkTile {
                id: 2,
                title: "MDN".to_owned(),
                url: "https://developer.mozilla.org".to_owned(),
                accent_rgb: 0x34_D3_99,
                favicon_rgba_16x16: None,
            },
        ];
        win.render(&model).expect("render native new tab");
        win.drain_commands();

        // Down arrow enters New Tab focus (SearchBox -> PinnedTile(0)), Right moves to PinnedTile(1), Enter navigates.
        assert!(home_input::handle_home_keydown(
            win.hwnd, &win.state, VK_DOWN, false, false, false
        ));
        if win.state.borrow().home_focus == Some(HomeFocusTarget::SearchBox) {
            assert!(home_input::handle_home_keydown(
                win.hwnd, &win.state, VK_DOWN, false, false, false
            ));
        }
        assert_eq!(
            win.state.borrow().home_focus,
            Some(HomeFocusTarget::PinnedTile(0))
        );
        assert!(home_input::handle_home_keydown(
            win.hwnd, &win.state, VK_RIGHT, false, false, false
        ));
        assert_eq!(
            win.state.borrow().home_focus,
            Some(HomeFocusTarget::PinnedTile(1))
        );
        assert!(home_input::handle_home_keydown(
            win.hwnd, &win.state, VK_RETURN, false, false, false
        ));
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::Navigate(
                "https://developer.mozilla.org".to_owned()
            )]
        );

        // Delete on focused tile emits RemoveSpeedDialTile; Ctrl+Z emits UndoRemoveSpeedDialTile.
        assert!(home_input::handle_home_keydown(
            win.hwnd, &win.state, VK_DELETE, false, false, false
        ));
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::RemoveSpeedDialTile(1)]
        );
        assert!(home_input::handle_home_keydown(
            win.hwnd, &win.state, 0x5A, true, false, false
        ));
        assert_eq!(
            win.drain_commands(),
            vec![UiCommand::UndoRemoveSpeedDialTile]
        );

        // Clicking "+ Add shortcut" opens modal; Escape closes it cleanly.
        let layout = home_view::compute_home_layout(&win.state.borrow(), 72);
        let add_card = layout.add_tile_rect.expect("add shortcut card visible");
        queue_click(
            win.hwnd,
            &win.state,
            add_card.center_x(),
            add_card.center_y(),
        );
        assert_eq!(
            win.state.borrow().home_overlay,
            HomeOverlayKind::ShortcutModal
        );
        // Submitting with empty URL fails validation and keeps modal open with error.
        home_input::submit_shortcut_modal(win.hwnd, &win.state);
        assert_eq!(
            win.state.borrow().home_overlay,
            HomeOverlayKind::ShortcutModal
        );
        assert!(win.state.borrow().shortcut_modal.error.is_some());

        // Escape dismisses the modal.
        assert!(home_input::handle_home_keydown(
            win.hwnd, &win.state, VK_ESCAPE, false, false, false
        ));
        assert_eq!(win.state.borrow().home_overlay, HomeOverlayKind::None);
    }
}
