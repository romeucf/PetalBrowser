use super::home_input::{close_overlay, submit_shortcut_modal};
use super::home_view::compute_home_layout;
use super::omnibox_popup::{OmniboxPopup, omnibox_anchor_rect};
use super::password_prompt::PasswordPromptPopup;
use super::{
    DESKTOP_CHROME_SCALE_DPI, SharedWindowState, Win32ChromeWindow, chrome_logical_width,
    handle_downloads_key, read_edit_text, scale_px_for_dpi, to_i32, translate_accelerator,
};
use crate::CHROME_STRIP_HEIGHT_PX;
use crate::theme::{ChromeGeometry, RectPx};
use crate::{NativeWindowChrome, OmniboxPopupItem, PasswordPromptModel, UiCommand, UiError};
use std::{
    cell::RefCell,
    ptr,
    rc::{Rc, Weak},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    UI::{
        Input::KeyboardAndMouse::{
            GetFocus, GetKeyState, SetFocus, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_ESCAPE,
            VK_MENU, VK_SHIFT, VK_TAB, VK_UP,
        },
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            CreateWindowExW, DispatchMessageW, ES_AUTOHSCROLL, GetClientRect, GetMessageW,
            GetParent, MSG, MoveWindow, PostMessageW, SendMessageW, SetWindowTextW,
            TranslateMessage, WM_CAPTURECHANGED, WM_CHAR, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN,
            WM_LBUTTONUP, WM_PASTE, WM_SETFONT, WM_SYSKEYDOWN, WS_CHILD, WS_VISIBLE,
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

/// Displays a native error dialog and returns whether the user chose Retry.
pub fn show_launch_error(message: &str, can_retry: bool) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IDRETRY, MB_ICONERROR, MB_OK, MB_RETRYCANCEL, MB_SETFOREGROUND, MessageBoxW,
    };

    let message = wide(message);
    let title = wide("Petal Browser");
    let buttons = if can_retry { MB_RETRYCANCEL } else { MB_OK };
    // SAFETY: Both UTF-16 strings are null-terminated and live until the dialog closes.
    let choice = unsafe {
        MessageBoxW(
            ptr::null_mut(),
            message.as_ptr(),
            title.as_ptr(),
            buttons | MB_ICONERROR | MB_SETFOREGROUND,
        )
    };
    choice == IDRETRY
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

struct ChildEditSpec<'a> {
    bounds: (i32, i32, i32, i32),
    visible: bool,
    font: windows_sys::Win32::Graphics::Gdi::HFONT,
    cue: &'a str,
    subclass_proc: windows_sys::Win32::UI::Shell::SUBCLASSPROC,
    subclass_id: usize,
    subclass_data: usize,
}

unsafe fn create_child_edit(parent: HWND, spec: &ChildEditSpec<'_>) -> Result<HWND, UiError> {
    let style = (if spec.visible { WS_VISIBLE } else { 0 })
        | WS_CHILD
        | u32::try_from(ES_AUTOHSCROLL).unwrap_or(128);
    // SAFETY: Caller supplies live parent HWND, optional UI font, and subclass callback on this UI thread.
    let edit = unsafe {
        CreateWindowExW(
            0,
            wide("EDIT").as_ptr(),
            ptr::null(),
            style,
            spec.bounds.0,
            spec.bounds.1,
            spec.bounds.2,
            spec.bounds.3,
            parent,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
        )
    };
    if edit.is_null() {
        return Err(UiError::WindowCreationFailed(format!(
            "CreateWindowExW failed for the {:?} editor ({})",
            spec.cue,
            std::io::Error::last_os_error()
        )));
    }
    if !spec.font.is_null() {
        unsafe { SendMessageW(edit, WM_SETFONT, spec.font as usize, 1) };
    }
    let cue_wide = wide(spec.cue);
    unsafe { SendMessageW(edit, EM_SETCUEBANNER, 1, cue_wide.as_ptr() as isize) };
    if spec.subclass_proc.is_some()
        && unsafe {
            SetWindowSubclass(
                edit,
                spec.subclass_proc,
                spec.subclass_id,
                spec.subclass_data,
            )
        } == 0
    {
        return Err(UiError::WindowCreationFailed(format!(
            "SetWindowSubclass failed for the {:?} editor",
            spec.cue
        )));
    }
    Ok(edit)
}

struct AddressHookCtx {
    state: Weak<RefCell<SharedWindowState>>,
    popup: Weak<OmniboxPopup>,
}

/// Interactive Win32 window with a native single-line dark omnibox editor.
pub struct DesktopChrome {
    /// CPU-rendered tabs and native child content surface.
    pub window: Win32ChromeWindow,
    edit: HWND,
    history_edit: HWND,
    downloads_edit: HWND,
    home_search_edit: HWND,
    modal_name_edit: HWND,
    modal_url_edit: HWND,
    popup: Rc<OmniboxPopup>,
    password_prompt: PasswordPromptPopup,
    hook_ctx: *mut AddressHookCtx,
    address: String,
    timer: usize,
    pressure: windows_sys::Win32::Foundation::HANDLE,
}
impl DesktopChrome {
    /// Creates the frameless window and its borderless dark omnibox editor on the current thread.
    pub fn open() -> Result<Self, UiError> {
        Self::open_window(true)
    }

