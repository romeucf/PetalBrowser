//! Floating CPU-rendered "Save password?" / "Update password?" prompt
//! (`WS_EX_NOACTIVATE | WS_EX_LAYERED`) anchored near the top-right corner of the browser
//! chrome with smooth DWM-composited enter/exit fade+slide and tactile button states.

use super::{
    DT_LEFT_ELLIPSIS, SharedWindowState, client_area_animations_enabled, color_from_u32,
    scale_px_for_dpi, to_i32, to_wide_null, unpack_signed_coord,
};
use crate::model::{PasswordPromptModel, UiCommand, UiError};
use crate::motion::{PopupTransition, durations};
use crate::theme::{RectPx, colors};
use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr;
use std::rc::{Rc, Weak};
use std::sync::Once;
use std::time::Instant;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen,
    CreateRoundRectRgn, DC_BRUSH, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect,
    GetStockObject, HFONT, InvalidateRect, LineTo, MoveToEx, NULL_BRUSH, NULL_PEN, PAINTSTRUCT,
    PS_SOLID, RestoreDC, RoundRect, SRCCOPY, SaveDC, SelectObject, SetBkMode, SetDCBrushColor,
    SetTextColor, SetWindowRgn, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetClientRect, GetWindowLongPtrW, HWND_TOP, IDC_ARROW, KillTimer, LWA_ALPHA, LoadCursorW,
    MA_NOACTIVATE, RegisterClassExW, SW_HIDE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_PAINT, WM_TIMER,
    WNDCLASSEXW, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

const WM_MOUSELEAVE: u32 = 0x02A3;
const PROMPT_ANIM_TIMER: usize = 0x5052;
const DT_CENTER_VCENTER: u32 = 0x0000_0025;

const PROMPT_WIDTH_PX: u32 = 336;
const PROMPT_HEIGHT_PX: u32 = 178;
const CORNER_DIAMETER_PX: u32 = 28;
const SLIDE_OFFSET_LOGICAL_PX: i32 = -8;

