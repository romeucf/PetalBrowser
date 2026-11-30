use super::{
    SharedWindowState, Win32ChromeWindow, create_segoe_font, to_i32, translate_accelerator,
};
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
            GetKeyState, SetFocus, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_SHIFT,
        },
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            CreateWindowExW, DispatchMessageW, ES_AUTOHSCROLL, GetClientRect, GetMessageW,
            GetParent, GetWindowTextLengthW, GetWindowTextW, MB_ICONERROR, MB_OK, MSG, MessageBoxW,
            MoveWindow, PostMessageW, SendMessageW, SetWindowTextW, TranslateMessage, WM_CHAR,
            WM_KEYDOWN, WM_SETFONT, WM_SYSKEYDOWN, WS_CHILD, WS_VISIBLE,
        },
    },
};

const EM_SETSEL: u32 = 0x00B1;
const EM_SETCUEBANNER: u32 = 0x1501;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}
/// Displays a native error dialog.
pub fn show_error(message: &str) {
    unsafe {
        MessageBoxW(
            ptr::null_mut(),
            wide(message).as_ptr(),
            wide("Petal Browser").as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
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
        let window = Win32ChromeWindow::new("Petal Browser", 1100, 760, true)?;
        let geom = ChromeGeometry::compute(1100, false);
        let er = geom.omnibox_edit_rect;
        let edit_x = to_i32(er.x1).unwrap_or(168);
        let edit_y = to_i32(er.y1).unwrap_or(46);
        let edit_w = to_i32(er.width().max(40)).unwrap_or(780);
        let edit_h = to_i32(er.height().max(16)).unwrap_or(17);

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
            if state.ui_font.is_null() {
                state.ui_font = create_segoe_font(-13);
            }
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
        unsafe {
            SetFocus(self.edit);
            SendMessageW(self.edit, EM_SETSEL, 0, -1);
        }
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
        if r.right <= 0 || r.bottom < 72 {
            return Ok(());
        }
        let width_px = r.right.unsigned_abs();
        let geom = ChromeGeometry::compute(width_px, self.window.last_show_bookmarks_bar);
        let er = geom.omnibox_edit_rect;
        unsafe {
            MoveWindow(
                self.edit,
                to_i32(er.x1).unwrap_or(168),
                to_i32(er.y1).unwrap_or(46),
                to_i32(er.width().max(16)).unwrap_or(16),
                to_i32(er.height().max(16)).unwrap_or(17),
                1,
            );
        }
        self.window
            .set_viewport_size(width_px, r.bottom.unsigned_abs())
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
