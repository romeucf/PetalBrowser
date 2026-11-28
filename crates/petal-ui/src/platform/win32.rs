//! Win32 CPU-only GDI/DIB chrome surface and child `WebContents` container `HWND`.
//!
//! Renders the 72 px (or 98 px with bookmarks bar) top chrome strip and optional
//! zero-renderer native Home/Bookmarks surface using pure CPU `CreateDIBSection` +
//! `BitBlt` with zero GPU, Direct3D, Vulkan, OpenGL, `wgpu`, or `WebView` contexts.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr;
use std::rc::Rc;
use std::sync::Once;

use petal_core::{ReloadMode, TabId, ThreadAffinityGuard};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection,
    CreatePen, CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, DrawFocusRect, DrawTextW,
    EndPaint, FillRect, HBITMAP, HDC, HGDIOBJ, InvalidateRect, LineTo, MoveToEx, PAINTSTRUCT,
    PS_SOLID, RGBQUAD, SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Accessibility::NotifyWinEvent;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, SetFocus, VK_ADD, VK_CONTROL, VK_ESCAPE, VK_F5, VK_F6, VK_F12, VK_MENU,
    VK_NUMPAD0, VK_OEM_MINUS, VK_OEM_PLUS, VK_SHIFT, VK_SUBTRACT, VK_TAB,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, EVENT_OBJECT_SHOW,
    GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW, LoadCursorW, MoveWindow, OBJID_CLIENT,
    PostMessageW, RegisterClassExW, SW_HIDE, SW_SHOW, SetWindowLongPtrW, ShowWindow, WM_APP,
    WM_DESTROY, WM_GETOBJECT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONUP, WM_PAINT, WM_SETFOCUS,
    WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use crate::NativeWindowChrome;
use crate::accessibility::{LazyAccessibilityBridge, Snapshot, sync_web_request};
use crate::focus::{FocusKey, FocusMove, FocusRing, FocusTarget};
use crate::model::{
    AudioState, BOOKMARKS_BAR_HEIGHT_PX, CHROME_STRIP_HEIGHT_PX, ChromeViewModel,
    NativeSurfaceHandle, TabStripItem, UiCommand, UiError,
};
use crate::tab_strip::{TabStripHit, TabStripLayout, VirtualizedTabStrip};

const DEFAULT_DPI: u32 = 96;
const INSTALL_ACCESSKIT: u32 = WM_APP + 1;
const UIA_ROOT_OBJECT: i32 = -25;
const DT_SINGLELINE_VCENTER: u32 = 0x0000_0024;
const DT_LEFT_ELLIPSIS: u32 = 0x0000_8024;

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

/// Shared per-window state accessed from both `Win32ChromeWindow` and `wnd_proc`
/// strictly on the owning UI thread.
struct SharedWindowState {
    commands: VecDeque<UiCommand>,
    last_layout: Option<TabStripLayout>,
    active_tab: Option<TabId>,
    content_hwnd: HWND,
    focus: FocusRing,
    access: LazyAccessibilityBridge,
    requested_web_tree: Option<TabId>,
    strip_dc: HDC,
    strip_bitmap: HBITMAP,
    strip_old_bitmap: HGDIOBJ,
    last_bitmap_delete_ok: bool,
    strip_width_px: u32,
    strip_height_px: u32,
    client_width_px: u32,
    client_height_px: u32,
    showing_native_home: bool,
    native_home_search: String,
    native_home_tile_count: usize,
    native_home_show_bookmarks: bool,
}