static REGISTER_PROMPT_CLASS: Once = Once::new();
const PROMPT_CLASS_NAME: &[u16] = &[
    b'P' as u16,
    b'e' as u16,
    b't' as u16,
    b'a' as u16,
    b'l' as u16,
    b'P' as u16,
    b'w' as u16,
    b'P' as u16,
    b'r' as u16,
    b'o' as u16,
    b'm' as u16,
    b'p' as u16,
    b't' as u16,
    0,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptHit {
    Close,
    ToggleReveal,
    Save,
    NotNow,
}

#[derive(Debug, Clone, Copy)]
struct PromptLayout {
    close_btn: RectPx,
    cred_box: RectPx,
    reveal_btn: RectPx,
    not_now_btn: RectPx,
    save_btn: RectPx,
}

impl PromptLayout {
    const fn compute() -> Self {
        Self {
            close_btn: RectPx::new(PROMPT_WIDTH_PX - 38, 12, PROMPT_WIDTH_PX - 12, 38),
            cred_box: RectPx::new(16, 62, PROMPT_WIDTH_PX - 16, 120),
            reveal_btn: RectPx::new(PROMPT_WIDTH_PX - 76, 89, PROMPT_WIDTH_PX - 24, 113),
            not_now_btn: RectPx::new(
                PROMPT_WIDTH_PX - 196,
                132,
                PROMPT_WIDTH_PX - 108,
                PROMPT_HEIGHT_PX - 14,
            ),
            save_btn: RectPx::new(
                PROMPT_WIDTH_PX - 100,
                132,
                PROMPT_WIDTH_PX - 16,
                PROMPT_HEIGHT_PX - 14,
            ),
        }
    }

    const fn hit_test(self, x: u32, y: u32) -> Option<PromptHit> {
        if self.close_btn.contains(x, y) {
            return Some(PromptHit::Close);
        }
        if self.reveal_btn.contains(x, y) {
            return Some(PromptHit::ToggleReveal);
        }
        if self.save_btn.contains(x, y) {
            return Some(PromptHit::Save);
        }
        if self.not_now_btn.contains(x, y) {
            return Some(PromptHit::NotNow);
        }
        None
    }
}

#[allow(clippy::struct_excessive_bools)]
struct PromptState {
    parent_hwnd: HWND,
    parent_state: Weak<RefCell<SharedWindowState>>,
    model: Option<PasswordPromptModel>,
    reveal_password: bool,
    hovered: Option<PromptHit>,
    pressed: Option<PromptHit>,
    ui_font: HFONT,
    dpi: u32,
    visible: bool,
    tracking_mouse: bool,
    transition: PopupTransition,
    rest_x: i32,
    rest_y: i32,
    rgn_applied: bool,
    timer_armed: bool,
}

impl PromptState {
    fn sync_timer(&mut self, hwnd: HWND) {
        let active = self.transition.is_animating();
        // SAFETY: Timer belongs to this owned popup HWND on the UI thread.
        unsafe {
            if active && !self.timer_armed {
                self.timer_armed =
                    SetTimer(hwnd, PROMPT_ANIM_TIMER, durations::FRAME_INTERVAL_MS, None) != 0;
            } else if !active && self.timer_armed {
                KillTimer(hwnd, PROMPT_ANIM_TIMER);
                self.timer_armed = false;
            }
        }
    }
}

pub(super) struct PasswordPromptPopup {
    hwnd: HWND,
    state: Rc<RefCell<PromptState>>,
    state_raw: *const RefCell<PromptState>,
}

impl PasswordPromptPopup {
    pub(super) fn new(
        parent_hwnd: HWND,
        parent_state: &Rc<RefCell<SharedWindowState>>,
        ui_font: HFONT,
        dpi: u32,
    ) -> Result<Self, UiError> {
        // SAFETY: Registers the popup class once per process on the UI thread.
        let hinstance = unsafe { GetModuleHandleW(ptr::null()) };
        let mut class_registered = true;
        REGISTER_PROMPT_CLASS.call_once(|| unsafe {
            let wnd_class = WNDCLASSEXW {
                cbSize: u32::try_from(size_of::<WNDCLASSEXW>()).unwrap_or(0),
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(prompt_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: ptr::null_mut(),
                hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
                hbrBackground: ptr::null_mut(),
                lpszMenuName: ptr::null(),
                lpszClassName: PROMPT_CLASS_NAME.as_ptr(),
                hIconSm: ptr::null_mut(),
            };
            class_registered = RegisterClassExW(&raw const wnd_class) != 0;
        });
        if !class_registered {
            return Err(UiError::WindowCreationFailed(
                std::io::Error::last_os_error().to_string(),
            ));
        }

        let slide_phys = -to_i32(scale_px_for_dpi(
            SLIDE_OFFSET_LOGICAL_PX.unsigned_abs(),
            dpi,
        ))
        .unwrap_or(8);
        let state = Rc::new(RefCell::new(PromptState {
            parent_hwnd,
            parent_state: Rc::downgrade(parent_state),
            model: None,
            reveal_password: false,
            hovered: None,
            pressed: None,
            ui_font,
            dpi,
            visible: false,
            tracking_mouse: false,
            transition: PopupTransition::new(slide_phys),
            rest_x: 0,
            rest_y: 0,
            rgn_applied: false,
            timer_armed: false,
        }));
        let state_raw = Rc::into_raw(Rc::clone(&state));

        // SAFETY: Owned tool-window popup (`WS_EX_NOACTIVATE | WS_EX_LAYERED`) on UI thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                PROMPT_CLASS_NAME.as_ptr(),
                ptr::null(),
                WS_POPUP | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                parent_hwnd,
                ptr::null_mut(),
                hinstance,
                state_raw.cast(),
            )
        };
        if hwnd.is_null() {
            // SAFETY: Balances `Rc::into_raw` when `CreateWindowExW` fails.
            unsafe { drop(Rc::from_raw(state_raw)) };
            return Err(UiError::WindowCreationFailed(
                std::io::Error::last_os_error().to_string(),
            ));
        }
        // SAFETY: Stores borrowed pointer to `state` until `Drop`.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_raw as isize);
            SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA);
        }

        Ok(Self {
            hwnd,
            state,
            state_raw,
        })
    }

    pub(super) fn sync(&self, model: Option<&PasswordPromptModel>, chrome_top_logical_px: u32) {
        let Some(prompt_model) = model else {
            self.hide();
            return;
        };

        let now = Instant::now();
        let enabled = client_area_animations_enabled();
        let (parent_hwnd, dpi, changed, apply_rgn) = {
            let mut st = self.state.borrow_mut();
            let same = st.visible && st.model.as_ref() == Some(prompt_model);
            if !same {
                st.model = Some(prompt_model.clone());
                st.reveal_password = false;
                st.hovered = None;
                st.pressed = None;
            }
            st.visible = true;
            let apply_rgn = !st.rgn_applied;
            st.rgn_applied = true;
            (st.parent_hwnd, st.dpi, !same, apply_rgn)
        };

        let mut client: RECT = unsafe { zeroed() };
        // SAFETY: `parent_hwnd` is live on the UI thread.
        unsafe { GetClientRect(parent_hwnd, &raw mut client) };
        let w_phys = to_i32(scale_px_for_dpi(PROMPT_WIDTH_PX, dpi)).unwrap_or(336);
        let h_phys = to_i32(scale_px_for_dpi(PROMPT_HEIGHT_PX, dpi)).unwrap_or(178);
        let right_margin = to_i32(scale_px_for_dpi(16, dpi)).unwrap_or(16);
        let top_logical = chrome_top_logical_px.saturating_add(8);
        let mut anchor = POINT {
            x: (client.right - right_margin - w_phys).max(8),
            y: to_i32(scale_px_for_dpi(top_logical, dpi)).unwrap_or(80),
        };
        // SAFETY: Converts parent client coordinates into screen coordinates.
        unsafe { ClientToScreen(parent_hwnd, &raw mut anchor) };

        let frame = {
            let mut st = self.state.borrow_mut();
            st.rest_x = anchor.x;
            st.rest_y = anchor.y;
            st.transition.show(now, enabled);
            st.sync_timer(self.hwnd);
            st.transition.sample(now)
        };

        let corner = to_i32(scale_px_for_dpi(CORNER_DIAMETER_PX, dpi)).unwrap_or(28);
        // SAFETY: Configures rounded popup window region and shows without stealing focus.
        unsafe {
            SetLayeredWindowAttributes(self.hwnd, 0, frame.alpha, LWA_ALPHA);
            if apply_rgn {
                let rgn = CreateRoundRectRgn(0, 0, w_phys + 1, h_phys + 1, corner, corner);
                if !rgn.is_null() && SetWindowRgn(self.hwnd, rgn, 1) == 0 {
                    DeleteObject(rgn.cast());
                }
            }
            SetWindowPos(
                self.hwnd,
                HWND_TOP,
                anchor.x,
                anchor.y + frame.y_offset_px,
                w_phys,
                h_phys,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            if changed {
                InvalidateRect(self.hwnd, ptr::null(), 0);
            }
        }
    }

    pub(super) fn hide(&self) {
        let now = Instant::now();
        let enabled = client_area_animations_enabled();
        let hide_now = {
            let mut st = self.state.borrow_mut();
            let was_open = st.visible || st.transition.is_window_shown();
            st.visible = false;
            st.hovered = None;
            st.pressed = None;
            st.tracking_mouse = false;
            if !was_open {
                return;
            }
            let immediate = st.transition.hide(now, enabled);
            if immediate {
                st.model = None;
            }
            st.sync_timer(self.hwnd);
            immediate
        };
        if hide_now && !self.hwnd.is_null() {
            // SAFETY: Hides this owned popup window without affecting focus.
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
    }
}

impl Drop for PasswordPromptPopup {
    fn drop(&mut self) {
        if !self.hwnd.is_null() {
            // SAFETY: Kills animation timer and clears user data pointer before destroying window.
            unsafe {
                KillTimer(self.hwnd, PROMPT_ANIM_TIMER);
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
        }
        if !self.state_raw.is_null() {
            // SAFETY: Releases the `Rc` clone created in `PasswordPromptPopup::new`.
            unsafe { drop(Rc::from_raw(self.state_raw)) };
            self.state_raw = ptr::null();
        }
    }
}

#[allow(clippy::too_many_lines)]
unsafe extern "system" fn prompt_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `GWLP_USERDATA` holds a valid borrowed `PromptState` until `Drop`.
    let state_ptr =
        unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<PromptState>;
    if state_ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &*state_ptr };

    match msg {
        windows_sys::Win32::UI::WindowsAndMessaging::WM_SETCURSOR
            if super::pointer_cursor::client_point(hwnd, wparam, lparam).is_some_and(
                |(x, y)| {
                    state.try_borrow().is_ok_and(|st| {
                        let dpi = st.dpi.max(96);
                        st.visible
                            && PromptLayout::compute()
                                .hit_test(x.saturating_mul(96) / dpi, y.saturating_mul(96) / dpi)
                                .is_some()
                    })
                },
            ) =>
        {
            super::pointer_cursor::show(hwnd);
            1
        }
        WM_MOUSEACTIVATE => isize::try_from(MA_NOACTIVATE).unwrap_or(3),
        WM_MOUSEMOVE => {
            let (px, py) = (
                unpack_signed_coord(lparam),
                unpack_signed_coord(lparam >> 16),
            );
            let dpi = state.borrow().dpi.max(96);
            let lx = u32::try_from(px.max(0)).unwrap_or(0).saturating_mul(96) / dpi;
            let ly = u32::try_from(py.max(0)).unwrap_or(0).saturating_mul(96) / dpi;
            let next_hover = PromptLayout::compute().hit_test(lx, ly);
            let changed = {
                let mut st = state.borrow_mut();
                if !st.visible {
                    return 0;
                }
                if !st.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: u32::try_from(size_of::<TRACKMOUSEEVENT>()).unwrap_or(0),
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe { TrackMouseEvent(&raw mut tme) };
                    st.tracking_mouse = true;
                }
                let prev = st.hovered;
                st.hovered = next_hover;
                prev != next_hover
            };
            if changed {
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            0
        }
        WM_MOUSELEAVE => {
            let changed = {
                let mut st = state.borrow_mut();
                st.tracking_mouse = false;
                st.hovered.take().is_some() || st.pressed.take().is_some()
            };
            if changed {
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            0
        }
        WM_LBUTTONDOWN => {
            let (px, py) = (
                unpack_signed_coord(lparam),
                unpack_signed_coord(lparam >> 16),
            );
            let dpi = state.borrow().dpi.max(96);
            let lx = u32::try_from(px.max(0)).unwrap_or(0).saturating_mul(96) / dpi;
            let ly = u32::try_from(py.max(0)).unwrap_or(0).saturating_mul(96) / dpi;
            let hit = PromptLayout::compute().hit_test(lx, ly);
            let changed = {
                let mut st = state.borrow_mut();
                if st.visible && st.pressed != hit {
                    st.pressed = hit;
                    true
                } else {
                    false
                }
            };
            if changed {
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            0
        }
        WM_LBUTTONUP => {
            let (px, py) = (
                unpack_signed_coord(lparam),
                unpack_signed_coord(lparam >> 16),
            );
            let dpi = state.borrow().dpi.max(96);
            let lx = u32::try_from(px.max(0)).unwrap_or(0).saturating_mul(96) / dpi;
            let ly = u32::try_from(py.max(0)).unwrap_or(0).saturating_mul(96) / dpi;
            let hit = PromptLayout::compute().hit_test(lx, ly);
            let was_pressed = state.borrow_mut().pressed.take().is_some();
            if was_pressed {
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            if state.borrow().visible {
                handle_prompt_hit(hwnd, state, hit);
            }
            0
        }
        WM_TIMER if wparam == PROMPT_ANIM_TIMER => {
            let now = Instant::now();
            let (finished_exit, frame, rest_x, rest_y) = {
                let mut st = state.borrow_mut();
                let finished = st.transition.advance(now);
                let frame = st.transition.sample(now);
                if finished {
                    st.model = None;
                }
                st.sync_timer(hwnd);
                (finished, frame, st.rest_x, st.rest_y)
            };
            if finished_exit {
                unsafe { ShowWindow(hwnd, SW_HIDE) };
            } else {
                // SAFETY: Animates layered alpha and subtle Y offset without stealing focus.
                unsafe {
                    SetLayeredWindowAttributes(hwnd, 0, frame.alpha, LWA_ALPHA);
                    SetWindowPos(
                        hwnd,
                        ptr::null_mut(),
                        rest_x,
                        rest_y + frame.y_offset_px,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
                    );
                }
            }
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = unsafe { zeroed() };
            let dc = unsafe { BeginPaint(hwnd, &raw mut ps) };
            if !dc.is_null() {
                let st = state.borrow();
                paint_prompt(hwnd, dc, &st);
                unsafe { EndPaint(hwnd, &raw mut ps) };
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn handle_prompt_hit(hwnd: HWND, state: &RefCell<PromptState>, hit: Option<PromptHit>) {
    let Some(hit) = hit else {
        return;
    };
    match hit {
        PromptHit::ToggleReveal => {
            {
                let mut st = state.borrow_mut();
                st.reveal_password = !st.reveal_password;
            }
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
        }
        PromptHit::Close | PromptHit::NotNow => {
            let parent_state = state.borrow().parent_state.upgrade();
            if let Some(ps) = parent_state {
                ps.borrow_mut()
                    .commands
                    .push_back(UiCommand::DismissPasswordPrompt);
            }
        }
        PromptHit::Save => {
            let (parent_state, model) = {
                let st = state.borrow();
                (st.parent_state.upgrade(), st.model.clone())
            };
            if let (Some(ps), Some(m)) = (parent_state, model) {
                ps.borrow_mut()
                    .commands
                    .push_back(UiCommand::SaveCapturedPassword {
                        origin_url: m.origin_url,
                        username: m.username,
                        password: m.password,
                    });
            }
        }
    }
}

#[allow(clippy::too_many_lines)]
fn paint_prompt(hwnd: HWND, target_dc: windows_sys::Win32::Graphics::Gdi::HDC, st: &PromptState) {
    let mut client: RECT = unsafe { zeroed() };
    unsafe { GetClientRect(hwnd, &raw mut client) };
    let w = client.right.max(1);
    let h = client.bottom.max(1);
    let dpi = st.dpi.max(96);
    let scale = |v: u32| to_i32(scale_px_for_dpi(v, dpi)).unwrap_or(0);
    let layout = PromptLayout::compute();

    unsafe {
        let mem_dc = CreateCompatibleDC(target_dc);
        if mem_dc.is_null() {
            return;
        }
        let bmp = CreateCompatibleBitmap(target_dc, w, h);
        if bmp.is_null() {
            DeleteDC(mem_dc);
            return;
        }
        let old_bmp = SelectObject(mem_dc, bmp.cast());
        let saved = SaveDC(mem_dc);

        // Card background + hairline border.
        let bg_rect = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        SelectObject(mem_dc, GetStockObject(DC_BRUSH));
        SetDCBrushColor(mem_dc, color_from_u32(colors::TOOLBAR_BG));
        FillRect(mem_dc, &raw const bg_rect, GetStockObject(DC_BRUSH));

        let border_pen = CreatePen(
            PS_SOLID,
            1,
            color_from_u32(colors::OMNIBOX_BORDER_UNFOCUSED),
        );
        if !border_pen.is_null() {
            let old_pen = SelectObject(mem_dc, border_pen.cast());
            SelectObject(mem_dc, GetStockObject(NULL_BRUSH));
            let corner = scale(CORNER_DIAMETER_PX);
            RoundRect(mem_dc, 0, 0, w - 1, h - 1, corner, corner);
            SelectObject(mem_dc, old_pen);
            DeleteObject(border_pen.cast());
        }

        // Key icon circle on top-left.
        let badge_pen = CreatePen(PS_SOLID, 1, color_from_u32(colors::BORDER_SUBTLE));
        if !badge_pen.is_null() {
            SelectObject(mem_dc, badge_pen.cast());
            SetDCBrushColor(mem_dc, color_from_u32(0x001B_1C24));
            SelectObject(mem_dc, GetStockObject(DC_BRUSH));
            Ellipse(mem_dc, scale(16), scale(14), scale(48), scale(46));
            DeleteObject(badge_pen.cast());
        }
        let key_pen = CreatePen(PS_SOLID, 2, color_from_u32(0x00E4_E4E7));
        if !key_pen.is_null() {
            SelectObject(mem_dc, key_pen.cast());
            SelectObject(mem_dc, GetStockObject(NULL_BRUSH));
            Ellipse(mem_dc, scale(24), scale(26), scale(32), scale(34));
            MoveToEx(mem_dc, scale(32), scale(30), ptr::null_mut());
            LineTo(mem_dc, scale(40), scale(30));
            LineTo(mem_dc, scale(40), scale(34));
            DeleteObject(key_pen.cast());
        }

        // Close button (`X`).
        let close_pressed = st.pressed == Some(PromptHit::Close);
        if st.hovered == Some(PromptHit::Close) || close_pressed {
            SelectObject(mem_dc, GetStockObject(NULL_PEN));
            SelectObject(mem_dc, GetStockObject(DC_BRUSH));
            SetDCBrushColor(
                mem_dc,
                color_from_u32(if close_pressed {
                    0x002E_2F3B
                } else {
                    0x0024_242D
                }),
            );
            let r = layout.close_btn;
            let inset = if close_pressed { scale(1) } else { 0 };
            Ellipse(
                mem_dc,
                scale(r.x1) + inset,
                scale(r.y1) + inset,
                scale(r.x2) - inset,
                scale(r.y2) - inset,
            );
        }
        let x_pen = CreatePen(
            PS_SOLID,
            1,
            color_from_u32(if st.hovered == Some(PromptHit::Close) {
                colors::TEXT_PRIMARY
            } else {
                colors::TEXT_SECONDARY
            }),
        );
        if !x_pen.is_null() {
            SelectObject(mem_dc, x_pen.cast());
            let cx = scale(layout.close_btn.center_x());
            let cy = scale(layout.close_btn.center_y());
            let d = scale(4).max(3);
            MoveToEx(mem_dc, cx - d, cy - d, ptr::null_mut());
            LineTo(mem_dc, cx + d + 1, cy + d + 1);
            MoveToEx(mem_dc, cx + d, cy - d, ptr::null_mut());
            LineTo(mem_dc, cx - d - 1, cy + d + 1);
            DeleteObject(x_pen.cast());
        }

        // Credential container box.
        let cred_pen = CreatePen(PS_SOLID, 1, color_from_u32(colors::BORDER_SUBTLE));
        if !cred_pen.is_null() {
            SelectObject(mem_dc, cred_pen.cast());
            SelectObject(mem_dc, GetStockObject(DC_BRUSH));
            SetDCBrushColor(mem_dc, color_from_u32(colors::NATIVE_HOME_BG));
            let r = layout.cred_box;
            let rad = scale(18);
            RoundRect(
                mem_dc,
                scale(r.x1),
                scale(r.y1),
                scale(r.x2),
                scale(r.y2),
                rad,
                rad,
            );
            DeleteObject(cred_pen.cast());
        }

        // Reveal/Hide small pill button.
        let rev_hover = st.hovered == Some(PromptHit::ToggleReveal);
        let rev_press = st.pressed == Some(PromptHit::ToggleReveal);
        let rev_pen = CreatePen(PS_SOLID, 1, color_from_u32(0x002C_2D38));
        if !rev_pen.is_null() {
            SelectObject(mem_dc, rev_pen.cast());
            SelectObject(mem_dc, GetStockObject(DC_BRUSH));
            SetDCBrushColor(
                mem_dc,
                color_from_u32(if rev_press {
                    0x002F_3040
                } else if rev_hover {
                    0x0026_2733
                } else {
                    0x001A_1B24
                }),
            );
            let r = layout.reveal_btn;
            let inset = if rev_press { scale(1) } else { 0 };
            let pill = scale(22);
            RoundRect(
                mem_dc,
                scale(r.x1) + inset,
                scale(r.y1) + inset,
                scale(r.x2) - inset,
                scale(r.y2) - inset,
                pill,
                pill,
            );
            DeleteObject(rev_pen.cast());
        }

        // "Not now" secondary pill button.
        let not_now_hover = st.hovered == Some(PromptHit::NotNow);
        let not_now_press = st.pressed == Some(PromptHit::NotNow);
        let nn_pen = CreatePen(PS_SOLID, 1, color_from_u32(0x0034_3544));
        if !nn_pen.is_null() {
            SelectObject(mem_dc, nn_pen.cast());
            SelectObject(mem_dc, GetStockObject(DC_BRUSH));
            SetDCBrushColor(
                mem_dc,
                color_from_u32(if not_now_press {
                    0x002E_3040
                } else if not_now_hover {
                    0x0025_2632
                } else {
                    0x001A_1B24
                }),
            );
            let r = layout.not_now_btn;
            let inset = if not_now_press { scale(1) } else { 0 };
            let pill = scale(r.height());
            RoundRect(
                mem_dc,
                scale(r.x1) + inset,
                scale(r.y1) + inset,
                scale(r.x2) - inset,
                scale(r.y2) - inset,
                pill,
                pill,
            );
            DeleteObject(nn_pen.cast());
        }

        // "Save" / "Update" primary light-gray pill button.
        let save_hover = st.hovered == Some(PromptHit::Save);
        let save_press = st.pressed == Some(PromptHit::Save);
        SelectObject(mem_dc, GetStockObject(NULL_PEN));
        SelectObject(mem_dc, GetStockObject(DC_BRUSH));
        SetDCBrushColor(
            mem_dc,
            color_from_u32(if save_press {
                0x00D4_D4D8
            } else if save_hover {
                0x00F4_F4F5
            } else {
                0x00E4_E4E7
            }),
        );
        let sr = layout.save_btn;
        let s_inset = if save_press { scale(1) } else { 0 };
        let sp = scale(sr.height());
        RoundRect(
            mem_dc,
            scale(sr.x1) + s_inset,
            scale(sr.y1) + s_inset,
            scale(sr.x2) - s_inset,
            scale(sr.y2) - s_inset,
            sp,
            sp,
        );

        // Text rendering.
        if !st.ui_font.is_null() {
            SelectObject(mem_dc, st.ui_font.cast());
        }
        SetBkMode(mem_dc, i32::from_ne_bytes(TRANSPARENT.to_ne_bytes()));
        if let Some(m) = &st.model {
            let heading = if m.is_update {
                "Update password?"
            } else {
                "Save password?"
            };
            draw_text(
                mem_dc,
                heading,
                RECT {
                    left: scale(58),
                    top: scale(13),
                    right: scale(layout.close_btn.x1 - 6),
                    bottom: scale(33),
                },
                colors::TEXT_PRIMARY,
                DT_LEFT_ELLIPSIS,
            );
            draw_text(
                mem_dc,
                &m.host_label,
                RECT {
                    left: scale(58),
                    top: scale(33),
                    right: scale(layout.close_btn.x1 - 6),
                    bottom: scale(51),
                },
                colors::TEXT_SECONDARY,
                DT_LEFT_ELLIPSIS,
            );

            let user_text = if m.username.is_empty() {
                "(no username)"
            } else {
                m.username.as_str()
            };
            draw_text(
                mem_dc,
                user_text,
                RECT {
                    left: scale(26),
                    top: scale(68),
                    right: scale(layout.cred_box.x2 - 10),
                    bottom: scale(89),
                },
                if m.username.is_empty() {
                    colors::ICON_MUTED
                } else {
                    colors::TEXT_PRIMARY
                },
                DT_LEFT_ELLIPSIS,
            );

            let pass_text = if st.reveal_password {
                m.password.as_str()
            } else {
                "••••••••••••"
            };
            draw_text(
                mem_dc,
                pass_text,
                RECT {
                    left: scale(26),
                    top: scale(91),
                    right: scale(layout.reveal_btn.x1 - 8),
                    bottom: scale(113),
                },
                colors::TEXT_SECONDARY,
                DT_LEFT_ELLIPSIS,
            );

            draw_text(
                mem_dc,
                if st.reveal_password { "Hide" } else { "Show" },
                RECT {
                    left: scale(layout.reveal_btn.x1),
                    top: scale(layout.reveal_btn.y1),
                    right: scale(layout.reveal_btn.x2),
                    bottom: scale(layout.reveal_btn.y2),
                },
                colors::TEXT_SECONDARY,
                DT_CENTER_VCENTER,
            );

            draw_text(
                mem_dc,
                "Not now",
                RECT {
                    left: scale(layout.not_now_btn.x1),
                    top: scale(layout.not_now_btn.y1),
                    right: scale(layout.not_now_btn.x2),
                    bottom: scale(layout.not_now_btn.y2),
                },
                0x00E4_E4E7,
                DT_CENTER_VCENTER,
            );

            draw_text(
                mem_dc,
                if m.is_update { "Update" } else { "Save" },
                RECT {
                    left: scale(layout.save_btn.x1),
                    top: scale(layout.save_btn.y1),
                    right: scale(layout.save_btn.x2),
                    bottom: scale(layout.save_btn.y2),
                },
                0x000C_0C0F,
                DT_CENTER_VCENTER,
            );
        }

        BitBlt(target_dc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
        RestoreDC(mem_dc, saved);
        SelectObject(mem_dc, old_bmp);
        DeleteObject(bmp.cast());
        DeleteDC(mem_dc);
    }
}

unsafe fn draw_text(
    dc: windows_sys::Win32::Graphics::Gdi::HDC,
    text: &str,
    mut rect: RECT,
    color: u32,
    flags: u32,
) {
    if text.is_empty() || rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    let mut wide = to_wide_null(text);
    unsafe {
        SetTextColor(dc, color_from_u32(color));
        DrawTextW(dc, wide.as_mut_ptr(), -1, &raw mut rect, flags);
    }
}

#[cfg(test)]
mod tests {
    use super::{PromptHit, PromptLayout};

    #[test]
    fn prompt_layout_hit_tests_all_controls() {
        let layout = PromptLayout::compute();
        assert_eq!(
            layout.hit_test(layout.save_btn.center_x(), layout.save_btn.center_y()),
            Some(PromptHit::Save)
        );
        assert_eq!(
            layout.hit_test(layout.not_now_btn.center_x(), layout.not_now_btn.center_y()),
            Some(PromptHit::NotNow)
        );
        assert_eq!(
            layout.hit_test(layout.reveal_btn.center_x(), layout.reveal_btn.center_y()),
            Some(PromptHit::ToggleReveal)
        );
        assert_eq!(
            layout.hit_test(layout.close_btn.center_x(), layout.close_btn.center_y()),
            Some(PromptHit::Close)
        );
        assert_eq!(layout.hit_test(2, 2), None);
    }
}
