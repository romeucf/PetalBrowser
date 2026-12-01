use super::{
    DESKTOP_CHROME_SCALE_DPI, SharedWindowState, Win32ChromeWindow, chrome_logical_width,
    scale_px_for_dpi, to_i32, translate_accelerator,
};
use crate::CHROME_STRIP_HEIGHT_PX;
use crate::theme::ChromeGeometry;
use crate::{NativeWindowChrome, UiCommand, UiError};
use std::{
    cell::RefCell,
    ptr,
    rc::{Rc, Weak},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    UI::{
        Input::KeyboardAndMouse::{
            GetFocus, GetKeyState, SetFocus, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_SHIFT,
        },
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            CreateWindowExW, DispatchMessageW, ES_AUTOHSCROLL, GetClientRect, GetMessageW,
            GetParent, GetWindowTextLengthW, GetWindowTextW, MSG, MoveWindow, PostMessageW,
            SendMessageW, SetWindowTextW, TranslateMessage, WM_CAPTURECHANGED, WM_CHAR, WM_KEYDOWN,
            WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_PASTE, WM_SETFONT, WM_SYSKEYDOWN,
            WS_CHILD, WS_VISIBLE,
        },
    },
};

const EM_GETSEL: u32 = 0x00B0;
const EM_SETSEL: u32 = 0x00B1;
const EM_SETCUEBANNER: u32 = 0x1501;

thread_local! {
    static SELECT_ALL_ON_LBUTTONUP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}
/// Reuses the launching terminal for explicit command-line invocations, when available.
pub fn attach_parent_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

    // SAFETY: The Win32 call attaches this process to an existing console if there is one.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

fn address_bounds(width_px: u32) -> (i32, i32, i32, i32) {
    let logical_width = chrome_logical_width(width_px, DESKTOP_CHROME_SCALE_DPI);
    let edit = ChromeGeometry::compute(logical_width, false).omnibox_edit_rect;
    let scale =
        |value| to_i32(scale_px_for_dpi(value, DESKTOP_CHROME_SCALE_DPI)).unwrap_or_default();
    let x = scale(edit.x1);
    let y = scale(edit.y1);
    (x, y, scale(edit.x2) - x, scale(edit.y2) - y)
}

