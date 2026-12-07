//! Theme gallery and custom gradient controls for native Home.

use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::ptr;
use std::sync::Arc;

use super::{
    CANCEL, EM_SETLIMITTEXT, Editor, EditorResult, FORM_WIDTH, PageLayout, RESET, Region, SAVE,
    SECTION_TITLE, STATUS, TITLE, add_item, checked, client_rect, map_units, notify_owner, rounded,
    scrolled, selected, send, set_checked, set_text, status, style, text,
};
use crate::canvas::PixelCanvas;
use crate::ntp_state::{
    AmbientPreset, GradientEffect, HomeGradient, NewTabBackground, WallpaperTexture,
};
use crate::platform::win32::color_from_u32;
use crate::platform::win32::history_view::draw_text_rect;
use crate::platform::win32::history_view::paint_rect_rounded;
use crate::platform::win32::{branding, home_view::paint_home_background};
use crate::theme::{RectPx, RgbHex, colors};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateRoundRectRgn, DC_BRUSH, DIB_RGB_COLORS,
    DeleteObject, ExtSelectClipRgn, FillRect, GetStockObject, HDC, RDW_ALLCHILDREN, RDW_ERASE,
    RDW_INVALIDATE, RGN_AND, RedrawWindow, RestoreDC, SRCCOPY, SaveDC, SelectObject,
    SetDCBrushColor, StretchDIBits,
};
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BS_OWNERDRAW, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST, CBS_HASSTRINGS,
    CBS_OWNERDRAWFIXED, EN_CHANGE, EN_SETFOCUS, ES_AUTOHSCROLL, ES_NUMBER, GetDlgItem,
    WS_CLIPCHILDREN, WS_TABSTOP, WS_VSCROLL,
};

const PRESET: u16 = 200;
const CUSTOM: u16 = 208;
const EFFECT: u16 = 209;
const DIRECTION: u16 = 210;
const DIM: u16 = 211;
pub(super) const MIDDLE: u16 = 212;
const COLOR_INPUT: u16 = 220;
const COLOR_CHIP: u16 = 230;
const PALETTE_LABEL: u16 = 240;
const PALETTE: [RgbHex; 8] = [
    0x12_15_27, 0x51_52_95, 0x80_57_A8, 0x9C_49_75, 0xB5_56_48, 0xB6_7B_45, 0x38_85_72, 0x3C_89_AA,
];
const DIRECTIONS: [&str; 8] = [
    "Right · 0°",
    "Down right · 45°",
    "Down · 90°",
    "Down left · 135°",
    "Left · 180°",
    "Up left · 225°",
    "Up · 270°",
    "Up right · 315°",
];
const STOP_NAMES: [&str; 3] = ["Start", "Middle", "End"];
const THUMB_WIDTH: u32 = 96;
const THUMB_HEIGHT: u32 = 24;
const PREVIEW_W: u32 = 224;
const PREVIEW_MAX_H: u32 = 168;
pub(super) const FORM_HEIGHT: i32 = 300;

pub(super) struct Draft {
    background: RefCell<NewTabBackground>,
    gradient: Cell<HomeGradient>,
    wallpaper: Option<Arc<WallpaperTexture>>,
    scrim: u8,
    stop: Cell<usize>,
    updating: Cell<bool>,
    pixels: RefCell<Vec<u8>>,
}

impl Draft {
    pub(super) fn new(
        prefs: &crate::NewTabPrefs,
        wallpaper: Option<Arc<WallpaperTexture>>,
    ) -> Self {
        Self {
            background: RefCell::new(prefs.background.clone()),
            gradient: Cell::new(prefs.custom_gradient),
            wallpaper,
            scrim: prefs.clamped_scrim_pct(),
            stop: Cell::new(0),
            updating: Cell::new(false),
            pixels: RefCell::new(vec![0; (PREVIEW_W * PREVIEW_MAX_H * 4) as usize]),
        }
    }