    #[allow(clippy::too_many_lines)]
    fn open_window(visible: bool) -> Result<Self, UiError> {
        let window = Win32ChromeWindow::new_with_chrome_scale(
            "Petal Browser",
            1100,
            760,
            visible,
            DESKTOP_CHROME_SCALE_DPI,
        )?;
        let font = {
            let mut state = window.state.borrow_mut();
            state.ensure_fonts_and_brushes();
            state.ui_font
        };
        let popup = Rc::new(OmniboxPopup::new(
            window.hwnd,
            &window.state,
            font,
            DESKTOP_CHROME_SCALE_DPI,
        )?);
        let password_prompt =
            PasswordPromptPopup::new(window.hwnd, &window.state, font, DESKTOP_CHROME_SCALE_DPI)?;
        let hook_ctx = Box::into_raw(Box::new(AddressHookCtx {
            state: Rc::downgrade(&window.state),
            popup: Rc::downgrade(&popup),
        }));
        // SAFETY: `window.hwnd` is live on this thread and `hook_ctx` outlives the subclass.
        let edit = unsafe {
            create_child_edit(
                window.hwnd,
                &ChildEditSpec {
                    bounds: address_bounds(1100),
                    visible: true,
                    font,
                    cue: "Search or enter address",
                    subclass_proc: Some(address_proc),
                    subclass_id: 1,
                    subclass_data: hook_ctx as usize,
                },
            )?
        };
        // SAFETY: `window.hwnd` is live on the current thread.
        let history_edit = unsafe {
            create_child_edit(
                window.hwnd,
                &ChildEditSpec {
                    bounds: (0, 0, 200, 22),
                    visible: false,
                    font,
                    cue: "Search history...",
                    subclass_proc: Some(history_edit_proc),
                    subclass_id: 2,
                    subclass_data: 0,
                },
            )?
        };
        // SAFETY: The parent and font belong to this UI thread.
        let downloads_edit = unsafe {
            create_child_edit(
                window.hwnd,
                &ChildEditSpec {
                    bounds: (0, 0, 320, 22),
                    visible: false,
                    font,
                    cue: "Search downloads by file or site",
                    subclass_proc: None,
                    subclass_id: 0,
                    subclass_data: 0,
                },
            )?
        };
        // SAFETY: `window.hwnd` is live on the current thread and `hook_ctx` outlives subclasses.
        let home_search_edit = unsafe {
            create_child_edit(
                window.hwnd,
                &ChildEditSpec {
                    bounds: (0, 0, 320, 24),
                    visible: false,
                    font,
                    cue: "Search the web or enter URL...",
                    subclass_proc: Some(home_search_edit_proc),
                    subclass_id: 3,
                    subclass_data: hook_ctx as usize,
                },
            )?
        };
        let modal_name_edit = unsafe {
            create_child_edit(
                window.hwnd,
                &ChildEditSpec {
                    bounds: (0, 0, 320, 22),
                    visible: false,
                    font,
                    cue: "e.g., GitHub",
                    subclass_proc: Some(modal_edit_proc),
                    subclass_id: 4,
                    subclass_data: hook_ctx as usize,
                },
            )?
        };
        let modal_url_edit = unsafe {
            create_child_edit(
                window.hwnd,
                &ChildEditSpec {
                    bounds: (0, 0, 320, 22),
                    visible: false,
                    font,
                    cue: "https://example.com",
                    subclass_proc: Some(modal_edit_proc),
                    subclass_id: 5,
                    subclass_data: hook_ctx as usize,
                },
            )?
        };
        {
            let mut state = window.state.borrow_mut();
            state.omnibox_hwnd = edit;
            state.history_search_hwnd = history_edit;
            state.downloads_search_hwnd = downloads_edit;
            state.home_search_hwnd = home_search_edit;
            state.modal_name_hwnd = modal_name_edit;
            state.modal_url_hwnd = modal_url_edit;
        }
        super::default_browser::mark_interactive_window(window.hwnd);
        let desktop = Self {
            window,
            edit,
            history_edit,
            downloads_edit,
            home_search_edit,
            modal_name_edit,
            modal_url_edit,
            popup,
            password_prompt,
            hook_ctx,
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
            let handled = queue_shortcut(&state, hwnd, key);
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
    /// Focuses the native Downloads search field.
    pub fn focus_downloads_search(&self) {
        // SAFETY: This editor is owned by the window on its UI thread.
        unsafe {
            SetFocus(self.downloads_edit);
            SendMessageW(self.downloads_edit, EM_SETSEL, 0, -1);
        }
    }

    /// Confirms permanent removal of the named local file before any disk work is scheduled.
    pub fn confirm_download_deletion(&self, item: &crate::DownloadViewItem) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MessageBoxW,
        };
        let title = wide("Delete file from disk?");
        let message = wide(&format!(
            "Permanently delete {} from this device?\n\n{}\n\nThis also removes it from Downloads.",
            item.filename, item.target_path
        ));
        // SAFETY: The strings are nul-terminated and the modal owner is live.
        unsafe {
            MessageBoxW(
                self.window.hwnd,
                message.as_ptr(),
                title.as_ptr(),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            ) == IDYES
        }
    }

    /// Moves focus to the History page search editor and selects its text.
    pub fn focus_history_search(&self) {
        if self.window.is_fullscreen() {
            return;
        }
        unsafe {
            SetFocus(self.history_edit);
            SendMessageW(self.history_edit, EM_SETSEL, 0, -1);
        }
    }
    /// Toggles borderless full-screen mode on the underlying Win32 window.
    pub fn set_fullscreen(&mut self, fullscreen: bool) -> Result<(), UiError> {
        self.popup.hide();
        self.password_prompt.hide();
        self.window.set_fullscreen(fullscreen)?;
        if !fullscreen {
            self.resize()?;
        }
        Ok(())
    }
    /// Synchronizes the floating "Save password?" / "Update password?" popup with `prompt`.
    pub fn sync_password_prompt(
        &self,
        prompt: Option<&PasswordPromptModel>,
        chrome_top_logical_px: u32,
    ) {
        if self.window.is_fullscreen() || self.minimized() {
            self.password_prompt.hide();
            return;
        }
        self.password_prompt.sync(prompt, chrome_top_logical_px);
    }
    /// Returns whether the window is currently in borderless full-screen mode.
    pub fn is_fullscreen(&self) -> bool {
        self.window.is_fullscreen()
    }
    /// Updates the editor only when the displayed navigation changes.
    pub fn set_address(&mut self, value: &str) {
        if self.address != value {
            self.window.state.borrow_mut().omnibox_programmatic = true;
            unsafe {
                SetWindowTextW(self.edit, wide(value).as_ptr());
            }
            self.window.state.borrow_mut().omnibox_programmatic = false;
            self.address = value.into();
            self.popup.hide();
        }
    }
    /// Applies inline autocomplete suffix (when appropriate) and updates the dropdown popup.
    pub fn set_omnibox_predictions(
        &self,
        typed_query: &str,
        inline_candidate: Option<&str>,
        items: Vec<OmniboxPopupItem>,
        select_first: bool,
    ) {
        let focused = unsafe { GetFocus() == self.edit };
        if !focused || self.window.is_fullscreen() || typed_query.trim().is_empty() {
            self.popup.hide();
            return;
        }
        if let Some(candidate) = inline_candidate
            && read_edit_text(self.edit) == typed_query
            && let Some(suffix) = inline_suffix(typed_query, candidate)
        {
            let completed = format!("{typed_query}{suffix}");
            let start = typed_query.encode_utf16().count();
            apply_programmatic_edit(&self.window.state, self.edit, &completed, Some((start, -1)));
        }
        let logical_w = self.window.state.borrow().chrome_width();
        let geom = ChromeGeometry::compute(logical_w, false);
        let anchor = omnibox_anchor_rect(
            self.window.hwnd,
            geom.omnibox_rect,
            DESKTOP_CHROME_SCALE_DPI,
        );
        self.popup.show(anchor, typed_query, items, select_first);
    }
    /// Anchors and shows local autocomplete predictions beneath the New Tab Hero Search Bar.
    pub fn set_home_search_predictions(&self, typed_query: &str, items: Vec<OmniboxPopupItem>) {
        let focused = unsafe { GetFocus() == self.home_search_edit };
        if !focused
            || self.window.is_fullscreen()
            || typed_query.trim().is_empty()
            || items.is_empty()
        {
            self.popup.hide();
            return;
        }
        let anchor_rect = {
            let state = self.window.state.borrow();
            let chrome_top =
                ChromeGeometry::compute(state.chrome_width(), state.show_bookmarks_bar)
                    .total_height_px;
            let layout = compute_home_layout(&state, chrome_top);
            layout.search_rect.map(|r| {
                RectPx::new(
                    r.x1,
                    r.y1.saturating_sub(state.home_scroll_y),
                    r.x2,
                    r.y2.saturating_sub(state.home_scroll_y),
                )
            })
        };
        let Some(rect) = anchor_rect else {
            self.popup.hide();
            return;
        };
        let anchor = omnibox_anchor_rect(self.window.hwnd, rect, DESKTOP_CHROME_SCALE_DPI);
        self.popup.show(anchor, typed_query, items, false);
    }
    /// Hides the floating omnibox autocomplete popup.
    pub fn hide_omnibox_popup(&self) {
        self.popup.hide();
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
        self.popup.hide();
        self.password_prompt.hide();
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

    /// Restores and brings this top-level window to the foreground.
    pub fn focus_window(&self) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
        };
        // SAFETY: `self.window.hwnd` is a live top-level window on the UI thread.
        unsafe {
            if IsIconic(self.window.hwnd) != 0 {
                ShowWindow(self.window.hwnd, SW_RESTORE);
            }
            SetForegroundWindow(self.window.hwnd);
        }
    }

    /// Blocks for one message and translates native editor submissions into chrome commands.
    pub fn dispatch(&mut self) -> Result<bool, UiError> {
        dispatch_windows(&[self])
    }
}

