//! Floating CPU-rendered omnibox autocomplete popup (`WS_EX_NOACTIVATE | WS_EX_LAYERED`)
//! anchored beneath the URL bar with DWM-composited enter/exit fade+slide and smooth
//! selection highlight glide.

use super::{
    DT_LEFT_ELLIPSIS, SharedWindowState, client_area_animations_enabled, color_from_u32,
    scale_px_for_dpi, to_i32, to_wide_null, unpack_signed_coord,
};
use crate::model::{OmniboxPopupItem, OmniboxPopupKind, UiCommand, UiError};
use crate::motion::{AnimatedFloat, EaseCurve, PopupTransition, durations, lerp_rgb};
use crate::theme::colors;
use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr;
use std::rc::{Rc, Weak};
use std::sync::Once;
use std::time::Instant;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateRoundRectRgn,
    DC_BRUSH, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetStockObject, HFONT,
    InvalidateRect, NULL_BRUSH, NULL_PEN, PAINTSTRUCT, PS_SOLID, RestoreDC, RoundRect, SRCCOPY,
    SaveDC, SelectObject, SetBkMode, SetDCBrushColor, SetTextColor, SetWindowRgn, TRANSPARENT,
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
const POPUP_ANIM_TIMER: usize = 0x5051;
const ROW_HEIGHT_PX: u32 = 36;
const EDGE_PADDING_PX: u32 = 6;
const CORNER_DIAMETER_PX: u32 = 22;
const PILL_CORNER_DIAMETER_PX: u32 = 16;
const SLIDE_OFFSET_LOGICAL_PX: i32 = -6;

static REGISTER_POPUP_CLASS: Once = Once::new();
const POPUP_CLASS_NAME: &[u16] = &[
    b'P' as u16,
    b'e' as u16,
    b't' as u16,
    b'a' as u16,
    b'l' as u16,
    b'O' as u16,
    b'm' as u16,
    b'n' as u16,
    b'i' as u16,
    b'P' as u16,
    b'o' as u16,
    b'p' as u16,
    b'u' as u16,
    b'p' as u16,
    0,
];

#[allow(clippy::struct_excessive_bools)]
struct PopupState {
    parent_hwnd: HWND,
    parent_state: Weak<RefCell<SharedWindowState>>,
    items: Vec<OmniboxPopupItem>,
    selected: Option<usize>,
    hovered: Option<usize>,
    typed_query: String,
    ui_font: HFONT,
    dpi: u32,
    visible: bool,
    tracking_mouse: bool,
    transition: PopupTransition,
    highlight_y: AnimatedFloat,
    highlight_vis: AnimatedFloat,
    highlight_selected: AnimatedFloat,
    rest_x: i32,
    rest_y: i32,
    last_w: i32,
    last_h: i32,
    timer_armed: bool,
}

impl PopupState {
    fn has_active_anim(&self) -> bool {
        self.transition.is_animating()
            || self.highlight_y.is_active()
            || self.highlight_vis.is_active()
            || self.highlight_selected.is_active()
    }