/// Interactive Win32 window with a native single-line dark omnibox editor.
pub struct DesktopChrome {
    /// CPU-rendered tabs and native child content surface.
    pub window: Win32ChromeWindow,
    edit: HWND,
    address: String,
    timer: usize,
    pressure: windows_sys::Win32::Foundation::HANDLE,
}
impl DesktopChrome {
    /// Creates the frameless window and its borderless dark omnibox editor on the current thread.
    pub fn open() -> Result<Self, UiError> {
        let window = Win32ChromeWindow::new_with_chrome_scale(
            "Petal Browser",
            1100,
            760,
            true,
            DESKTOP_CHROME_SCALE_DPI,
        )?;
        let (edit_x, edit_y, edit_w, edit_h) = address_bounds(1100);

        let edit = unsafe {
            CreateWindowExW(
                0,
                wide("EDIT").as_ptr(),
                ptr::null(),
                WS_VISIBLE | WS_CHILD | u32::try_from(ES_AUTOHSCROLL).unwrap_or(128),
                edit_x,
                edit_y,
                edit_w,
                edit_h,
                window.hwnd,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        if edit.is_null() {
            return Err(UiError::WindowCreationFailed(
                std::io::Error::last_os_error().to_string(),
            ));
        }

        {
            let mut state = window.state.borrow_mut();
            state.omnibox_hwnd = edit;
            state.ensure_fonts_and_brushes();
            let font = state.ui_font;
            drop(state);
            if !font.is_null() {
                unsafe {
                    SendMessageW(edit, WM_SETFONT, font as usize, 1);
                }
            }
        }
        let cue = wide("Search or enter address");
        unsafe {
            SendMessageW(edit, EM_SETCUEBANNER, 1, cue.as_ptr() as isize);
        }

        // The window owns the state for the entire lifetime of the child address editor.
        if unsafe {
            SetWindowSubclass(
                edit,
                Some(address_proc),
                1,
                Rc::as_ptr(&window.state) as usize,
            )
        } == 0
        {
            return Err(UiError::WindowCreationFailed(
                std::io::Error::last_os_error().to_string(),
            ));
        }
        let desktop = Self {
            window,
            edit,
            address: String::new(),
            timer: 0,
            pressure: unsafe {
                windows_sys::Win32::System::Memory::CreateMemoryResourceNotification(
                    windows_sys::Win32::System::Memory::LowMemoryResourceNotification,
                )
            },
        };
        desktop.focus_address();
        Ok(desktop)
    }
    /// Forwards supported browser shortcuts when keyboard focus belongs to web content.
    pub fn shortcut_sink(&self) -> impl Fn(u16) -> bool + 'static {
        let state = std::rc::Rc::downgrade(&self.window.state);
        let hwnd = self.window.hwnd;
        move |key| {
            let handled = queue_shortcut(&state, key);
            if handled {
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd, 0, 0, 0);
                }
            }
            handled
        }
    }
    /// Moves focus to the address editor and selects its contents.
    pub fn focus_address(&self) {
        if self.window.is_fullscreen() {
            unsafe {
                SetFocus(self.window.hwnd);
            }
            return;
        }
        unsafe {
            SetFocus(self.edit);
            SendMessageW(self.edit, EM_SETSEL, 0, -1);
        }
    }
    /// Toggles borderless full-screen mode on the underlying Win32 window.
    pub fn set_fullscreen(&mut self, fullscreen: bool) -> Result<(), UiError> {
        self.window.set_fullscreen(fullscreen)?;
        if !fullscreen {
            self.resize()?;
        }
        Ok(())
    }
    /// Returns whether the window is currently in borderless full-screen mode.
    pub fn is_fullscreen(&self) -> bool {
        self.window.is_fullscreen()
    }
    /// Updates the editor only when the displayed navigation changes.
    pub fn set_address(&mut self, value: &str) {
        if self.address != value {
            unsafe {
                SetWindowTextW(self.edit, wide(value).as_ptr());
            }
            self.address = value.into();
        }
    }
    /// Arm a coarse timer only while background web controllers need maintenance.
    pub fn monitor_background(&mut self, enabled: bool) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};
        unsafe {
            if enabled && self.timer == 0 {
                self.timer = SetTimer(self.window.hwnd, 0x5045, 15000, None);
            }
            if !enabled && self.timer != 0 {
                KillTimer(self.window.hwnd, self.timer);
                self.timer = 0;
            }
        }
    }
    /// Reports the low-memory notification state without a worker thread.
    pub fn low_memory(&self) -> bool {
        let mut low = 0;
        !self.pressure.is_null()
            && unsafe {
                windows_sys::Win32::System::Memory::QueryMemoryResourceNotification(
                    self.pressure,
                    &raw mut low,
                )
            } != 0
            && low != 0
    }
    /// Whether Windows has minimized the Petal window.
    pub fn minimized(&self) -> bool {
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(self.window.hwnd) != 0 }
    }
    /// Return reclaimable working-set pages when the window goes idle.
    pub fn trim_working_set(&self) {
        unsafe {
            windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
            );
        }
    }
    /// Updates layout after a client-size change.
    pub fn resize(&mut self) -> Result<(), UiError> {
        let mut r: RECT = unsafe { std::mem::zeroed() };
        unsafe {
            GetClientRect(self.window.hwnd, &raw mut r);
        }
        if self.window.is_fullscreen() {
            if r.right <= 0 || r.bottom <= 0 {
                return Ok(());
            }
            return self
                .window
                .set_viewport_size(r.right.unsigned_abs(), r.bottom.unsigned_abs());
        }
        if r.right <= 0
            || r.bottom
                < to_i32(scale_px_for_dpi(
                    CHROME_STRIP_HEIGHT_PX,
                    DESKTOP_CHROME_SCALE_DPI,
                ))?
        {
            return Ok(());
        }
        let width_px = r.right.unsigned_abs();
        let (x, y, width, height) = address_bounds(width_px);
        unsafe { MoveWindow(self.edit, x, y, width, height, 1) };
        self.window
            .set_viewport_size(width_px, r.bottom.unsigned_abs())
    }
    /// Reports an address edit made by the user since the previous dispatch.
    pub fn take_address_edit(&self) -> bool {
        std::mem::take(&mut self.window.state.borrow_mut().address_edited)
    }

    /// Blocks for one message and translates native editor submissions into chrome commands.
    pub fn dispatch(&mut self) -> Result<bool, UiError> {
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        unsafe {
            match GetMessageW(&raw mut msg, ptr::null_mut(), 0, 0) {
                -1 => {
                    return Err(UiError::BackendUnavailable(
                        std::io::Error::last_os_error().to_string(),
                    ));
                }
                0 => return Ok(false),
                _ => {}
            }
            if self.timer != 0
                && msg.hwnd == self.window.hwnd
                && msg.message == windows_sys::Win32::UI::WindowsAndMessaging::WM_TIMER
                && msg.wParam == self.timer
            {
                self.window
                    .state
                    .borrow_mut()
                    .commands
                    .push_back(UiCommand::ReclaimIdle);
                return Ok(true);
            }
            if msg.hwnd == self.edit
                && matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN)
                && u16::try_from(msg.wParam).is_ok_and(self.shortcut_sink())
            {
                return Ok(true);
            }
            TranslateMessage(&raw const msg);
            DispatchMessageW(&raw const msg);
        }
        Ok(true)
    }
}
impl Drop for DesktopChrome {
    fn drop(&mut self) {
        self.window.state.borrow_mut().omnibox_hwnd = ptr::null_mut();
        unsafe {
            RemoveWindowSubclass(self.edit, Some(address_proc), 1);
        }
        self.monitor_background(false);
        if !self.pressure.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.pressure);
            }
        }
    }
}
// This native message handler also runs when WebView2 pumps messages during a COM wait.
unsafe extern "system" fn address_proc(
    edit: HWND,
    message: u32,
    key: WPARAM,
    flags: LPARAM,
    _: usize,
    state_ptr: usize,
) -> LRESULT {
    if message == WM_LBUTTONDOWN {
        let was_focused = unsafe { GetFocus() == edit };
        SELECT_ALL_ON_LBUTTONUP.set(!was_focused);
        return unsafe { DefSubclassProc(edit, message, key, flags) };
    }
    if message == WM_LBUTTONUP {
        let result = unsafe { DefSubclassProc(edit, message, key, flags) };
        if SELECT_ALL_ON_LBUTTONUP.replace(false) {
            let (mut start, mut end) = (0_u32, 0_u32);
            unsafe {
                SendMessageW(
                    edit,
                    EM_GETSEL,
                    (&raw mut start) as usize,
                    (&raw mut end) as isize,
                );
                if start == end {
                    SendMessageW(edit, EM_SETSEL, 0, -1);
                }
            }
        }
        return result;
    }
    if matches!(message, WM_CAPTURECHANGED | WM_KILLFOCUS) {
        SELECT_ALL_ON_LBUTTONUP.set(false);
    }
    if message == WM_KEYDOWN && key == 13 {
        // SAFETY: The subclass is removed before the owning window releases this Rc.
        unsafe {
            let capacity = usize::try_from(GetWindowTextLengthW(edit)).unwrap_or_default() + 1;
            let mut text = vec![0; capacity];
            let len = GetWindowTextW(
                edit,
                text.as_mut_ptr(),
                i32::try_from(capacity).unwrap_or(i32::MAX),
            );
            let state = &*(state_ptr as *const RefCell<SharedWindowState>);
            state
                .borrow_mut()
                .commands
                .push_back(UiCommand::Navigate(String::from_utf16_lossy(
                    &text[..len.unsigned_abs() as usize],
                )));
            PostMessageW(edit, 0, 0, 0);
        }
        return 0;
    }
    if message == WM_KEYDOWN
        && key == usize::from(b'A')
        && unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0
    {
        unsafe {
            SendMessageW(edit, EM_SETSEL, 0, -1);
        }
        return 0;
    }
    if message == WM_KEYDOWN && key == usize::from(VK_ESCAPE) {
        unsafe {
            let parent = GetParent(edit);
            if !parent.is_null() {
                SetFocus(parent);
            }
        }
        return 0;
    }
    if key == 13 && message == WM_CHAR {
        return 0;
    }
    // SAFETY: The arguments are unchanged from the native subclass callback.
    if message == WM_PASTE || (message == WM_CHAR && key >= 0x20) {
        // SAFETY: The subclass is removed before the owning window releases this Rc.
        unsafe { &*(state_ptr as *const RefCell<SharedWindowState>) }
            .borrow_mut()
            .address_edited = true;
    }
    unsafe { DefSubclassProc(edit, message, key, flags) }
}

fn queue_shortcut(state: &Weak<RefCell<SharedWindowState>>, key: u16) -> bool {
    let Some(state) = state.upgrade() else {
        return false;
    };
    let (ctrl, shift, alt) = unsafe {
        (
            GetKeyState(i32::from(VK_CONTROL)) < 0,
            GetKeyState(i32::from(VK_SHIFT)) < 0,
            GetKeyState(i32::from(VK_MENU)) < 0,
        )
    };
    let mut state = state.borrow_mut();
    let Some(cmd) = translate_accelerator(key, ctrl, shift, alt, state.active_tab) else {
        return false;
    };
    state.commands.push_back(cmd);
    true
}