/// Blocks for one Win32 message across all open [`DesktopChrome`] windows on the UI thread.
pub fn dispatch_windows(chromes: &[&DesktopChrome]) -> Result<bool, UiError> {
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
        for chrome in chromes {
            let clock_editor = chrome.window.state.borrow().home_editor_hwnd;
            if super::home_editor::dispatch_editor(clock_editor, &msg) {
                return Ok(true);
            }
            if chrome.timer != 0
                && msg.hwnd == chrome.window.hwnd
                && msg.message == windows_sys::Win32::UI::WindowsAndMessaging::WM_TIMER
                && msg.wParam == chrome.timer
            {
                chrome
                    .window
                    .state
                    .borrow_mut()
                    .commands
                    .push_back(UiCommand::ReclaimIdle);
                return Ok(true);
            }
            if (msg.hwnd == chrome.edit
                || msg.hwnd == chrome.history_edit
                || msg.hwnd == chrome.downloads_edit
                || msg.hwnd == chrome.home_search_edit)
                && matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN)
                && u16::try_from(msg.wParam).is_ok_and(chrome.shortcut_sink())
            {
                return Ok(true);
            }
        }
        TranslateMessage(&raw const msg);
        DispatchMessageW(&raw const msg);
    }
    Ok(true)
}
impl Drop for DesktopChrome {
    fn drop(&mut self) {
        self.popup.hide();
        {
            let mut state = self.window.state.borrow_mut();
            state.omnibox_hwnd = ptr::null_mut();
            state.history_search_hwnd = ptr::null_mut();
            state.downloads_search_hwnd = ptr::null_mut();
            state.home_search_hwnd = ptr::null_mut();
            state.modal_name_hwnd = ptr::null_mut();
            state.modal_url_hwnd = ptr::null_mut();
        }
        unsafe {
            RemoveWindowSubclass(self.edit, Some(address_proc), 1);
            RemoveWindowSubclass(self.history_edit, Some(history_edit_proc), 2);
            RemoveWindowSubclass(self.home_search_edit, Some(home_search_edit_proc), 3);
            RemoveWindowSubclass(self.modal_name_edit, Some(modal_edit_proc), 4);
            RemoveWindowSubclass(self.modal_url_edit, Some(modal_edit_proc), 5);
            if !self.hook_ctx.is_null() {
                drop(Box::from_raw(self.hook_ctx));
                self.hook_ctx = ptr::null_mut();
            }
        }
        self.monitor_background(false);
        if !self.pressure.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.pressure);
            }
        }
    }
}

fn inline_suffix(typed: &str, candidate: &str) -> Option<String> {
    if typed.is_empty() {
        return None;
    }
    let mut typed_chars = typed.chars();
    let mut cand_indices = candidate.char_indices();
    loop {
        match (typed_chars.next(), cand_indices.next()) {
            (None, Some((byte_idx, _))) => return Some(candidate[byte_idx..].to_owned()),
            (_, None) => return None,
            (Some(t), Some((_, c))) => {
                if !t.to_lowercase().eq(c.to_lowercase()) {
                    return None;
                }
            }
        }
    }
}

fn apply_programmatic_edit(
    state: &RefCell<SharedWindowState>,
    edit: HWND,
    text: &str,
    selection: Option<(usize, isize)>,
) {
    state.borrow_mut().omnibox_programmatic = true;
    // SAFETY: `edit` is a live EDIT control owned by this UI thread.
    unsafe {
        SetWindowTextW(edit, wide(text).as_ptr());
        if let Some((start, end)) = selection {
            SendMessageW(edit, EM_SETSEL, start, end);
        }
    }
    state.borrow_mut().omnibox_programmatic = false;
}

fn submit_omnibox(edit: HWND, ctx: &AddressHookCtx) {
    let Some(state) = ctx.state.upgrade() else {
        return;
    };
    let active_item = ctx.popup.upgrade().and_then(|popup| {
        let chosen = popup.active_item();
        popup.hide();
        chosen
    });
    let cmd = if let Some(item) = active_item {
        UiCommand::SelectOmniboxSuggestion(item)
    } else {
        UiCommand::Navigate(read_edit_text(edit))
    };
    state.borrow_mut().commands.push_back(cmd);
    // SAFETY: Blurs the omnibox to its live parent window and posts a wakeup message.
    unsafe {
        let parent = GetParent(edit);
        if !parent.is_null() {
            SetFocus(parent);
        }
        PostMessageW(edit, 0, 0, 0);
    }
}

// This native message handler also runs when WebView2 pumps messages during a COM wait.
unsafe extern "system" fn address_proc(
    edit: HWND,
    message: u32,
    key: WPARAM,
    flags: LPARAM,
    _: usize,
    ctx_ptr: usize,
) -> LRESULT {
    // SAFETY: `ctx_ptr` stays valid until after `RemoveWindowSubclass` in `DesktopChrome::drop`.
    let ctx = unsafe { &*(ctx_ptr as *const AddressHookCtx) };
    match message {
        WM_LBUTTONDOWN => {
            let was_focused = unsafe { GetFocus() == edit };
            SELECT_ALL_ON_LBUTTONUP.set(!was_focused);
            return unsafe { DefSubclassProc(edit, message, key, flags) };
        }
        WM_LBUTTONUP => {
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
        WM_CAPTURECHANGED => {
            SELECT_ALL_ON_LBUTTONUP.set(false);
        }
        WM_KILLFOCUS => {
            SELECT_ALL_ON_LBUTTONUP.set(false);
            if let Some(popup) = ctx.popup.upgrade() {
                popup.hide();
            }
        }
        WM_KEYDOWN if key == usize::from(VK_BACK) || key == usize::from(VK_DELETE) => {
            if let Some(state) = ctx.state.upgrade() {
                state.borrow_mut().omnibox_allow_inline = false;
            }
        }
        WM_KEYDOWN if key == usize::from(VK_UP) || key == usize::from(VK_DOWN) => {
            if let (Some(popup), Some(state)) = (ctx.popup.upgrade(), ctx.state.upgrade())
                && popup.is_visible()
            {
                let delta = if key == usize::from(VK_UP) { -1 } else { 1 };
                if let Some(replacement) = popup.move_selection(delta) {
                    let utf16_len = replacement.encode_utf16().count();
                    let end = isize::try_from(utf16_len).unwrap_or(isize::MAX);
                    apply_programmatic_edit(&state, edit, &replacement, Some((utf16_len, end)));
                }
                return 0;
            }
        }
        WM_KEYDOWN if key == 13 => {
            submit_omnibox(edit, ctx);
            return 0;
        }
        WM_KEYDOWN
            if key == usize::from(b'A') && unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0 =>
        {
            unsafe { SendMessageW(edit, EM_SETSEL, 0, -1) };
            return 0;
        }
        WM_KEYDOWN if key == usize::from(VK_ESCAPE) => {
            if let Some(popup) = ctx.popup.upgrade()
                && popup.is_visible()
            {
                popup.hide();
                return 0;
            }
            unsafe {
                let parent = GetParent(edit);
                if !parent.is_null() {
                    SetFocus(parent);
                }
            }
            return 0;
        }
        WM_CHAR if key == 13 => return 0,
        WM_PASTE => {
            if let Some(state) = ctx.state.upgrade() {
                let mut st = state.borrow_mut();
                st.address_edited = true;
                st.omnibox_allow_inline = false;
            }
        }
        WM_CHAR if key >= 0x20 => {
            if let Some(state) = ctx.state.upgrade() {
                let mut st = state.borrow_mut();
                st.address_edited = true;
                st.omnibox_allow_inline = true;
            }
        }
        _ => {}
    }
    unsafe { DefSubclassProc(edit, message, key, flags) }
}

unsafe extern "system" fn history_edit_proc(
    edit: HWND,
    message: u32,
    key: WPARAM,
    flags: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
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
            let len = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextLengthW(edit);
            if len > 0 {
                windows_sys::Win32::UI::WindowsAndMessaging::SetWindowTextW(edit, [0_u16].as_ptr());
            } else {
                let parent = GetParent(edit);
                if !parent.is_null() {
                    SetFocus(parent);
                }
            }
        }
        return 0;
    }
    if message == WM_KEYDOWN && key == 0x28 {
        // VK_DOWN moves focus from the search box into the history list.
        unsafe {
            let parent = GetParent(edit);
            if !parent.is_null() {
                SetFocus(parent);
                SendMessageW(parent, WM_KEYDOWN, 0x28, 0);
            }
        }
        return 0;
    }
    unsafe { DefSubclassProc(edit, message, key, flags) }
}