    fn sync_timer(&mut self, hwnd: HWND) {
        let active = self.has_active_anim();
        // SAFETY: Timer belongs to this owned popup HWND on the UI thread.
        unsafe {
            if active && !self.timer_armed {
                self.timer_armed =
                    SetTimer(hwnd, POPUP_ANIM_TIMER, durations::FRAME_INTERVAL_MS, None) != 0;
            } else if !active && self.timer_armed {
                KillTimer(hwnd, POPUP_ANIM_TIMER);
                self.timer_armed = false;
            }
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn update_highlight_target(&mut self, now: Instant) {
        let enabled = client_area_animations_enabled();
        let active_idx = self.selected.or(self.hovered);
        let is_selected = self.selected.is_some();
        if let Some(idx) = active_idx {
            let row_top = row_top_px(idx, self.dpi) as f32;
            if self.highlight_vis.target() <= 0.01 {
                self.highlight_y.snap(row_top);
            } else {
                self.highlight_y.animate_to(
                    row_top,
                    now,
                    durations::INSTANT,
                    EaseCurve::Standard,
                    enabled,
                );
            }
            self.highlight_vis.animate_to(
                1.0,
                now,
                durations::INSTANT,
                EaseCurve::OutExpo,
                enabled,
            );
            self.highlight_selected.animate_to(
                if is_selected { 1.0 } else { 0.0 },
                now,
                durations::INSTANT,
                EaseCurve::Standard,
                enabled,
            );
        } else {
            self.highlight_vis
                .animate_to(0.0, now, durations::FAST, EaseCurve::Standard, enabled);
        }
    }
}

pub(super) struct OmniboxPopup {
    hwnd: HWND,
    state: Rc<RefCell<PopupState>>,
    state_raw: *const RefCell<PopupState>,
}

impl OmniboxPopup {
    pub(super) fn new(
        parent_hwnd: HWND,
        parent_state: &Rc<RefCell<SharedWindowState>>,
        ui_font: HFONT,
        dpi: u32,
    ) -> Result<Self, UiError> {
        // SAFETY: Registers window class once per process on the UI thread.
        let hinstance = unsafe { GetModuleHandleW(ptr::null()) };
        REGISTER_POPUP_CLASS.call_once(|| unsafe {
            let wc = WNDCLASSEXW {
                cbSize: u32::try_from(size_of::<WNDCLASSEXW>()).unwrap_or(0),
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(popup_wnd_proc),
                hInstance: hinstance,
                hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
                lpszClassName: POPUP_CLASS_NAME.as_ptr(),
                ..zeroed()
            };
            RegisterClassExW(&raw const wc);
        });

        let slide_phys = -to_i32(scale_px_for_dpi(
            SLIDE_OFFSET_LOGICAL_PX.unsigned_abs(),
            dpi,
        ))
        .unwrap_or(6);
        let state = Rc::new(RefCell::new(PopupState {
            parent_hwnd,
            parent_state: Rc::downgrade(parent_state),
            items: Vec::new(),
            selected: None,
            hovered: None,
            typed_query: String::new(),
            ui_font,
            dpi,
            visible: false,
            tracking_mouse: false,
            transition: PopupTransition::new(slide_phys),
            highlight_y: AnimatedFloat::new(0.0),
            highlight_vis: AnimatedFloat::new(0.0),
            highlight_selected: AnimatedFloat::new(0.0),
            rest_x: 0,
            rest_y: 0,
            last_w: 0,
            last_h: 0,
            timer_armed: false,
        }));
        let state_raw = Rc::into_raw(Rc::clone(&state));
        // SAFETY: Popup window is owned by `parent_hwnd` and runs strictly on the UI thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                POPUP_CLASS_NAME.as_ptr(),
                ptr::null(),
                WS_POPUP | WS_CLIPSIBLINGS,
                0,
                0,
                320,
                100,
                parent_hwnd,
                ptr::null_mut(),
                hinstance,
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            // SAFETY: Clean up leaked Rc clone on window creation failure.
            unsafe { drop(Rc::from_raw(state_raw)) };
            return Err(UiError::WindowCreationFailed(
                "CreateWindowExW failed for omnibox popup".to_owned(),
            ));
        }
        // SAFETY: `state_raw` stays alive until `OmniboxPopup::drop`.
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

    pub(super) fn is_visible(&self) -> bool {
        self.state.borrow().visible
    }

    pub(super) fn show(
        &self,
        anchor: RECT,
        typed_query: &str,
        items: Vec<OmniboxPopupItem>,
        select_first: bool,
    ) {
        if items.is_empty() {
            self.hide();
            return;
        }
        let now = Instant::now();
        let enabled = client_area_animations_enabled();
        let (rest_x, rest_y, width, height, radius, size_changed, frame) = {
            let mut st = self.state.borrow_mut();
            st.selected = (select_first && !items.is_empty()).then_some(0);
            st.hovered = None;
            typed_query.clone_into(&mut st.typed_query);
            st.items = items;
            st.visible = true;

            let row_count = u32::try_from(st.items.len()).unwrap_or(1);
            let logical_h = EDGE_PADDING_PX * 2 + row_count * ROW_HEIGHT_PX;
            let width = (anchor.right - anchor.left).max(200);
            let height = to_i32(scale_px_for_dpi(logical_h, st.dpi)).unwrap_or(120);
            let gap = to_i32(scale_px_for_dpi(4, st.dpi)).unwrap_or(4);
            let radius = to_i32(scale_px_for_dpi(CORNER_DIAMETER_PX, st.dpi)).unwrap_or(22);
            let size_changed = width != st.last_w || height != st.last_h;
            st.rest_x = anchor.left;
            st.rest_y = anchor.bottom + gap;
            st.last_w = width;
            st.last_h = height;

            st.transition.show(now, enabled);
            st.update_highlight_target(now);
            st.sync_timer(self.hwnd);
            let frame = st.transition.sample(now);
            (
                st.rest_x,
                st.rest_y,
                width,
                height,
                radius,
                size_changed,
                frame,
            )
        };

        // SAFETY: Positioning, rounding, layering, and revealing owned `WS_EX_NOACTIVATE` popup.
        unsafe {
            SetLayeredWindowAttributes(self.hwnd, 0, frame.alpha, LWA_ALPHA);
            SetWindowPos(
                self.hwnd,
                HWND_TOP,
                rest_x,
                rest_y + frame.y_offset_px,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            if size_changed {
                let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, radius, radius);
                if !region.is_null() && SetWindowRgn(self.hwnd, region, 1) == 0 {
                    DeleteObject(region);
                }
            }
            InvalidateRect(self.hwnd, ptr::null(), 0);
        }
    }

    pub(super) fn hide(&self) {
        let now = Instant::now();
        let enabled = client_area_animations_enabled();
        let hide_now = {
            let mut st = self.state.borrow_mut();
            let was_open = st.visible || st.transition.is_window_shown();
            st.visible = false;
            st.selected = None;
            st.hovered = None;
            st.typed_query.clear();
            if !was_open {
                return;
            }
            let immediate = st.transition.hide(now, enabled);
            if immediate {
                st.items.clear();
                st.highlight_vis.snap(0.0);
            }
            st.sync_timer(self.hwnd);
            immediate
        };
        if hide_now {
            // SAFETY: Hides live popup window owned by this thread.
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
    }

    pub(super) fn move_selection(&self, delta: isize) -> Option<String> {
        let now = Instant::now();
        let mut st = self.state.borrow_mut();
        if !st.visible || st.items.is_empty() {
            return None;
        }
        let len = st.items.len();
        st.selected = match (st.selected, delta >= 0) {
            (None, true) => Some(0),
            (None, false) => Some(len - 1),
            (Some(i), true) => (i + 1 < len).then_some(i + 1),
            (Some(i), false) => i.checked_sub(1),
        };
        st.update_highlight_target(now);
        st.sync_timer(self.hwnd);
        let replacement = st
            .selected
            .and_then(|idx| st.items.get(idx).map(|item| item.edit_text.clone()))
            .unwrap_or_else(|| st.typed_query.clone());
        drop(st);
        // SAFETY: `self.hwnd` is live on this thread.
        unsafe { InvalidateRect(self.hwnd, ptr::null(), 0) };
        Some(replacement)
    }

    pub(super) fn active_item(&self) -> Option<OmniboxPopupItem> {
        let st = self.state.borrow();
        st.selected.and_then(|idx| st.items.get(idx).cloned())
    }
}

impl Drop for OmniboxPopup {
    fn drop(&mut self) {
        if !self.hwnd.is_null() {
            // SAFETY: Kill timer and clear user data before destroying popup window.
            unsafe {
                KillTimer(self.hwnd, POPUP_ANIM_TIMER);
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
            self.hwnd = ptr::null_mut();
        }
        if !self.state_raw.is_null() {
            // SAFETY: Reclaims Rc clone stored in GWLP_USERDATA.
            unsafe { drop(Rc::from_raw(self.state_raw)) };
            self.state_raw = ptr::null();
        }
    }
}

fn row_top_px(idx: usize, dpi: u32) -> i32 {
    let top = to_i32(scale_px_for_dpi(EDGE_PADDING_PX, dpi)).unwrap_or(6);
    let row_h = to_i32(scale_px_for_dpi(ROW_HEIGHT_PX, dpi)).unwrap_or(36);
    top + i32::try_from(idx).unwrap_or(0).saturating_mul(row_h)
}

fn row_index_at(y: i32, dpi: u32, count: usize) -> Option<usize> {
    let top = to_i32(scale_px_for_dpi(EDGE_PADDING_PX, dpi)).unwrap_or(6);
    let row_h = to_i32(scale_px_for_dpi(ROW_HEIGHT_PX, dpi)).unwrap_or(36);
    if y < top || row_h <= 0 {
        return None;
    }
    let idx = usize::try_from((y - top) / row_h).ok()?;
    (idx < count).then_some(idx)
}

#[allow(clippy::too_many_lines)]
unsafe extern "system" fn popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state_ptr =
        // SAFETY: `GWLP_USERDATA` points to `RefCell<PopupState>` while popup is alive.
        unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<PopupState>;

    if state_ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: Valid on UI thread for popup lifetime.
    let state = unsafe { &*state_ptr };

    match msg {
        windows_sys::Win32::UI::WindowsAndMessaging::WM_SETCURSOR
            if super::pointer_cursor::client_point(hwnd, wparam, lparam).is_some_and(
                |(_, y)| {
                    state.try_borrow().is_ok_and(|st| {
                        st.visible
                            && row_index_at(to_i32(y).unwrap_or(i32::MAX), st.dpi, st.items.len())
                                .is_some()
                    })
                },
            ) =>
        {
            super::pointer_cursor::show(hwnd);
            1
        }
        WM_MOUSEACTIVATE => isize::try_from(MA_NOACTIVATE).unwrap_or(3),
        WM_LBUTTONDOWN => 0,
        WM_MOUSEMOVE => {
            let y = unpack_signed_coord(lparam >> 16);
            let now = Instant::now();
            let mut st = state.borrow_mut();
            if !st.visible {
                return 0;
            }
            let next_hover = row_index_at(y, st.dpi, st.items.len());
            if !st.tracking_mouse {
                st.tracking_mouse = true;
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: u32::try_from(size_of::<TRACKMOUSEEVENT>()).unwrap_or(0),
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe { TrackMouseEvent(&raw mut tme) };
            }
            if st.hovered != next_hover {
                st.hovered = next_hover;
                st.update_highlight_target(now);
                st.sync_timer(hwnd);
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            0
        }
        WM_MOUSELEAVE => {
            let now = Instant::now();
            let mut st = state.borrow_mut();
            st.tracking_mouse = false;
            if st.hovered.take().is_some() {
                st.update_highlight_target(now);
                st.sync_timer(hwnd);
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            0
        }
        WM_LBUTTONUP => {
            let y = unpack_signed_coord(lparam >> 16);
            let now = Instant::now();
            let enabled = client_area_animations_enabled();
            let (clicked, hide_now, parent_hwnd, parent_state) = {
                let mut st = state.borrow_mut();
                let item = if st.visible {
                    row_index_at(y, st.dpi, st.items.len())
                        .and_then(|idx| st.items.get(idx).cloned())
                } else {
                    None
                };
                let mut immediate = false;
                if item.is_some() {
                    st.visible = false;
                    st.selected = None;
                    st.hovered = None;
                    immediate = st.transition.hide(now, enabled);
                    if immediate {
                        st.items.clear();
                        st.highlight_vis.snap(0.0);
                    }
                    st.sync_timer(hwnd);
                }
                (item, immediate, st.parent_hwnd, st.parent_state.upgrade())
            };
            if let (Some(item), Some(ps)) = (clicked, parent_state) {
                if hide_now {
                    unsafe { ShowWindow(hwnd, SW_HIDE) };
                }
                ps.borrow_mut()
                    .commands
                    .push_back(UiCommand::SelectOmniboxSuggestion(item));
                unsafe {
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(parent_hwnd);
                }
            }
            0
        }
        WM_TIMER if wparam == POPUP_ANIM_TIMER => {
            let now = Instant::now();
            let (finished_exit, frame, rest_x, rest_y, repaint_highlight) = {
                let mut st = state.borrow_mut();
                let finished = st.transition.advance(now);
                let hl_active = st.highlight_y.advance(now)
                    | st.highlight_vis.advance(now)
                    | st.highlight_selected.advance(now);
                let frame = st.transition.sample(now);
                if finished {
                    st.items.clear();
                    st.highlight_vis.snap(0.0);
                }
                st.sync_timer(hwnd);
                (finished, frame, st.rest_x, st.rest_y, hl_active)
            };
            if finished_exit {
                unsafe { ShowWindow(hwnd, SW_HIDE) };
            } else {
                // SAFETY: Animating DWM-composited alpha and subtle Y offset without stealing focus.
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
                    if repaint_highlight {
                        InvalidateRect(hwnd, ptr::null(), 0);
                    }
                }
            }
            0
        }
        WM_PAINT => {
            paint_popup(hwnd, &state.borrow(), Instant::now());
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn paint_popup(hwnd: HWND, state: &PopupState, now: Instant) {
    let mut ps: PAINTSTRUCT = unsafe { zeroed() };
    let hdc = unsafe { BeginPaint(hwnd, &raw mut ps) };
    if hdc.is_null() {
        return;
    }
    let mut rect: RECT = unsafe { zeroed() };
    if unsafe { GetClientRect(hwnd, &raw mut rect) } == 0 || rect.right <= 0 || rect.bottom <= 0 {
        unsafe { EndPaint(hwnd, &raw const ps) };
        return;
    }

    let w = rect.right;
    let h = rect.bottom;
    // SAFETY: Offscreen GDI DC/bitmap scoped strictly to this paint pass.
    unsafe {
        let mem_dc = CreateCompatibleDC(hdc);
        let mem_bmp = if mem_dc.is_null() {
            ptr::null_mut()
        } else {
            CreateCompatibleBitmap(hdc, w, h)
        };
        let draw_dc = if !mem_dc.is_null() && !mem_bmp.is_null() {
            let old = SelectObject(mem_dc, mem_bmp.cast());
            paint_popup_contents(mem_dc, rect, state, now);
            BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
            SelectObject(mem_dc, old);
            DeleteObject(mem_bmp.cast());
            DeleteDC(mem_dc);
            None
        } else {
            if !mem_dc.is_null() {
                DeleteDC(mem_dc);
            }
            Some(hdc)
        };
        if let Some(fallback_dc) = draw_dc {
            paint_popup_contents(fallback_dc, rect, state, now);
        }
        EndPaint(hwnd, &raw const ps);
    }
}

#[allow(clippy::cast_possible_truncation)]
unsafe fn paint_popup_contents(
    dc: windows_sys::Win32::Graphics::Gdi::HDC,
    rect: RECT,
    state: &PopupState,
    now: Instant,
) {
    let scale = |v: u32| to_i32(scale_px_for_dpi(v, state.dpi)).unwrap_or(0);
    let saved = unsafe { SaveDC(dc) };
    if saved == 0 {
        return;
    }
    unsafe {
        let brush = GetStockObject(DC_BRUSH);
        SetDCBrushColor(dc, color_from_u32(colors::TAB_HOVER_FILL));
        FillRect(dc, &raw const rect, brush);

        let pen = CreatePen(PS_SOLID, 1, color_from_u32(colors::BORDER_SUBTLE));
        let radius = scale(CORNER_DIAMETER_PX);
        SelectObject(dc, pen.cast());
        SelectObject(dc, GetStockObject(NULL_BRUSH));
        RoundRect(dc, 0, 0, rect.right, rect.bottom, radius, radius);
        DeleteObject(pen.cast());

        let row_h = scale(ROW_HEIGHT_PX);
        // Paint gliding highlight pill behind icons & text for silky hover/keyboard navigation.
        let hl_vis = state.highlight_vis.value(now).clamp(0.0, 1.0);
        if hl_vis > 0.02 && !state.items.is_empty() {
            let hl_sel = state.highlight_selected.value(now).clamp(0.0, 1.0);
            let pill_top = state.highlight_y.value(now).round() as i32;
            let inset_x = scale(6);
            let inset_y = scale(2);
            let pill_r = scale(PILL_CORNER_DIAMETER_PX);
            let target_fill = lerp_rgb(0x26_26_2E, 0x30_32_49, hl_sel);
            let pill_fill = lerp_rgb(colors::TAB_HOVER_FILL, target_fill, hl_vis);
            SelectObject(dc, brush);
            SelectObject(dc, GetStockObject(NULL_PEN));
            SetDCBrushColor(dc, color_from_u32(pill_fill));
            RoundRect(
                dc,
                inset_x,
                pill_top + inset_y,
                rect.right - inset_x,
                pill_top + row_h - inset_y,
                pill_r,
                pill_r,
            );
            if hl_sel * hl_vis > 0.08 {
                let accent = RECT {
                    left: scale(11),
                    right: scale(13),
                    top: pill_top + scale(8),
                    bottom: pill_top + row_h - scale(8),
                };
                SetDCBrushColor(
                    dc,
                    color_from_u32(lerp_rgb(pill_fill, colors::ACCENT_INDIGO, hl_sel * hl_vis)),
                );
                FillRect(dc, &raw const accent, brush);
            }
        }

        if !state.ui_font.is_null() {
            SelectObject(dc, state.ui_font.cast());
        }
        SetBkMode(dc, i32::try_from(TRANSPARENT).unwrap_or(1));

        let mut row_y = scale(EDGE_PADDING_PX);
        for item in &state.items {
            let row_rect = RECT {
                left: 0,
                top: row_y,
                right: rect.right,
                bottom: row_y + row_h,
            };
            paint_popup_row(dc, row_rect, item, scale);
            row_y += row_h;
        }
        RestoreDC(dc, saved);
    }
}

unsafe fn paint_popup_row(
    dc: windows_sys::Win32::Graphics::Gdi::HDC,
    row_rect: RECT,
    item: &OmniboxPopupItem,
    scale: impl Fn(u32) -> i32,
) {
    unsafe {
        let icon_center_x = row_rect.left + scale(28);
        let icon_center_y = (row_rect.top + row_rect.bottom) / 2;
        paint_popup_icon(dc, item.kind, icon_center_x, icon_center_y, &scale);

        let text_left = row_rect.left + scale(46);
        let text_right = row_rect.right - scale(16);
        let mut primary_wide: Vec<u16> = item.primary_text.encode_utf16().collect();
        let primary_len = i32::try_from(primary_wide.len()).unwrap_or(i32::MAX);
        let mut primary_box = RECT {
            left: text_left,
            top: row_rect.top,
            right: text_right,
            bottom: row_rect.bottom,
        };
        SetTextColor(dc, color_from_u32(colors::TEXT_PRIMARY));
        if !primary_wide.is_empty() {
            DrawTextW(
                dc,
                primary_wide.as_mut_ptr(),
                primary_len,
                &raw mut primary_box,
                DT_LEFT_ELLIPSIS,
            );
        }

        if !item.secondary_text.is_empty() && text_left < text_right {
            let mut extent: SIZE = zeroed();
            windows_sys::Win32::Graphics::Gdi::GetTextExtentPoint32W(
                dc,
                primary_wide.as_ptr(),
                primary_len,
                &raw mut extent,
            );
            let sec_left = (text_left + extent.cx).min(text_right);
            if sec_left + scale(12) < text_right {
                let secondary = format!("  -  {}", item.secondary_text);
                let mut sec_wide = to_wide_null(&secondary);
                let mut sec_box = RECT {
                    left: sec_left,
                    top: row_rect.top,
                    right: text_right,
                    bottom: row_rect.bottom,
                };
                SetTextColor(dc, color_from_u32(colors::TEXT_SECONDARY));
                DrawTextW(
                    dc,
                    sec_wide.as_mut_ptr(),
                    -1,
                    &raw mut sec_box,
                    DT_LEFT_ELLIPSIS,
                );
            }
        }
    }
}

unsafe fn paint_popup_icon(
    dc: windows_sys::Win32::Graphics::Gdi::HDC,
    kind: OmniboxPopupKind,
    cx: i32,
    cy: i32,
    scale: impl Fn(u32) -> i32,
) {
    use windows_sys::Win32::Graphics::Gdi::{Ellipse, LineTo, MoveToEx};
    let pen = unsafe { CreatePen(PS_SOLID, 1, color_from_u32(colors::TEXT_SECONDARY)) };
    if pen.is_null() {
        return;
    }
    // SAFETY: Pen and NULL_BRUSH stay valid inside scoped GDI SaveDC / DeleteObject.
    unsafe {
        let old_pen = SelectObject(dc, pen.cast());
        let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
        let r = scale(7).max(4);
        match kind {
            OmniboxPopupKind::Site => {
                Ellipse(dc, cx - r, cy - r, cx + r, cy + r);
                MoveToEx(dc, cx - r + 1, cy, ptr::null_mut());
                LineTo(dc, cx + r - 1, cy);
                Ellipse(dc, cx - r / 2, cy - r, cx + r / 2, cy + r);
            }
            OmniboxPopupKind::SearchEngine => {
                let glass_r = scale(5).max(3);
                Ellipse(
                    dc,
                    cx - glass_r - 1,
                    cy - glass_r - 1,
                    cx + glass_r - 1,
                    cy + glass_r - 1,
                );
                MoveToEx(dc, cx + glass_r / 2, cy + glass_r / 2, ptr::null_mut());
                LineTo(dc, cx + r, cy + r);
            }
            OmniboxPopupKind::PastSearch => {
                Ellipse(dc, cx - r, cy - r, cx + r, cy + r);
                MoveToEx(dc, cx, cy - r + 3, ptr::null_mut());
                LineTo(dc, cx, cy);
                LineTo(dc, cx + r - 3, cy + 2);
            }
        }
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        DeleteObject(pen.cast());
    }
}

pub(super) fn omnibox_anchor_rect(
    hwnd: HWND,
    omnibox_rect: crate::theme::RectPx,
    dpi: u32,
) -> RECT {
    let mut top_left = POINT {
        x: to_i32(scale_px_for_dpi(omnibox_rect.x1, dpi)).unwrap_or(0),
        y: to_i32(scale_px_for_dpi(omnibox_rect.y1, dpi)).unwrap_or(0),
    };
    let mut bottom_right = POINT {
        x: to_i32(scale_px_for_dpi(omnibox_rect.x2, dpi)).unwrap_or(400),
        y: to_i32(scale_px_for_dpi(omnibox_rect.y2, dpi)).unwrap_or(68),
    };
    // SAFETY: Converts child client coordinates of `hwnd` into screen coordinates.
    unsafe {
        windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &raw mut top_left);
        windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &raw mut bottom_right);
    }
    RECT {
        left: top_left.x,
        top: top_left.y,
        right: bottom_right.x,
        bottom: bottom_right.y,
    }
}