    pub(super) fn result(&self) -> EditorResult {
        EditorResult::Background(self.background.borrow().clone(), self.gradient.get())
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn mount(&self, hwnd: HWND, editor: &Editor) -> bool {
        let label = |id, name, bounds| editor.child(hwnd, id, "STATIC", name, 0, bounds);
        let button = |id, name: &str, bounds| {
            editor.child(
                hwnd,
                id,
                "BUTTON",
                name,
                WS_TABSTOP | style(BS_OWNERDRAW),
                bounds,
            )
        };
        let combo = |id, bounds| {
            editor.child(
                hwnd,
                id,
                "COMBOBOX",
                "",
                WS_TABSTOP
                    | WS_VSCROLL
                    | WS_CLIPCHILDREN
                    | style(CBS_DROPDOWNLIST | CBS_OWNERDRAWFIXED | CBS_HASSTRINGS),
                bounds,
            )
        };
        let edit = |id, flags, bounds| {
            editor.child(
                hwnd,
                id,
                "EDIT",
                "",
                WS_TABSTOP | style(ES_AUTOHSCROLL | flags),
                bounds,
            )
        };
        self.updating.set(true);
        let mut mounted = vec![
            label(TITLE, "Background", [0, 2, 183, 29]),
            button(CANCEL, "Cancel", [210, 3, 50, 22]),
            button(SAVE, "Save changes", [267, 3, 75, 22]),
            button(RESET, "Reset custom", [0, 167, 80, 21]),
            label(SECTION_TITLE, "Themes", [13, 9, 190, 15]),
        ];
        for index in 0_u16..8 {
            let preset = preset_choice(index);
            let x = 13 + 80 * i32::from(index % 4);
            let y = 28 + 47 * i32::from(index / 4);
            mounted.push(button(PRESET + index, title(&preset), [x, y, 75, 42]));
        }
        mounted.extend([
            label(SECTION_TITLE, "Custom theme", [13, 134, 186, 15]),
            button(CUSTOM, "Use custom", [246, 130, 83, 20]),
            label(0, "Effect", [13, 158, 103, 12]),
            label(0, "Direction", [124, 158, 112, 12]),
            label(0, "Dim (%)", [252, 158, 73, 12]),
            combo(EFFECT, [13, 173, 105, 95]),
            combo(DIRECTION, [124, 173, 118, 153]),
            edit(DIM, ES_NUMBER, [252, 174, 77, 17]),
            label(0, "Start color", [13, 202, 98, 12]),
            button(MIDDLE, "Middle color", [120, 198, 100, 18]),
            label(0, "End color", [228, 202, 100, 12]),
            label(PALETTE_LABEL, "Palette for Start", [13, 258, 106, 13]),
            label(STATUS, "", [2, 287, 338, 12]),
        ]);
        for index in 0_u16..3 {
            let x = 13 + 107 * i32::from(index);
            mounted.push(button(
                COLOR_CHIP + index,
                STOP_NAMES[usize::from(index)],
                [x, 221, 23, 21],
            ));
            mounted.push(edit(COLOR_INPUT + index, 0, [x + 27, 222, 73, 19]));
            send(hwnd, COLOR_INPUT + index, EM_SETLIMITTEXT, 7, 0);
        }
        for (index, rgb) in (0_u16..).zip(PALETTE) {
            mounted.push(button(
                COLOR_CHIP + 3 + index,
                &format!("Use #{rgb:06X}"),
                [119 + 26 * i32::from(index), 254, 22, 21],
            ));
        }
        if mounted.into_iter().any(HWND::is_null) {
            return false;
        }
        for effect in GradientEffect::ALL {
            add_item(hwnd, EFFECT, effect.label());
        }
        for direction in DIRECTIONS {
            add_item(hwnd, DIRECTION, direction);
        }
        send(hwnd, DIM, EM_SETLIMITTEXT, 2, 0);
        self.load_controls(hwnd);
        self.updating.set(false);
        true
    }

    fn load_controls(&self, hwnd: HWND) {
        let gradient = self.gradient.get();
        let effect = GradientEffect::ALL
            .iter()
            .position(|effect| *effect == gradient.effect)
            .unwrap_or(0);
        send(hwnd, EFFECT, CB_SETCURSEL, effect, 0);
        send(
            hwnd,
            DIRECTION,
            CB_SETCURSEL,
            usize::from(gradient.direction % 8),
            0,
        );
        set_text(hwnd, DIM, &gradient.dim_pct.to_string());
        set_checked(hwnd, MIDDLE, gradient.middle);
        for (row, color) in (0_u16..).zip(gradient.colors) {
            set_text(hwnd, COLOR_INPUT + row, &format!("#{color:06X}"));
        }
        self.sync_fields(hwnd);
    }

    fn select_stop(&self, hwnd: HWND, stop: usize) {
        self.stop.set(stop);
        set_text(
            hwnd,
            PALETTE_LABEL,
            &format!("Palette for {}", STOP_NAMES[stop]),
        );
        repaint(hwnd);
    }

    fn enabled_stop(hwnd: HWND, stop: usize) -> bool {
        let gradient = selected(hwnd, EFFECT) != 0;
        stop == 0 || (gradient && (stop == 2 || checked(hwnd, MIDDLE)))
    }

    fn sync_fields(&self, hwnd: HWND) {
        let is_gradient = selected(hwnd, EFFECT) != 0;
        for id in [DIRECTION, MIDDLE] {
            enable(hwnd, id, is_gradient);
        }
        for index in 1_u16..3 {
            let enabled = Self::enabled_stop(hwnd, usize::from(index));
            enable(hwnd, COLOR_INPUT + index, enabled);
            enable(hwnd, COLOR_CHIP + index, enabled);
        }
        if !Self::enabled_stop(hwnd, self.stop.get()) {
            self.select_stop(hwnd, 0);
        }
    }

    fn read_gradient(&self, hwnd: HWND) -> Result<HomeGradient, (u16, &'static str)> {
        let mut gradient = self.gradient.get();
        gradient.effect = GradientEffect::ALL[selected(hwnd, EFFECT)];
        gradient.direction = u8::try_from(selected(hwnd, DIRECTION)).unwrap_or(0);
        gradient.middle = checked(hwnd, MIDDLE);
        gradient.dim_pct = text(hwnd, DIM)
            .parse::<u8>()
            .ok()
            .filter(|value| *value <= 85)
            .ok_or((DIM, "Enter a dim value from 0 to 85."))?;
        for index in 0_u16..3 {
            if !Self::enabled_stop(hwnd, usize::from(index)) {
                continue;
            }
            let id = COLOR_INPUT + index;
            let value = text(hwnd, id);
            let hex = value.strip_prefix('#').unwrap_or(&value);
            gradient.colors[usize::from(index)] = u32::from_str_radix(hex, 16)
                .ok()
                .filter(|_| hex.len() == 6)
                .ok_or((id, "Enter a six-digit hex color such as #5763B4."))?;
        }
        Ok(gradient)
    }

    pub(super) fn field_changed(&self, hwnd: HWND, id: u16, code: u32) {
        if self.updating.get() {
            return;
        }
        let color = (COLOR_INPUT..COLOR_INPUT + 3).contains(&id);
        if color && code == EN_SETFOCUS {
            self.select_stop(hwnd, usize::from(id - COLOR_INPUT));
        } else if (color || id == DIM) && code == EN_CHANGE
            || matches!(id, EFFECT | DIRECTION) && code == CBN_SELCHANGE
        {
            self.apply_custom(hwnd);
        }
    }

    fn apply_custom(&self, hwnd: HWND) {
        self.background.replace(NewTabBackground::CustomGradient);
        self.sync_fields(hwnd);
        if let Ok(value) = self.read_gradient(hwnd) {
            self.gradient.set(value);
            status(hwnd, "");
        }
        repaint(hwnd);
    }

    pub(super) fn command(&self, hwnd: HWND, editor: &Editor, id: u16) {
        match id {
            SAVE => {
                if *self.background.borrow() == NewTabBackground::CustomGradient {
                    match self.read_gradient(hwnd) {
                        Ok(gradient) => self.gradient.set(gradient),
                        Err((control, message)) => {
                            status(hwnd, message);
                            unsafe { SetFocus(GetDlgItem(hwnd, i32::from(control))) };
                            editor.reveal_focus(hwnd);
                            return;
                        }
                    }
                }
                notify_owner(hwnd, true);
            }
            CANCEL => notify_owner(hwnd, false),
            RESET => {
                self.gradient.set(HomeGradient::default());
                self.updating.set(true);
                self.load_controls(hwnd);
                self.updating.set(false);
                self.select_stop(hwnd, 0);
                self.apply_custom(hwnd);
            }
            CUSTOM => self.apply_custom(hwnd),
            MIDDLE => {
                set_checked(hwnd, MIDDLE, !checked(hwnd, MIDDLE));
                self.apply_custom(hwnd);
            }
            _ if (PRESET..CUSTOM).contains(&id) => {
                self.background.replace(preset_choice(id - PRESET));
                status(hwnd, "");
                repaint(hwnd);
            }
            _ if (COLOR_CHIP..COLOR_CHIP + 3).contains(&id) => {
                let stop = id - COLOR_CHIP;
                self.select_stop(hwnd, usize::from(stop));
                unsafe { SetFocus(GetDlgItem(hwnd, i32::from(COLOR_INPUT + stop))) };
            }
            _ if (COLOR_CHIP + 3..COLOR_CHIP + 11).contains(&id) => {
                let stop = self.stop.get();
                let index = usize::from(id - COLOR_CHIP - 3);
                let input = COLOR_INPUT + u16::try_from(stop).unwrap_or(0);
                set_text(hwnd, input, &format!("#{:06X}", PALETTE[index]));
                self.apply_custom(hwnd);
            }
            _ => {}
        }
    }

    pub(super) fn paint_page(
        &self,
        hwnd: HWND,
        dc: HDC,
        editor: &Editor,
        layout: PageLayout,
        corner: i32,
    ) {
        let scroll = editor.scroll.get();
        for (top, height) in [(0, 123), (128, 153)] {
            let rect = scrolled(
                layout.position(hwnd, Region::Form, [0, top, FORM_WIDTH, height]),
                scroll,
            );
            rounded(dc, rect, editor.card.0, editor.border_pen, corner);
        }
        let rect = scrolled(layout.preview, scroll);
        if rect.bottom <= 0 || rect.top >= client_rect(hwnd).bottom {
            return;
        }
        rounded(dc, rect, editor.card.0, editor.border_pen, corner);
        let (inset, _) = map_units(hwnd, 13, 0);
        let old_font = unsafe { SelectObject(dc, editor.section_font.cast()) };
        draw_text_rect(
            dc,
            "Home preview",
            rect.left + inset,
            rect.top + map_units(hwnd, 0, 10).1,
            rect.right - inset,
            rect.top + map_units(hwnd, 0, 26).1,
            color_from_u32(colors::TEXT_PRIMARY),
            0x0000_8824,
        );
        if !old_font.is_null() {
            unsafe { SelectObject(dc, old_font) };
        }

        let top = rect.top + map_units(hwnd, 0, 34).1;
        let bottom = rect.bottom - map_units(hwnd, 0, 31).1;
        let max_w = rect.right - rect.left - inset * 2;
        let w = max_w.min((bottom - top) * 2);
        let left = rect.left + (rect.right - rect.left - w) / 2;
        let preview = RECT {
            left,
            top,
            right: left + w,
            bottom,
        };
        let selection = self.background.borrow();
        self.draw_gradient(dc, preview, &selection, true);
        let body_font = unsafe { SelectObject(dc, editor.label_font.cast()) };
        draw_text_rect(
            dc,
            title(&selection),
            rect.left + inset,
            preview.bottom + 4,
            rect.right - inset,
            rect.bottom - map_units(hwnd, 0, 8).1,
            color_from_u32(colors::TEXT_SECONDARY),
            0x0000_8824,
        );
        if !body_font.is_null() {
            unsafe { SelectObject(dc, body_font) };
        }
    }

    pub(super) fn draw_button(&self, editor: &Editor, item: &DRAWITEMSTRUCT, id: u16) -> bool {
        if (PRESET..CUSTOM).contains(&id) {
            let preset = preset_choice(id - PRESET);
            let active = *self.background.borrow() == preset;
            let rect = item.rcItem;
            let pen = if active || item.itemState & ODS_FOCUS != 0 {
                editor.accent_pen
            } else {
                editor.border_pen
            };
            unsafe { FillRect(item.hDC, &raw const rect, editor.card.0) };
            rounded(item.hDC, rect, editor.button.0, pen, 12);
            let sample = RECT {
                left: rect.left + 6,
                right: rect.right - 6,
                top: rect.top + 6,
                bottom: rect.top + (rect.bottom - rect.top) * 3 / 5,
            };
            self.draw_gradient(item.hDC, sample, &preset, false);
            draw_text_rect(
                item.hDC,
                title(&preset),
                rect.left + 6,
                sample.bottom + 3,
                rect.right - 6,
                rect.bottom - 3,
                color_from_u32(colors::TEXT_PRIMARY),
                0x0000_8824,
            );
            return true;
        }
        if (COLOR_CHIP..COLOR_CHIP + 11).contains(&id) {
            let index = usize::from(id - COLOR_CHIP);
            let mut rect = item.rcItem;
            unsafe { FillRect(item.hDC, &raw const rect, editor.card.0) };
            rect.left += 2;
            rect.top += 3;
            rect.right -= 2;
            rect.bottom -= 3;
            let mut color = if index < 3 {
                self.gradient.get().colors[index]
            } else {
                PALETTE[index - 3]
            };
            if item.itemState & ODS_DISABLED != 0 {
                color = crate::motion::lerp_rgb(color, colors::SURFACE_CARD, 0.65);
            }
            let focus = (index == self.stop.get() && index < 3) || item.itemState & ODS_FOCUS != 0;
            let pen = if focus {
                editor.accent_pen
            } else {
                editor.border_pen
            };
            unsafe { SetDCBrushColor(item.hDC, color_from_u32(color)) };
            rounded(
                item.hDC,
                rect,
                unsafe { GetStockObject(DC_BRUSH) }.cast(),
                pen,
                10,
            );
            return true;
        }
        if id == CUSTOM && *self.background.borrow() == NewTabBackground::CustomGradient {
            let rect = item.rcItem;
            unsafe { FillRect(item.hDC, &raw const rect, editor.card.0) };
            rounded(item.hDC, rect, editor.selected.0, editor.accent_pen, 12);
            draw_text_rect(
                item.hDC,
                "Selected",
                rect.left,
                rect.top,
                rect.right,
                rect.bottom,
                color_from_u32(colors::TEXT_PRIMARY),
                0x0000_8825,
            );
            return true;
        }
        false
    }

    fn draw_gradient(&self, dc: HDC, rect: RECT, background: &NewTabBackground, preview: bool) {
        let (w, h) = if preview {
            let width = u32::try_from((rect.right - rect.left).max(1)).unwrap_or(1);
            let height = u32::try_from((rect.bottom - rect.top).max(1)).unwrap_or(1);
            (
                PREVIEW_W,
                (PREVIEW_W * height / width).clamp(62, PREVIEW_MAX_H),
            )
        } else {
            (THUMB_WIDTH, THUMB_HEIGHT)
        };
        let mut pixels = self.pixels.borrow_mut();
        let bits = &mut pixels[..(w * h * 4) as usize];
        let mut canvas = PixelCanvas::new(bits, w, h);
        paint_home_background(
            &mut canvas,
            background,
            self.gradient.get(),
            self.wallpaper.as_deref(),
            self.scrim,
        );
        if preview {
            let center_y = h / 2;
            branding::paint_home_logo_canvas(
                &mut canvas,
                RectPx::new(72, center_y.saturating_sub(35), 152, center_y + 2),
            );
            paint_rect_rounded(
                &mut canvas,
                RectPx::new(57, center_y + 10, 167, center_y + 29),
                9.0,
                colors::SURFACE_CARD,
                244,
            );
            let icon_y = f32::from(u16::try_from(center_y + 19).unwrap_or(0));
            crate::icons::draw_search(&mut canvas, 153.0, icon_y, colors::TEXT_SECONDARY);
        }
        draw_bitmap(dc, rect, w, h, bits);
    }
}

fn repaint(hwnd: HWND) {
    // Child buttons carry the selection borders and live swatches.
    unsafe {
        RedrawWindow(
            hwnd,
            ptr::null(),
            ptr::null_mut(),
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
        )
    };
}

fn enable(hwnd: HWND, id: u16, enabled: bool) {
    unsafe { EnableWindow(GetDlgItem(hwnd, i32::from(id)), i32::from(enabled)) };
}

pub(super) fn is_color_field(id: u16) -> bool {
    (COLOR_INPUT..COLOR_INPUT + 3).contains(&id)
}

fn preset_choice(index: u16) -> NewTabBackground {
    if index == 0 {
        NewTabBackground::DefaultDark
    } else {
        NewTabBackground::Ambient(AmbientPreset::ALL[usize::from(index - 1)])
    }
}

fn title(background: &NewTabBackground) -> &'static str {
    match background {
        NewTabBackground::DefaultDark => "Default Dark",
        NewTabBackground::Ambient(preset) => preset.label(),
        NewTabBackground::CustomGradient => "Custom theme",
        NewTabBackground::CustomImage { .. } => "Local image",
    }
}

fn draw_bitmap(dc: HDC, rect: RECT, source_w: u32, source_h: u32, bits: &[u8]) {
    let w = i32::try_from(source_w).unwrap_or(0);
    let h = i32::try_from(source_h).unwrap_or(0);
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
        biWidth: w,
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..info.bmiHeader
    };
    // SAFETY: The header describes the top-down BGRA slice and GDI consumes it synchronously.
    unsafe {
        let saved = SaveDC(dc);
        let region = CreateRoundRectRgn(rect.left, rect.top, rect.right, rect.bottom, 12, 12);
        if saved != 0 && !region.is_null() {
            ExtSelectClipRgn(dc, region, RGN_AND);
        }
        StretchDIBits(
            dc,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            0,
            0,
            w,
            h,
            bits.as_ptr().cast(),
            &raw const info,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        if !region.is_null() {
            DeleteObject(region.cast());
        }
        if saved != 0 {
            RestoreDC(dc, saved);
        }
    }
}