#[allow(clippy::too_many_lines)]
unsafe extern "system" fn home_search_edit_proc(
    edit: HWND,
    message: u32,
    key: WPARAM,
    flags: LPARAM,
    _: usize,
    ctx_ptr: usize,
) -> LRESULT {
    // SAFETY: `ctx_ptr` stays valid until after `RemoveWindowSubclass` in `DesktopChrome::drop`.
    let ctx = unsafe { &*(ctx_ptr as *const AddressHookCtx) };
    match message {
        WM_KILLFOCUS => {
            if let Some(popup) = ctx.popup.upgrade() {
                popup.hide();
            }
        }
        WM_KEYDOWN if key == usize::from(VK_UP) || key == usize::from(VK_DOWN) => {
            if let (Some(popup), Some(state)) = (ctx.popup.upgrade(), ctx.state.upgrade())
                && popup.is_visible()
            {
                let delta = if key == usize::from(VK_UP) { -1 } else { 1 };
                if let Some(replacement) = popup.move_selection(delta) {
                    let utf16_len = replacement.encode_utf16().count();
                    let end = isize::try_from(utf16_len).unwrap_or(isize::MAX);
                    state.borrow_mut().home_search_programmatic = true;
                    unsafe {
                        SetWindowTextW(edit, wide(&replacement).as_ptr());
                        SendMessageW(edit, EM_SETSEL, utf16_len, end);
                    }
                    state.borrow_mut().home_search_programmatic = false;
                }
                return 0;
            }
        }
        WM_KEYDOWN if key == 13 => {
            if let Some(state) = ctx.state.upgrade() {
                let active_item = ctx.popup.upgrade().and_then(|popup| {
                    let chosen = popup.active_item();
                    popup.hide();
                    chosen
                });
                let text = read_edit_text(edit);
                if let Some(item) = active_item {
                    state
                        .borrow_mut()
                        .commands
                        .push_back(UiCommand::SelectOmniboxSuggestion(item));
                } else if !text.trim().is_empty() {
                    state
                        .borrow_mut()
                        .commands
                        .push_back(UiCommand::Navigate(text));
                } else {
                    return 0;
                }
                {
                    let mut st = state.borrow_mut();
                    st.home_search_programmatic = true;
                    st.native_home_search.clear();
                }
                unsafe {
                    SetWindowTextW(edit, wide("").as_ptr());
                    let parent = GetParent(edit);
                    if !parent.is_null() {
                        SetFocus(parent);
                    }
                    PostMessageW(edit, 0, 0, 0);
                }
                state.borrow_mut().home_search_programmatic = false;
            }
            return 0;
        }
        WM_CHAR if key == 13 => return 0,
        WM_KEYDOWN
            if key == usize::from(b'A') && unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0 =>
        {
            unsafe { SendMessageW(edit, EM_SETSEL, 0, -1) };
            return 0;
        }
        WM_KEYDOWN if key == usize::from(VK_ESCAPE) => {
            if let Some(popup) = ctx.popup.upgrade()
                && popup.is_visible()
            {
                popup.hide();
                return 0;
            }
            let current = read_edit_text(edit);
            if !current.is_empty() {
                unsafe { SetWindowTextW(edit, wide("").as_ptr()) };
                return 0;
            }
            unsafe {
                let parent = GetParent(edit);
                if !parent.is_null() {
                    SetFocus(parent);
                }
            }
            return 0;
        }
        WM_KEYDOWN if key == usize::from(VK_TAB) => {
            if let Some(popup) = ctx.popup.upgrade() {
                popup.hide();
            }
            unsafe {
                let parent = GetParent(edit);
                if !parent.is_null() {
                    SetFocus(parent);
                    PostMessageW(parent, WM_KEYDOWN, key, flags);
                }
            }
            return 0;
        }
        _ => {}
    }
    unsafe { DefSubclassProc(edit, message, key, flags) }
}

unsafe extern "system" fn modal_edit_proc(
    edit: HWND,
    message: u32,
    key: WPARAM,
    flags: LPARAM,
    _: usize,
    ctx_ptr: usize,
) -> LRESULT {
    // SAFETY: `ctx_ptr` stays valid until after `RemoveWindowSubclass` in `DesktopChrome::drop`.
    let ctx = unsafe { &*(ctx_ptr as *const AddressHookCtx) };
    match message {
        WM_KEYDOWN if key == 13 => {
            if let Some(state) = ctx.state.upgrade() {
                let parent = unsafe { GetParent(edit) };
                if !parent.is_null() {
                    submit_shortcut_modal(parent, &state);
                }
            }
            return 0;
        }
        WM_CHAR if key == 13 || key == 9 => return 0,
        WM_KEYDOWN if key == usize::from(VK_ESCAPE) => {
            if let Some(state) = ctx.state.upgrade() {
                let parent = unsafe { GetParent(edit) };
                if !parent.is_null() {
                    close_overlay(parent, &state);
                }
            }
            return 0;
        }
        WM_KEYDOWN if key == usize::from(VK_TAB) => {
            if let Some(state) = ctx.state.upgrade() {
                let target = {
                    let st = state.borrow();
                    if edit == st.modal_name_hwnd {
                        st.modal_url_hwnd
                    } else {
                        st.modal_name_hwnd
                    }
                };
                if !target.is_null() {
                    unsafe {
                        SetFocus(target);
                        SendMessageW(target, EM_SETSEL, 0, -1);
                    }
                }
            }
            return 0;
        }
        WM_KEYDOWN
            if key == usize::from(b'A') && unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0 =>
        {
            unsafe { SendMessageW(edit, EM_SETSEL, 0, -1) };
            return 0;
        }
        _ => {}
    }
    unsafe { DefSubclassProc(edit, message, key, flags) }
}