impl SharedWindowState {
    fn new(width_px: u32, height_px: u32) -> Self {
        Self {
            commands: VecDeque::new(),
            last_layout: None,
            active_tab: None,
            content_hwnd: ptr::null_mut(),
            focus: FocusRing::default(),
            access: LazyAccessibilityBridge::default(),
            requested_web_tree: None,
            strip_dc: ptr::null_mut(),
            strip_bitmap: ptr::null_mut(),
            strip_old_bitmap: ptr::null_mut(),
            last_bitmap_delete_ok: true,
            strip_width_px: width_px,
            strip_height_px: CHROME_STRIP_HEIGHT_PX,
            client_width_px: width_px,
            client_height_px: height_px,
            showing_native_home: false,
            native_home_search: String::new(),
            native_home_tile_count: 0,
            native_home_show_bookmarks: false,
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            ring: self.focus,
            width: self.client_width_px,
            height: self.client_height_px,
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
    /// Creates a new Win32 CPU-rendered chrome window and child `WebContents` container `HWND`
    /// bound to the current UI thread.
    ///
    /// Pass `visible = false` for headless/automated tests.
    pub fn new(title: &str, width_px: u32, height_px: u32, visible: bool) -> Result<Self, UiError> {
        if width_px == 0 || height_px < CHROME_STRIP_HEIGHT_PX {
            return Err(UiError::InvalidGeometry(format!(
                "viewport {width_px}x{height_px} must be >= 1x{CHROME_STRIP_HEIGHT_PX}"
            )));
        }
        let w_i32 = to_i32(width_px)?;
        let h_i32 = to_i32(height_px)?;

        ensure_window_class()?;

        let state = Rc::new(RefCell::new(SharedWindowState::new(width_px, height_px)));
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

        // SAFETY: `hwnd` is a valid window created on this thread.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_raw as isize);
        }

        let content_h = to_i32(height_px.saturating_sub(CHROME_STRIP_HEIGHT_PX))?;
        let strip_h = to_i32(CHROME_STRIP_HEIGHT_PX)?;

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
        let hit = state
            .last_layout
            .as_ref()
            .and_then(|layout| VirtualizedTabStrip::new().hit_test(layout, x_px, y_px));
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
    }

    fn paint_strip_to_dib(&mut self, model: &ChromeViewModel, layout: &TabStripLayout) {
        let strip_h = model.chrome_height_px();
        let dc = self.state.borrow().strip_dc;
        if dc.is_null() {
            return;
        }

        let w_i32 = to_i32(self.width_px).unwrap_or(0);
        let h_i32 = to_i32(strip_h).unwrap_or(0);

        // Background fill for the 72 px (or 98 px) top chrome strip.
        fill_solid_rect(dc, 0, 0, w_i32, h_i32, rgb(0x1E, 0x20, 0x28));
        // Toolbar row background (y = 36..72).
        fill_solid_rect(dc, 0, 36, w_i32, 72, rgb(0x28, 0x2B, 0x36));

        // Paint group pills.
        for pill in &layout.visible_group_pills {
            let color = model
                .groups
                .iter()
                .find(|g| g.id == pill.group_id)
                .map_or(0x4B_55_63, |g| g.color_rgb);
            let x1 = to_i32(pill.x_px).unwrap_or(0);
            let x2 = to_i32(pill.x_px.saturating_add(pill.width_px)).unwrap_or(x1);
            fill_solid_rect(dc, x1 + 2, 6, x2 - 2, 30, color_from_u32(color));
            let label = model
                .groups
                .iter()
                .find(|g| g.id == pill.group_id)
                .map_or("Group", |g| g.label.as_str());
            draw_text_line(dc, label, x1 + 8, 6, x2 - 6, 30, rgb(0xFF, 0xFF, 0xFF));
        }

        // Paint visible tab slots (O(visible_count)).
        for slot in &layout.visible_tabs {
            let x1 = to_i32(slot.x_px).unwrap_or(0);
            let x2 = to_i32(slot.x_px.saturating_add(slot.width_px)).unwrap_or(x1);
            let bg = if slot.is_active {
                rgb(0x28, 0x2B, 0x36)
            } else {
                rgb(0x22, 0x25, 0x2E)
            };
            fill_solid_rect(dc, x1 + 1, 4, x2 - 1, 36, bg);

            if let Some(tab) = model.tabs.get(slot.tab_index) {
                self.paint_tab_favicon(tab, slot.x_px.saturating_add(8), 10, strip_h);
                if !slot.is_pinned {
                    let text_left = x1
                        + if tab.favicon_rgba_16x16.is_some() {
                            28
                        } else {
                            10
                        };
                    let text_right = (x2 - 22).max(text_left);
                    let fg = if slot.is_active {
                        rgb(0xF3, 0xF4, 0xF6)
                    } else {
                        rgb(0x9C, 0xA3, 0xAF)
                    };
                    draw_text_line(dc, &tab.title, text_left, 4, text_right, 34, fg);
                    if slot.width_px >= 48 {
                        draw_text_line(dc, "x", x2 - 16, 4, x2 - 4, 34, rgb(0x9C, 0xA3, 0xAF));
                    }
                    if slot.audio_state != AudioState::Silent && slot.width_px >= 64 {
                        let badge = match slot.audio_state {
                            AudioState::Playing => "A",
                            AudioState::Muted => "M",
                            AudioState::Silent => "",
                        };
                        draw_text_line(dc, badge, x1 + 6, 4, x1 + 20, 34, rgb(0x93, 0xC5, 0xFD));
                    }
                }
            }
        }

        // Paint trailing '+' new-tab button.
        let new_tab_x = to_i32(self.width_px.saturating_sub(32)).unwrap_or(0);
        draw_text_line(
            dc,
            "+",
            new_tab_x + 8,
            4,
            w_i32 - 4,
            34,
            rgb(0xD1, 0xD5, 0xDB),
        );

        paint_toolbar_and_bookmarks(dc, w_i32, h_i32, model);
    }

    fn paint_tab_favicon(&self, tab: &TabStripItem, dst_x: u32, dst_y: u32, strip_h: u32) {
        let Some(ref rgba) = tab.favicon_rgba_16x16 else {
            return;
        };
        if self.dib_bits.is_null() {
            return;
        }
        let stride = self.width_px as usize;
        for row in 0_u32..16 {
            let py = dst_y + row;
            if py >= strip_h {
                break;
            }
            for col in 0_u32..16 {
                let px = dst_x + col;
                if px >= self.width_px {
                    break;
                }
                let src_idx = ((row * 16 + col) * 4) as usize;
                let r = rgba[src_idx];
                let g = rgba[src_idx + 1];
                let b = rgba[src_idx + 2];
                let a = rgba[src_idx + 3];
                if a == 0 {
                    continue;
                }
                let dst_idx = (py as usize * stride + px as usize) * 4;
                if dst_idx + 3 < self.dib_bytes {
                    // SAFETY: `dst_idx + 3 < self.dib_bytes` guarantees in-bounds write to top-down BGRA DIB.
                    unsafe {
                        *self.dib_bits.add(dst_idx) = b;
                        *self.dib_bits.add(dst_idx + 1) = g;
                        *self.dib_bits.add(dst_idx + 2) = r;
                        *self.dib_bits.add(dst_idx + 3) = a;
                    }
                }
            }
        }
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
        if width_px == 0 || height_px < CHROME_STRIP_HEIGHT_PX {
            return Err(UiError::InvalidGeometry(format!(
                "viewport {width_px}x{height_px} must be >= 1x{CHROME_STRIP_HEIGHT_PX}"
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
        }
        self.sync_child_container(self.last_show_bookmarks_bar, self.last_showing_native_home);
        Ok(())
    }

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

        let layout = VirtualizedTabStrip::compute_layout(
            self.width_px,
            model.scroll_offset_px,
            &model.tabs,
            &model.groups,
        );

        let active_tab = model.tabs.iter().find(|t| t.is_active).map(|t| t.id);
        let events = {
            let mut state = self.state.borrow_mut();
            state.last_layout = Some(layout.clone());
            state.active_tab = active_tab;
            state.showing_native_home = model.showing_native_home;
            state
                .native_home_search
                .clone_from(&model.native_home.search_query);
            state.native_home_tile_count = model.native_home.pinned_tiles.len();
            state.native_home_show_bookmarks = model.native_home.show_bookmarks_view;
            state.focus.configure(
                model.show_bookmarks_bar,
                active_tab.is_some() && !model.showing_native_home,
            );
            state.sync_accessibility()
        };
        raise(events);

        self.last_show_bookmarks_bar = model.show_bookmarks_bar;
        self.last_showing_native_home = model.showing_native_home;

        self.paint_strip_to_dib(model, &layout);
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
        let chrome_h = if show_bookmarks_bar {
            CHROME_STRIP_HEIGHT_PX + BOOKMARKS_BAR_HEIGHT_PX
        } else {
            CHROME_STRIP_HEIGHT_PX
        };
        (
            0,
            chrome_h,
            self.width_px,
            self.height_px.saturating_sub(chrome_h),
        )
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
            state.access.deactivate();
            state.release_gdi();
        }

        if !self.content_hwnd.is_null() {
            // SAFETY: `content_hwnd` is a valid child HWND created on this thread.
            unsafe {
                DestroyWindow(self.content_hwnd);
            }
            self.content_hwnd = ptr::null_mut();
        }

        if !self.hwnd.is_null() {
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
/// Covers `Ctrl+T`, `Ctrl+W`, `Ctrl+Shift+T`, `Ctrl+L`, `Ctrl+F`, `Ctrl+P`, `Ctrl+S`,
/// `Ctrl+R`, `Ctrl+Shift+R`, `Ctrl+Plus`/`Ctrl+Minus`/`Ctrl+0`, `F5`, `F12`, and `Shift+Esc`.
pub const fn translate_accelerator(
    vk: u16,
    ctrl: bool,
    shift: bool,
    alt: bool,
    active_tab: Option<TabId>,
) -> Option<UiCommand> {
    if alt {
        return None;
    }

    if ctrl && !shift {
        return match vk {
            0x54 => Some(UiCommand::NewTab),
            0x57 => match active_tab {
                Some(id) => Some(UiCommand::CloseTab(id)),
                None => None,
            },
            0x4C => Some(UiCommand::FocusAddressBar),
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

    if !ctrl && !shift && vk == VK_F12 {
        return Some(UiCommand::ToggleDevTools);
    }

    None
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
                hIcon: ptr::null_mut(),
                hCursor: cursor,
                hbrBackground: ptr::null_mut(),
                lpszMenuName: ptr::null(),
                lpszClassName: CLASS_NAME_UTF16.as_ptr(),
                hIconSm: ptr::null_mut(),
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

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `GWLP_USERDATA` points to `RefCell<SharedWindowState>` while `Win32ChromeWindow` is alive.
    let state_ptr =
        unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<SharedWindowState>;

    if !state_ptr.is_null() {
        // SAFETY: The parent window owns the published Rc on this UI thread.
        let state = unsafe { &*state_ptr };
        if let Some(result) = handle_accessibility_message(hwnd, state, msg, wparam, lparam) {
            return result;
        }
    }

    match msg {
        WM_PAINT => {
            // SAFETY: `PAINTSTRUCT` is a plain C struct; zero-initialization is valid before `BeginPaint`.
            let mut ps: PAINTSTRUCT = unsafe { zeroed() };
            // SAFETY: Standard Win32 `BeginPaint` / `BitBlt` / `EndPaint` double-buffer blit.
            unsafe {
                let hdc = BeginPaint(hwnd, &raw mut ps);
                if !hdc.is_null() && !state_ptr.is_null() {
                    let state = (*state_ptr).borrow();
                    if !state.strip_dc.is_null() {
                        let w = to_i32(state.strip_width_px).unwrap_or(0);
                        let h = to_i32(state.strip_height_px).unwrap_or(0);
                        BitBlt(hdc, 0, 0, w, h, state.strip_dc, 0, 0, SRCCOPY);
                        if GetFocus() == hwnd {
                            let (left, top, right, bottom) = match state.focus.target() {
                                FocusTarget::Tabs => (1, 1, w - 1, 35),
                                FocusTarget::Address => (94, 42, w - 16, 66),
                                FocusTarget::Bookmarks => (1, 73, w - 1, 97),
                                FocusTarget::Web => (0, 0, 0, 0),
                            };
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
                    if state.showing_native_home {
                        paint_native_home_cpu(hdc, &state);
                    }
                }
                EndPaint(hwnd, &raw const ps);
            }
            0
        }
        WM_LBUTTONUP => {
            if !state_ptr.is_null() {
                let x = u32::try_from(lparam & 0xFFFF).unwrap_or(0);
                let y = u32::try_from((lparam >> 16) & 0xFFFF).unwrap_or(0);
                // SAFETY: `state_ptr` is valid on the UI thread.
                let mut state = unsafe { (*state_ptr).borrow_mut() };
                if let Some(hit) = state
                    .last_layout
                    .as_ref()
                    .and_then(|layout| VirtualizedTabStrip::new().hit_test(layout, x, y))
                {
                    state.commands.push_back(command_for_hit(hit));
                }
            }
            0
        }
        WM_KEYDOWN => {
            if !state_ptr.is_null() {
                let vk = u16::try_from(wparam & 0xFFFF).unwrap_or(0);
                // SAFETY: Reading keyboard modifier state on the UI thread.
                let (ctrl, shift, alt) = unsafe {
                    (
                        GetKeyState(i32::from(VK_CONTROL)) < 0,
                        GetKeyState(i32::from(VK_SHIFT)) < 0,
                        GetKeyState(i32::from(VK_MENU)) < 0,
                    )
                };
                // SAFETY: `state_ptr` is valid on the UI thread.
                let state_cell = unsafe { &*state_ptr };
                let mut state = state_cell.borrow_mut();
                if let Some(key) = focus_key(vk, ctrl, shift, alt) {
                    let movement = state.focus.navigate(key);
                    drop(state);
                    if let Some(movement) = movement {
                        apply_focus(hwnd, state_cell, movement);
                        return 0;
                    }
                } else if let Some(cmd) =
                    translate_accelerator(vk, ctrl, shift, alt, state.active_tab)
                {
                    state.commands.push_back(cmd);
                    return 0;
                }
            }
            // SAFETY: Forward unhandled keys to `DefWindowProcW`.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_DESTROY => 0,
        _ => {
            // SAFETY: Default Win32 message handling.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

fn paint_toolbar_and_bookmarks(dc: HDC, w_i32: i32, h_i32: i32, model: &ChromeViewModel) {
    let back_fg = if model.can_go_back {
        rgb(0xE5, 0xE7, 0xEB)
    } else {
        rgb(0x6B, 0x72, 0x80)
    };
    let fwd_fg = if model.can_go_forward {
        rgb(0xE5, 0xE7, 0xEB)
    } else {
        rgb(0x6B, 0x72, 0x80)
    };
    draw_text_line(dc, "<", 10, 40, 32, 68, back_fg);
    draw_text_line(dc, ">", 36, 40, 58, 68, fwd_fg);
    let reload_glyph = if model.is_loading { "X" } else { "R" };
    draw_text_line(dc, reload_glyph, 62, 40, 84, 68, rgb(0xE5, 0xE7, 0xEB));

    let omnibox_right = (w_i32 - 16).max(100);
    fill_solid_rect(dc, 94, 42, omnibox_right, 66, rgb(0x18, 0x1A, 0x20));
    draw_text_line(
        dc,
        &model.address_bar_text,
        102,
        42,
        omnibox_right - 8,
        66,
        rgb(0xE5, 0xE7, 0xEB),
    );

    if model.show_bookmarks_bar {
        fill_solid_rect(dc, 0, 72, w_i32, 98, rgb(0x22, 0x25, 0x2E));
        draw_text_line(dc, "Bookmarks", 12, 74, 160, 96, rgb(0x9C, 0xA3, 0xAF));
    }

    draw_h_line(dc, 0, h_i32 - 1, w_i32, rgb(0x37, 0x41, 0x51));
}

fn paint_native_home_cpu(hdc: HDC, state: &SharedWindowState) {
    let top = to_i32(state.strip_height_px).unwrap_or(72);
    let w = to_i32(state.client_width_px).unwrap_or(800);
    let h = to_i32(state.client_height_px).unwrap_or(600);
    if h <= top {
        return;
    }

    fill_solid_rect(hdc, 0, top, w, h, rgb(0x16, 0x18, 0x1E));
    let heading = if state.native_home_show_bookmarks {
        "Petal Bookmarks (0 Blink Renderers)"
    } else {
        "Petal Home (0 Blink Renderers)"
    };
    draw_text_line(
        hdc,
        heading,
        32,
        top + 24,
        w - 32,
        top + 56,
        rgb(0xF3, 0xF4, 0xF6),
    );
    let summary = format!(
        "Search: \"{}\" | Pinned Tiles: {}",
        state.native_home_search, state.native_home_tile_count
    );
    draw_text_line(
        hdc,
        &summary,
        32,
        top + 64,
        w - 32,
        top + 92,
        rgb(0x9C, 0xA3, 0xAF),
    );
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

const fn color_from_u32(rgb_hex: u32) -> COLORREF {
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

fn draw_h_line(dc: HDC, x1: i32, y: i32, x2: i32, color: COLORREF) {
    // SAFETY: Creating, selecting, and deleting a 1px GDI pen on `dc`.
    unsafe {
        let pen = CreatePen(PS_SOLID, 1, color);
        if !pen.is_null() {
            let old = SelectObject(dc, pen.cast());
            MoveToEx(dc, x1, y, ptr::null_mut());
            LineTo(dc, x2, y);
            SelectObject(dc, old);
            DeleteObject(pen.cast());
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
    use crate::model::{CHROME_WITH_BOOKMARKS_HEIGHT_PX, FAVICON_RGBA_BYTES, TabGroupMeta};
    use crate::native_home::NativeHomeModel;
    use petal_core::TabLifecycleState;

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
            show_bookmarks_bar,
            showing_native_home,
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

        // Hit-test pinned tab body, normal tab mute, normal tab close, and new-tab button.
        assert_eq!(
            win.handle_click_at(20, 20),
            Some(TabStripHit::Tab(TabId::new(1)))
        );
        let normal = layout.visible_tabs.iter().find(|s| !s.is_pinned).unwrap();
        assert_eq!(
            win.handle_click_at(normal.x_px + 10, 16),
            Some(TabStripHit::MuteToggle(TabId::new(2)))
        );
        assert_eq!(
            win.handle_click_at(normal.x_px + normal.width_px - 5, 16),
            Some(TabStripHit::CloseButton(TabId::new(2)))
        );
        assert_eq!(
            win.handle_click_at(790, 16),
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
}