fn queue_shortcut(state: &Weak<RefCell<SharedWindowState>>, hwnd: HWND, key: u16) -> bool {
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
    if super::handle_downloads_command_key(hwnd, &state, key, ctrl, shift, alt) {
        return true;
    }
    // SAFETY: GetFocus only reads the current thread's focus.
    let downloads_search = unsafe { GetFocus() } == state.borrow().downloads_search_hwnd;
    if !ctrl
        && !alt
        && (matches!(key, super::VK_TAB | super::VK_F6)
            || (downloads_search && matches!(key, VK_UP | VK_DOWN)))
        && handle_downloads_key(hwnd, &state, key, shift)
    {
        return true;
    }
    let mut state = state.borrow_mut();
    let Some(cmd) = translate_accelerator(key, ctrl, shift, alt, state.active_tab) else {
        return false;
    };
    state.commands.push_back(cmd);
    true
}

#[cfg(test)]
mod tests {
    use super::{
        DesktopChrome, NativeWindowChrome, SetWindowTextW, inline_suffix, read_edit_text, wide,
    };
    use crate::ChromeViewModel;

    #[test]
    fn shortcut_dialog_editors_align_with_painted_fields() {
        let mut desktop = DesktopChrome::open_window(false).expect("create desktop chrome");
        let mut model = ChromeViewModel {
            showing_native_home: true,
            ..Default::default()
        };
        for (width, height, bookmarks_bar) in [(1100, 760, false), (920, 600, true)] {
            desktop
                .window
                .set_viewport_size(width, height)
                .expect("resize desktop");
            model.show_bookmarks_bar = bookmarks_bar;
            desktop.window.render(&model).expect("render Home");

            let scale = |value| {
                super::to_i32(super::scale_px_for_dpi(
                    value,
                    super::DESKTOP_CHROME_SCALE_DPI,
                ))
                .expect("physical coordinates")
            };
            let chrome_top = model.chrome_height_px();
            if !bookmarks_bar {
                let add_tile =
                    super::compute_home_layout(&desktop.window.state.borrow(), chrome_top)
                        .add_tile_rect
                        .expect("add shortcut tile");
                super::super::queue_click(
                    desktop.window.hwnd,
                    &desktop.window.state,
                    scale(add_tile.center_x()).unsigned_abs(),
                    scale(add_tile.center_y()).unsigned_abs(),
                );
            }
            let dialog =
                super::compute_home_layout(&desktop.window.state.borrow(), chrome_top).modal;
            for (hwnd, edit) in [
                (desktop.modal_name_edit, dialog.name_edit_rect),
                (desktop.modal_url_edit, dialog.url_edit_rect),
            ] {
                assert_eq!(
                    editor_client_bounds(desktop.window.hwnd, hwnd),
                    [
                        scale(edit.x1),
                        scale(edit.y1),
                        scale(edit.x2),
                        scale(edit.y2)
                    ],
                );
            }
            assert_painted_modal_fields(&desktop, dialog, scale, width, height, chrome_top);
        }
    }

    #[test]
    fn shortcut_dialog_adds_and_edits_from_the_native_fields() {
        use super::{SendMessageW, WM_KEYDOWN};
        use crate::{BookmarkTile, UiCommand};
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;

        let mut desktop = DesktopChrome::open_window(false).expect("create desktop chrome");
        let mut model = ChromeViewModel {
            showing_native_home: true,
            ..Default::default()
        };
        desktop.window.render(&model).expect("render Home");
        super::super::home_input::open_shortcut_modal(
            desktop.window.hwnd,
            &desktop.window.state,
            None,
        );
        desktop.window.drain_commands();
        // SAFETY: These child HWNDs and the strings belong to this test thread.
        unsafe {
            assert_ne!(
                SetWindowTextW(desktop.modal_name_edit, wide("Local docs").as_ptr()),
                0
            );
            assert_ne!(
                SetWindowTextW(
                    desktop.modal_url_edit,
                    wide("https://example.invalid").as_ptr()
                ),
                0
            );
            SendMessageW(
                desktop.modal_url_edit,
                WM_KEYDOWN,
                usize::from(VK_RETURN),
                0,
            );
        }
        assert_eq!(
            desktop.window.drain_commands(),
            [UiCommand::AddSpeedDialTile {
                title: "Local docs".into(),
                url: "https://example.invalid".into(),
            }]
        );

        model.native_home.pinned_tiles.push(BookmarkTile {
            id: 1,
            title: "Local docs".into(),
            url: "https://example.invalid".into(),
            accent_rgb: crate::theme::colors::ACCENT_INDIGO,
            favicon_rgba_16x16: None,
        });
        desktop.window.render(&model).expect("render new shortcut");
        super::super::home_input::open_shortcut_modal(
            desktop.window.hwnd,
            &desktop.window.state,
            Some(0),
        );
        assert_eq!(read_edit_text(desktop.modal_name_edit), "Local docs");
        assert_eq!(
            read_edit_text(desktop.modal_url_edit),
            "https://example.invalid"
        );
        desktop.window.drain_commands();
        // SAFETY: The native dialog and its EDIT controls are still alive on this thread.
        unsafe {
            assert_ne!(
                SetWindowTextW(desktop.modal_name_edit, wide("Updated docs").as_ptr()),
                0
            );
            SendMessageW(
                desktop.modal_name_edit,
                WM_KEYDOWN,
                usize::from(VK_RETURN),
                0,
            );
        }
        assert_eq!(
            desktop.window.drain_commands(),
            [UiCommand::EditSpeedDialTile {
                index: 0,
                title: "Updated docs".into(),
                url: "https://example.invalid".into(),
            }]
        );
    }

    fn editor_client_bounds(parent: super::HWND, editor: super::HWND) -> [i32; 4] {
        use windows_sys::Win32::Foundation::{POINT, RECT};
        use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;

        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: Both HWNDs belong to the hidden desktop on this thread.
        unsafe {
            assert_ne!(GetWindowRect(editor, &raw mut rect), 0);
            let mut origin = POINT {
                x: rect.left,
                y: rect.top,
            };
            assert_ne!(ScreenToClient(parent, &raw mut origin), 0);
            [
                origin.x,
                origin.y,
                origin.x + rect.right - rect.left,
                origin.y + rect.bottom - rect.top,
            ]
        }
    }

    fn assert_painted_modal_fields(
        desktop: &DesktopChrome,
        modal: crate::home_layout::ShortcutModalLayout,
        scale: impl Fn(u32) -> i32,
        width: u32,
        height: u32,
        chrome_top: u32,
    ) {
        use std::{mem::size_of, ptr};
        use windows_sys::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, GetPixel, SelectObject,
        };
        let width = i32::try_from(width).unwrap();
        let height = i32::try_from(height).unwrap();
        // SAFETY: Zero is a valid initial value for the unused DIB header fields.
        let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
        bmi.bmiHeader.biSize = u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap();
        bmi.bmiHeader.biWidth = width;
        bmi.bmiHeader.biHeight = -height;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;
        // SAFETY: The test owns the memory DC and bitmap, with no borrowed Windows storage.
        let painted = unsafe {
            let dc = CreateCompatibleDC(ptr::null_mut());
            assert!(!dc.is_null());
            let mut bits = ptr::null_mut();
            let bitmap = CreateDIBSection(
                dc,
                &raw const bmi,
                DIB_RGB_COLORS,
                &raw mut bits,
                ptr::null_mut(),
                0,
            );
            assert!(!bitmap.is_null());
            let old = SelectObject(dc, bitmap.cast());
            super::super::home_view::paint_native_home_surface_cpu(
                dc,
                &desktop.window.state.borrow(),
                scale(chrome_top),
                width,
                height,
            );
            let painted = [modal.name_edit_rect, modal.url_edit_rect]
                .map(|edit| GetPixel(dc, scale(edit.center_x()), scale(edit.center_y())));
            SelectObject(dc, old);
            DeleteObject(bitmap.cast());
            DeleteDC(dc);
            painted
        };
        assert_eq!(
            painted,
            [super::super::color_from_u32(crate::theme::colors::OMNIBOX_FILL); 2]
        );
    }

    #[test]
    fn desktop_startup_renders_home_and_resets_its_search_editor() {
        let mut desktop = DesktopChrome::open_window(false).expect("create desktop chrome");
        let mut model = ChromeViewModel {
            showing_native_home: true,
            ..Default::default()
        };
        desktop.window.render(&model).expect("render default Home");

        // SAFETY: This EDIT belongs to the hidden desktop and can synchronously send EN_CHANGE.
        assert_ne!(
            unsafe { SetWindowTextW(desktop.home_search_edit, wide("flower").as_ptr()) },
            0
        );
        assert_eq!(desktop.window.state.borrow().native_home_search, "flower");

        model.native_home.show_downloads_view = true;
        desktop.window.render(&model).expect("switch to Downloads");
        model.native_home.show_downloads_view = false;
        desktop.window.render(&model).expect("return to Home");
        assert!(read_edit_text(desktop.home_search_edit).is_empty());
        assert!(desktop.window.state.borrow().native_home_search.is_empty());
    }

    #[test]
    fn home_search_button_submits_text_from_the_native_editor() {
        use super::{SendMessageW, WM_LBUTTONUP};
        use crate::UiCommand;

        let mut desktop = DesktopChrome::open_window(false).expect("create desktop chrome");
        let model = ChromeViewModel {
            showing_native_home: true,
            ..Default::default()
        };
        desktop.window.render(&model).expect("render Home");

        let click_search = |window: &super::Win32ChromeWindow| {
            let coords = {
                let state = window.state.borrow();
                let layout = super::compute_home_layout(&state, model.chrome_height_px());
                let button = layout.search_submit_btn.expect("search button");
                let scale = |px| super::scale_px_for_dpi(px, state.chrome_scale_dpi);
                let x = scale(button.center_x());
                let y = scale(button.center_y() - state.home_scroll_y);
                isize::try_from((y << 16) | x).expect("mouse coordinates")
            };
            // SAFETY: The hidden window belongs to this UI thread.
            unsafe { SendMessageW(window.hwnd, WM_LBUTTONUP, 0, coords) };
        };

        click_search(&desktop.window);
        assert!(desktop.window.drain_commands().is_empty());

        // SAFETY: This EDIT belongs to the hidden window and can send EN_CHANGE.
        assert_ne!(
            unsafe { SetWindowTextW(desktop.home_search_edit, wide("flower").as_ptr()) },
            0
        );
        desktop.window.drain_commands();
        click_search(&desktop.window);
        assert_eq!(
            desktop.window.drain_commands(),
            [UiCommand::Navigate("flower".into())]
        );
        assert!(read_edit_text(desktop.home_search_edit).is_empty());
    }

    #[test]
    fn home_clock_editor_saves_inside_the_home_window() {
        use super::{SendMessageW, WM_LBUTTONUP};
        use crate::UiCommand;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetDlgItem, GetParent, IsWindow, MSG, PM_REMOVE, PeekMessageW,
            WM_COMMAND,
        };

        let mut desktop = DesktopChrome::open_window(false).expect("create desktop chrome");
        let model = ChromeViewModel {
            showing_native_home: true,
            ..Default::default()
        };
        desktop.window.render(&model).expect("render Home");
        let (customize, edit_button, dpi) = {
            let state = desktop.window.state.borrow();
            let layout = super::compute_home_layout(&state, model.chrome_height_px());
            (
                layout.customize_btn,
                layout.drawer.clock_settings_btn,
                state.chrome_scale_dpi,
            )
        };
        let hwnd = desktop.window.hwnd;
        for button in [customize, edit_button] {
            let x = super::scale_px_for_dpi(button.center_x(), dpi);
            let y = super::scale_px_for_dpi(button.center_y(), dpi);
            let point = isize::try_from((y << 16) | x).expect("valid mouse coordinates");
            unsafe { SendMessageW(hwnd, WM_LBUTTONUP, 0, point) };
        }
        let editor = desktop.window.state.borrow().home_editor_hwnd;
        assert!(!editor.is_null());
        assert_eq!(unsafe { GetParent(editor) }, hwnd);
        unsafe {
            let greeting = GetDlgItem(editor, 105);
            assert_ne!(SetWindowTextW(greeting, wide("Hello, Petal").as_ptr()), 0);
            SendMessageW(editor, WM_COMMAND, 1, 0);

            let result = super::super::home_editor::EDITOR_RESULT;
            let mut message: MSG = std::mem::zeroed();
            assert_ne!(
                PeekMessageW(&raw mut message, hwnd, result, result, PM_REMOVE),
                0
            );
            DispatchMessageW(&raw const message);
            assert_eq!(IsWindow(editor), 0);
        }
        assert!(matches!(
            desktop.window.drain_commands().as_slice(),
            [UiCommand::UpdateNewTabPrefs(prefs)] if prefs.clock.greeting_text == "Hello, Petal"
        ));
    }

    #[test]
    fn background_editor_saves_a_theme_and_keeps_the_custom_colors() {
        use super::{SendMessageW, WM_LBUTTONUP};
        use crate::UiCommand;
        use crate::ntp_state::{AmbientPreset, GradientEffect, NewTabBackground};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CB_SETCURSEL, DispatchMessageW, GetDlgItem, GetParent, MSG, PM_REMOVE, PeekMessageW,
            WM_COMMAND,
        };

        let mut desktop = DesktopChrome::open_window(false).expect("create desktop chrome");
        let mut model = ChromeViewModel {
            showing_native_home: true,
            ..Default::default()
        };
        desktop.window.render(&model).expect("render Home");
        let (drawer, themes, dpi) = {
            let state = desktop.window.state.borrow();
            let layout = super::compute_home_layout(&state, model.chrome_height_px());
            (
                layout.customize_btn,
                layout.drawer.bg_editor_btn,
                state.chrome_scale_dpi,
            )
        };
        let hwnd = desktop.window.hwnd;
        let open = || {
            for button in [drawer, themes] {
                let x = super::scale_px_for_dpi(button.center_x(), dpi);
                let y = super::scale_px_for_dpi(button.center_y(), dpi);
                let point = isize::try_from((y << 16) | x).expect("valid mouse coordinates");
                unsafe { SendMessageW(hwnd, WM_LBUTTONUP, 0, point) };
            }
        };
        let save = |editor| {
            let result = super::super::home_editor::EDITOR_RESULT;
            unsafe {
                SendMessageW(editor, WM_COMMAND, 1, 0);
                let mut message: MSG = std::mem::zeroed();
                assert_ne!(
                    PeekMessageW(&raw mut message, hwnd, result, result, PM_REMOVE),
                    0
                );
                DispatchMessageW(&raw const message);
            }
        };
        open();
        let editor = desktop.window.state.borrow().home_editor_hwnd;
        assert!(!editor.is_null());
        assert_eq!(unsafe { GetParent(editor) }, hwnd);
        unsafe {
            SendMessageW(GetDlgItem(editor, 209), CB_SETCURSEL, 2, 0);
            SendMessageW(GetDlgItem(editor, 210), CB_SETCURSEL, 5, 0);
            assert_ne!(
                SetWindowTextW(GetDlgItem(editor, 220), wide("#3ABF94").as_ptr()),
                0
            );
            assert_ne!(
                SetWindowTextW(GetDlgItem(editor, 211), wide("25").as_ptr()),
                0
            );
            SendMessageW(editor, WM_COMMAND, 208, 0);
        }
        save(editor);
        let commands = desktop.window.drain_commands();
        let [UiCommand::UpdateNewTabPrefs(prefs)] = commands.as_slice() else {
            panic!("expected saved gradient preferences");
        };
        assert_eq!(prefs.background, NewTabBackground::CustomGradient);
        assert_eq!(prefs.custom_gradient.effect, GradientEffect::Radial);
        assert_eq!(prefs.custom_gradient.colors[0], 0x3A_BF_94);
        assert_eq!(prefs.custom_gradient.direction, 5);
        assert_eq!(prefs.custom_gradient.dim_pct, 25);
        model.native_home.ntp_prefs = prefs.clone();
        desktop.window.render(&model).expect("render gradient");

        open();
        let editor = desktop.window.state.borrow().home_editor_hwnd;
        assert!(!editor.is_null());
        unsafe { SendMessageW(editor, WM_COMMAND, 204, 0) };
        save(editor);
        assert!(matches!(
            desktop.window.drain_commands().as_slice(),
            [UiCommand::UpdateNewTabPrefs(p)] if
                p.background == NewTabBackground::Ambient(AmbientPreset::Glacier)
                && p.custom_gradient == prefs.custom_gradient
        ));
    }

    #[test]
    fn clock_editor_disables_hidden_lines_and_applies_palette_swatch() {
        use super::{SendMessageW, WM_LBUTTONUP};
        use crate::UiCommand;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetDlgItem, MSG, PM_REMOVE, PeekMessageW, WM_COMMAND,
        };

        let mut desktop = DesktopChrome::open_window(false).expect("create desktop chrome");
        let model = ChromeViewModel {
            showing_native_home: true,
            ..Default::default()
        };
        desktop.window.render(&model).expect("render Home");
        let (customize, edit_button, dpi) = {
            let state = desktop.window.state.borrow();
            let layout = super::compute_home_layout(&state, model.chrome_height_px());
            (
                layout.customize_btn,
                layout.drawer.clock_settings_btn,
                state.chrome_scale_dpi,
            )
        };
        let hwnd = desktop.window.hwnd;
        for button in [customize, edit_button] {
            let x = super::scale_px_for_dpi(button.center_x(), dpi);
            let y = super::scale_px_for_dpi(button.center_y(), dpi);
            let point = isize::try_from((y << 16) | x).expect("valid mouse coordinates");
            unsafe { SendMessageW(hwnd, WM_LBUTTONUP, 0, point) };
        }
        let editor = desktop.window.state.borrow().home_editor_hwnd;
        assert!(!editor.is_null());
        unsafe {
            // Greeting starts enabled; Date starts disabled by default.
            assert_ne!(IsWindowEnabled(GetDlgItem(editor, 105)), 0);
            assert_eq!(IsWindowEnabled(GetDlgItem(editor, 107)), 0);

            // Toggling SHOW_GREETING (104) disables greeting text & appearance controls.
            SendMessageW(editor, WM_COMMAND, 104, 0);
            assert_eq!(IsWindowEnabled(GetDlgItem(editor, 105)), 0);
            assert_eq!(IsWindowEnabled(GetDlgItem(editor, 111)), 0);
            assert_eq!(IsWindowEnabled(GetDlgItem(editor, 121)), 0);
            assert_eq!(IsWindowEnabled(GetDlgItem(editor, 131)), 0);

            // Clicking quick clock palette swatch 183 updates Time color (130) to #8B95F6.
            SendMessageW(editor, WM_COMMAND, 183, 0);
            assert_eq!(read_edit_text(GetDlgItem(editor, 130)), "#8B95F6");

            // Save commits cleanly even while Greeting & Date are disabled.
            SendMessageW(editor, WM_COMMAND, 1, 0);
            let result = super::super::home_editor::EDITOR_RESULT;
            let mut message: MSG = std::mem::zeroed();
            assert_ne!(
                PeekMessageW(&raw mut message, hwnd, result, result, PM_REMOVE),
                0
            );
            DispatchMessageW(&raw const message);
        }
        assert!(matches!(
            desktop.window.drain_commands().as_slice(),
            [UiCommand::UpdateNewTabPrefs(p)]
                if !p.clock.show_greeting && !p.clock.show_date && p.clock.time.color == 0x8B_95_F6
        ));
    }

    #[test]
    fn background_editor_clears_stale_missing_wallpaper_flag_and_lays_out_compact_cleanly() {
        use super::{SendMessageW, WM_LBUTTONUP};
        use crate::ntp_state::NewTabBackground;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos,
            WM_COMMAND,
        };

        let mut desktop = DesktopChrome::open_window(false).expect("create desktop chrome");
        let mut model = ChromeViewModel {
            showing_native_home: true,
            ..Default::default()
        };
        model.native_home.ntp_prefs.background = NewTabBackground::CustomImage {
            path: r"C:\missing\wall.png".to_owned(),
        };
        model.native_home.wallpaper_missing = true;
        desktop.window.render(&model).expect("render Home");
        assert!(desktop.window.state.borrow().wallpaper_missing);

        let (drawer, themes, dpi) = {
            let state = desktop.window.state.borrow();
            let layout = super::compute_home_layout(&state, model.chrome_height_px());
            (
                layout.customize_btn,
                layout.drawer.bg_editor_btn,
                state.chrome_scale_dpi,
            )
        };
        let hwnd = desktop.window.hwnd;
        for button in [drawer, themes] {
            let x = super::scale_px_for_dpi(button.center_x(), dpi);
            let y = super::scale_px_for_dpi(button.center_y(), dpi);
            let point = isize::try_from((y << 16) | x).expect("valid mouse coordinates");
            unsafe { SendMessageW(hwnd, WM_LBUTTONUP, 0, point) };
        }
        let editor = desktop.window.state.borrow().home_editor_hwnd;
        assert!(!editor.is_null());
        // Resize editor into compact width (<456 DLU) to exercise compact preview & Reset layout.
        unsafe {
            SetWindowPos(
                editor,
                std::ptr::null_mut(),
                0,
                0,
                520,
                480,
                SWP_NOMOVE | SWP_NOZORDER,
            );
            SendMessageW(editor, WM_COMMAND, 201, 0);
            SendMessageW(editor, WM_COMMAND, 1, 0);
            let result = super::super::home_editor::EDITOR_RESULT;
            let mut message: MSG = std::mem::zeroed();
            assert_ne!(
                PeekMessageW(&raw mut message, hwnd, result, result, PM_REMOVE),
                0
            );
            DispatchMessageW(&raw const message);
        }
        assert!(!desktop.window.state.borrow().wallpaper_missing);
    }

    fn capture_editor_bgra(editor: super::HWND, w: i32, h: i32) -> Vec<u8> {
        use windows_sys::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, RGBQUAD, SelectObject,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            PRF_CHILDREN, PRF_CLIENT, PRF_ERASEBKGND, SendMessageW, WM_PRINT,
        };

        unsafe {
            let mem_dc = CreateCompatibleDC(std::ptr::null_mut());
            assert!(!mem_dc.is_null());
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: u32::try_from(std::mem::size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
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
            let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(
                mem_dc,
                &raw const bmi,
                DIB_RGB_COLORS,
                &raw mut bits_ptr,
                std::ptr::null_mut(),
                0,
            );
            assert!(!bmp.is_null() && !bits_ptr.is_null());
            let old = SelectObject(mem_dc, bmp.cast());
            let flags = usize::try_from(PRF_CLIENT | PRF_CHILDREN | PRF_ERASEBKGND).unwrap_or(0);
            SendMessageW(
                editor,
                WM_PRINT,
                mem_dc as usize,
                isize::try_from(flags).unwrap_or(0),
            );
            let len = usize::try_from(w * h * 4).unwrap_or(0);
            let out = std::slice::from_raw_parts(bits_ptr.cast::<u8>(), len).to_vec();
            SelectObject(mem_dc, old);
            DeleteObject(bmp.cast());
            DeleteDC(mem_dc);
            out
        }
    }

    fn count_white_erase_runs(bgra: &[u8], w: i32) -> usize {
        // Detect horizontal runs (>= 6px) of pure white or Windows system-gray (#F0F0F0)
        // caused by unhandled WM_ERASEBKGND or unclipped copy-bits.
        let stride = usize::try_from(w.max(1)).unwrap_or(1) * 4;
        let mut runs = 0_usize;
        for row in bgra.chunks_exact(stride) {
            let mut streak = 0_usize;
            for px in row.chunks_exact(4) {
                let (b, g, r) = (px[0], px[1], px[2]);
                let is_erase_white =
                    (r >= 248 && g >= 248 && b >= 248) || (r == g && g == b && r >= 238);
                if is_erase_white {
                    streak += 1;
                    if streak == 6 {
                        runs += 1;
                    }
                } else {
                    streak = 0;
                }
            }
        }
        runs
    }

    fn assert_editor_scrolls_cleanly(editor: super::HWND, label: &str) {
        use super::SendMessageW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetClientRect, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos, WM_MOUSEWHEEL,
        };
        unsafe {
            // Size editor to a compact laptop viewport height so scrolling is active.
            SetWindowPos(
                editor,
                std::ptr::null_mut(),
                0,
                0,
                1100,
                420,
                SWP_NOMOVE | SWP_NOZORDER,
            );
            let mut rc = std::mem::zeroed();
            GetClientRect(editor, &raw mut rc);
            let (w, h) = (rc.right, rc.bottom);

            let down = usize::from(u16::from_ne_bytes((-120_i16).to_ne_bytes())) << 16;
            let up = usize::from(120_u16) << 16;
            for _ in 0..4 {
                SendMessageW(editor, WM_MOUSEWHEEL, down, 0);
            }
            let mid_bgra = capture_editor_bgra(editor, w, h);
            assert_eq!(
                count_white_erase_runs(&mid_bgra, w),
                0,
                "scrolled-down {label} editor must have zero white erase artifacts"
            );

            for _ in 0..4 {
                SendMessageW(editor, WM_MOUSEWHEEL, up, 0);
            }
            let top_bgra = capture_editor_bgra(editor, w, h);
            assert_eq!(
                count_white_erase_runs(&top_bgra, w),
                0,
                "scrolled-back-up {label} editor must have zero white erase artifacts"
            );
        }
    }

    #[test]
    fn background_editor_scrolls_down_and_up_without_white_artifacts() {
        use super::{SendMessageW, WM_LBUTTONUP};

        let mut desktop = DesktopChrome::open_window(false).expect("create desktop chrome");
        let model = ChromeViewModel {
            showing_native_home: true,
            ..Default::default()
        };
        desktop.window.render(&model).expect("render Home");
        let (drawer, themes, dpi) = {
            let state = desktop.window.state.borrow();
            let layout = super::compute_home_layout(&state, model.chrome_height_px());
            (
                layout.customize_btn,
                layout.drawer.bg_editor_btn,
                state.chrome_scale_dpi,
            )
        };
        let hwnd = desktop.window.hwnd;
        for button in [drawer, themes] {
            let x = super::scale_px_for_dpi(button.center_x(), dpi);
            let y = super::scale_px_for_dpi(button.center_y(), dpi);
            let point = isize::try_from((y << 16) | x).expect("valid mouse coordinates");
            unsafe { SendMessageW(hwnd, WM_LBUTTONUP, 0, point) };
        }
        let editor = desktop.window.state.borrow().home_editor_hwnd;
        assert!(!editor.is_null());
        assert_editor_scrolls_cleanly(editor, "Background");
    }

    #[test]
    fn clock_editor_scrolls_down_and_up_without_white_artifacts() {
        use super::{SendMessageW, WM_LBUTTONUP};

        let mut desktop = DesktopChrome::open_window(false).expect("create desktop chrome");
        let model = ChromeViewModel {
            showing_native_home: true,
            ..Default::default()
        };
        desktop.window.render(&model).expect("render Home");
        let (drawer, edit_clock, dpi) = {
            let state = desktop.window.state.borrow();
            let layout = super::compute_home_layout(&state, model.chrome_height_px());
            (
                layout.customize_btn,
                layout.drawer.clock_settings_btn,
                state.chrome_scale_dpi,
            )
        };
        let hwnd = desktop.window.hwnd;
        for button in [drawer, edit_clock] {
            let x = super::scale_px_for_dpi(button.center_x(), dpi);
            let y = super::scale_px_for_dpi(button.center_y(), dpi);
            let point = isize::try_from((y << 16) | x).expect("valid mouse coordinates");
            unsafe { SendMessageW(hwnd, WM_LBUTTONUP, 0, point) };
        }
        let editor = desktop.window.state.borrow().home_editor_hwnd;
        assert!(!editor.is_null());
        assert_editor_scrolls_cleanly(editor, "Clock");
    }

    #[test]
    fn desktop_startup_creates_a_working_downloads_search_editor() {
        let mut desktop = DesktopChrome::open_window(false).expect("create desktop chrome");
        let mut model = ChromeViewModel {
            showing_native_home: true,
            ..Default::default()
        };
        model.native_home.show_downloads_view = true;
        desktop.window.render(&model).expect("render Downloads");

        // SAFETY: The hidden window owns this search EDIT on the calling UI thread.
        assert_ne!(
            unsafe { SetWindowTextW(desktop.downloads_edit, wide("photo.webp").as_ptr()) },
            0
        );
        assert_eq!(read_edit_text(desktop.downloads_edit), "photo.webp");
    }

    #[test]
    fn inline_suffix_matches_case_insensitively_across_utf8_boundaries() {
        assert_eq!(
            inline_suffix("y", "youtube.com").as_deref(),
            Some("outube.com")
        );
        assert_eq!(
            inline_suffix("YoU", "youtube.com").as_deref(),
            Some("tube.com")
        );
        assert_eq!(inline_suffix("youtube.com", "youtube.com"), None);
        assert_eq!(inline_suffix("x", "youtube.com"), None);
        assert_eq!(
            inline_suffix("caf", "Café Review").as_deref(),
            Some("é Review")
        );
    }
}
