//! Theme gallery and custom gradient controls for native Home.

use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::ptr;
use std::sync::Arc;

use super::{
    CANCEL, EM_SETLIMITTEXT, Editor, EditorResult, FORM_WIDTH, PageLayout, RESET, Region, SAVE,
    SECTION_TITLE, STATUS, SUBTITLE, TITLE, add_item, checked, client_rect, enable, map_units,
    notify_owner, rounded, scrolled, selected, send, set_checked, set_text, status, style, text,
};
use crate::canvas::PixelCanvas;
use crate::ntp_state::{
    AmbientPreset, GradientEffect, HomeGradient, NewTabBackground, WallpaperTexture,
};
use crate::platform::win32::color_from_u32;
use crate::platform::win32::history_view::{draw_text_rect, paint_rect_rounded};
use crate::platform::win32::{branding, home_view::paint_home_background};
use crate::theme::{RectPx, RgbHex, colors};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateRoundRectRgn, DC_BRUSH, DIB_RGB_COLORS,
    DeleteObject, ExtSelectClipRgn, FillRect, GetStockObject, HDC, LPtoDP, RDW_ALLCHILDREN,
    RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW, RGN_AND, RedrawWindow, RestoreDC, SRCCOPY, SaveDC,
    SelectObject, SetDCBrushColor, StretchDIBits,
};
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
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
const THUMB_WIDTH: u32 = 160;
const THUMB_HEIGHT: u32 = 64;
const PREVIEW_W: u32 = 320;
const PREVIEW_MAX_H: u32 = 192;
pub(super) const FORM_HEIGHT: i32 = 320;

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
            label(TITLE, "Background", [0, 2, 176, 20]),
            label(
                SUBTITLE,
                "Curated Obsidian themes and custom gradients",
                [0, 23, 210, 13],
            ),
            button(CANCEL, "Cancel", [204, 8, 64, 23]),
            button(SAVE, "Save changes", [274, 8, 82, 23]),
            button(RESET, "Reset custom", [0, 180, 96, 22]),
            label(SECTION_TITLE, "Themes", [14, 10, 190, 15]),
        ];
        for index in 0_u16..8 {
            let preset = preset_choice(index);
            let x = 14 + 83 * i32::from(index % 4);
            let y = 30 + 47 * i32::from(index / 4);
            mounted.push(button(PRESET + index, short_title(&preset), [x, y, 79, 43]));
        }
        mounted.extend([
            label(SECTION_TITLE, "Custom theme", [14, 146, 186, 15]),
            button(CUSTOM, "Use custom", [254, 142, 88, 21]),
            label(SUBTITLE, "Effect", [14, 170, 102, 12]),
            label(SUBTITLE, "Direction", [124, 170, 120, 12]),
            label(SUBTITLE, "Dim (%)", [252, 170, 90, 12]),
            combo(EFFECT, [14, 185, 102, 95]),
            combo(DIRECTION, [124, 185, 120, 153]),
            edit(DIM, ES_NUMBER, [252, 185, 90, 19]),
            label(SUBTITLE, "Start color", [14, 214, 96, 12]),
            button(MIDDLE, "Middle color", [124, 211, 102, 18]),
            label(SUBTITLE, "End color", [240, 214, 102, 12]),
            label(PALETTE_LABEL, "Palette for Start", [14, 267, 102, 13]),
            label(STATUS, "", [6, 301, 344, 14]),
        ]);
        for index in 0_u16..3 {
            let x = 14 + 113 * i32::from(index);
            mounted.push(button(
                COLOR_CHIP + index,
                STOP_NAMES[usize::from(index)],
                [x, 232, 23, 20],
            ));
            mounted.push(edit(COLOR_INPUT + index, 0, [x + 27, 232, 75, 20]));
            send(hwnd, COLOR_INPUT + index, EM_SETLIMITTEXT, 7, 0);
        }
        for (index, rgb) in (0_u16..).zip(PALETTE) {
            mounted.push(button(
                COLOR_CHIP + 3 + index,
                &format!("Use #{rgb:06X}"),
                [124 + 27 * i32::from(index), 264, 22, 20],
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

    pub(super) fn field_changed(&self, hwnd: HWND, editor: &Editor, id: u16, code: u32) {
        if self.updating.get() {
            return;
        }
        let color = (COLOR_INPUT..COLOR_INPUT + 3).contains(&id);
        if color && code == EN_SETFOCUS {
            self.select_stop(hwnd, usize::from(id - COLOR_INPUT));
        } else if (color || id == DIM) && code == EN_CHANGE
            || matches!(id, EFFECT | DIRECTION) && code == CBN_SELCHANGE
        {
            self.apply_custom(hwnd, editor);
        }
    }

    fn apply_custom(&self, hwnd: HWND, editor: &Editor) {
        self.background.replace(NewTabBackground::CustomGradient);
        self.sync_fields(hwnd);
        if let Ok(value) = self.read_gradient(hwnd) {
            self.gradient.set(value);
            editor.error_id.set(0);
            status(hwnd, "");
        }
        repaint(hwnd);
    }

    pub(super) fn command(&self, hwnd: HWND, editor: &Editor, id: u16) {
        match id {
            SAVE => {
                if *self.background.borrow() == NewTabBackground::CustomGradient {
                    match self.read_gradient(hwnd) {
                        Ok(gradient) => {
                            editor.error_id.set(0);
                            self.gradient.set(gradient);
                        }
                        Err((control, message)) => {
                            editor.error_id.set(control);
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
                editor.error_id.set(0);
                self.gradient.set(HomeGradient::default());
                self.updating.set(true);
                self.load_controls(hwnd);
                self.updating.set(false);
                self.select_stop(hwnd, 0);
                self.apply_custom(hwnd, editor);
            }
            CUSTOM => self.apply_custom(hwnd, editor),
            MIDDLE => {
                set_checked(hwnd, MIDDLE, !checked(hwnd, MIDDLE));
                self.apply_custom(hwnd, editor);
            }
            _ if (PRESET..CUSTOM).contains(&id) => {
                editor.error_id.set(0);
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
                self.apply_custom(hwnd, editor);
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
        for (top, height) in [(0, 128), (136, 160)] {
            let rect = scrolled(
                layout.position(hwnd, editor, 0, Region::Form, [0, top, FORM_WIDTH, height]),
                scroll,
            );
            rounded(dc, rect, editor.card.0, editor.border_pen, corner);
        }
        // Subtle divider above palette bar inside Custom theme card.
        let pal_div = scrolled(
            layout.position(hwnd, editor, 0, Region::Form, [14, 258, FORM_WIDTH - 28, 1]),
            scroll,
        );
        let pal_line = RECT {
            left: pal_div.left,
            top: pal_div.top,
            right: pal_div.right,
            bottom: pal_div.top + 1,
        };
        unsafe { FillRect(dc, &raw const pal_line, editor.border.0) };

        let rect = scrolled(layout.preview, scroll);
        if rect.bottom <= 0 || rect.top >= client_rect(hwnd).bottom {
            return;
        }
        rounded(dc, rect, editor.card.0, editor.border_pen, corner);
        let (inset, _) = map_units(hwnd, 14, 0);
        let old_font = unsafe { SelectObject(dc, editor.section_font.cast()) };
        draw_text_rect(
            dc,
            "Home preview",
            rect.left + inset,
            rect.top + map_units(hwnd, 0, 11).1,
            rect.right - inset,
            rect.top + map_units(hwnd, 0, 27).1,
            color_from_u32(colors::TEXT_PRIMARY),
            0x0000_8824,
        );
        if !old_font.is_null() {
            unsafe { SelectObject(dc, old_font) };
        }

        let top = rect.top + map_units(hwnd, 0, 32).1;
        let footer_reserved = if layout.compact {
            map_units(hwnd, 0, 34).1
        } else {
            map_units(hwnd, 0, 32).1
        };
        let bottom = rect.bottom - footer_reserved;
        let max_w = rect.right - rect.left - inset * 2;
        let w = max_w.min((bottom - top).max(1) * 16 / 9);
        let left = rect.left + (rect.right - rect.left - w) / 2;
        let preview = RECT {
            left,
            top,
            right: left + w,
            bottom,
        };
        let selection = self.background.borrow();
        self.draw_gradient(dc, preview, &selection, true, editor.px(10));
        let caption_right = if layout.compact {
            let reset_rect = scrolled(
                layout.position(hwnd, editor, RESET, Region::PreviewReset, [0, 180, 96, 22]),
                scroll,
            );
            (reset_rect.left - editor.px(8)).max(rect.left + inset + 20)
        } else {
            rect.right - inset
        };
        let body_font = unsafe { SelectObject(dc, editor.label_font.cast()) };
        draw_text_rect(
            dc,
            title(&selection),
            rect.left + inset,
            preview.bottom + editor.px(4),
            caption_right,
            rect.bottom - map_units(hwnd, 0, 8).1,
            color_from_u32(colors::TEXT_SECONDARY),
            0x0000_8824,
        );
        if !body_font.is_null() {
            unsafe { SelectObject(dc, body_font) };
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn draw_button(
        &self,
        editor: &Editor,
        item: &DRAWITEMSTRUCT,
        id: u16,
        hovered: bool,
    ) -> bool {
        let focused = item.itemState & ODS_FOCUS != 0;
        let selected_press = item.itemState & ODS_SELECTED != 0;
        if (PRESET..CUSTOM).contains(&id) {
            let preset = preset_choice(id - PRESET);
            let active = *self.background.borrow() == preset;
            let rect = item.rcItem;
            let brush = if active {
                editor.selected_card.0
            } else if hovered || selected_press {
                editor.button_hover.0
            } else {
                editor.button.0
            };
            let pen = if active {
                editor.accent_thick_pen
            } else if focused {
                editor.accent_pen
            } else if hovered {
                editor.hover_pen
            } else {
                editor.border_pen
            };
            unsafe { FillRect(item.hDC, &raw const rect, editor.card.0) };
            rounded(item.hDC, rect, brush, pen, editor.px(10));
            let pad = editor.px(5);
            let sample = RECT {
                left: rect.left + pad,
                right: rect.right - pad,
                top: rect.top + pad,
                bottom: rect.top + (rect.bottom - rect.top) * 58 / 100,
            };
            self.draw_gradient(item.hDC, sample, &preset, false, editor.px(6));
            draw_text_rect(
                item.hDC,
                short_title(&preset),
                rect.left + pad,
                sample.bottom + editor.px(2),
                rect.right - pad,
                rect.bottom - editor.px(2),
                color_from_u32(if active || hovered {
                    colors::TEXT_PRIMARY
                } else {
                    colors::TEXT_SECONDARY
                }),
                0x0000_8825,
            );
            return true;
        }
        if (COLOR_CHIP..COLOR_CHIP + 11).contains(&id) {
            let index = usize::from(id - COLOR_CHIP);
            let mut rect = item.rcItem;
            unsafe { FillRect(item.hDC, &raw const rect, editor.card.0) };
            rect.left += editor.px(2);
            rect.top += editor.px(2);
            rect.right -= editor.px(2);
            rect.bottom -= editor.px(2);
            let mut color = if index < 3 {
                self.gradient.get().colors[index]
            } else {
                PALETTE[index - 3]
            };
            if item.itemState & ODS_DISABLED != 0 {
                color = crate::motion::lerp_rgb(color, colors::SURFACE_CARD, 0.65);
            }
            let focus = (index == self.stop.get() && index < 3) || focused;
            let pen = if focus {
                editor.accent_pen
            } else if hovered {
                editor.hover_pen
            } else {
                editor.border_pen
            };
            unsafe { SetDCBrushColor(item.hDC, color_from_u32(color)) };
            rounded(
                item.hDC,
                rect,
                unsafe { GetStockObject(DC_BRUSH) }.cast(),
                pen,
                editor.px(8),
            );
            return true;
        }
        if id == CUSTOM {
            let is_active = *self.background.borrow() == NewTabBackground::CustomGradient;
            let rect = item.rcItem;
            unsafe { FillRect(item.hDC, &raw const rect, editor.card.0) };
            let brush = if is_active {
                editor.selected_card.0
            } else if hovered || selected_press {
                editor.button_hover.0
            } else {
                editor.button.0
            };
            let pen = if is_active || focused {
                editor.accent_pen
            } else if hovered {
                editor.hover_pen
            } else {
                editor.border_pen
            };
            rounded(item.hDC, rect, brush, pen, editor.px(9));
            draw_text_rect(
                item.hDC,
                if is_active { "Selected" } else { "Use custom" },
                rect.left + editor.px(4),
                rect.top,
                rect.right - editor.px(4),
                rect.bottom,
                color_from_u32(colors::TEXT_PRIMARY),
                0x0000_8825,
            );
            return true;
        }
        false
    }

    fn draw_gradient(
        &self,
        dc: HDC,
        rect: RECT,
        background: &NewTabBackground,
        preview: bool,
        radius_px: i32,
    ) {
        let (w, h) = if preview {
            let width = u32::try_from((rect.right - rect.left).max(1)).unwrap_or(1);
            let height = u32::try_from((rect.bottom - rect.top).max(1)).unwrap_or(1);
            (
                PREVIEW_W,
                (PREVIEW_W * height / width).clamp(80, PREVIEW_MAX_H),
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
                RectPx::new(
                    w / 2 - 48,
                    center_y.saturating_sub(48),
                    w / 2 + 48,
                    center_y.saturating_sub(4),
                ),
            );
            paint_rect_rounded(
                &mut canvas,
                RectPx::new(w / 2 - 74, center_y + 2, w / 2 + 74, center_y + 22),
                10.0,
                colors::SURFACE_CARD,
                244,
            );
            let icon_y = f32::from(u16::try_from(center_y + 12).unwrap_or(0));
            let icon_x = f32::from(u16::try_from(w / 2 + 60).unwrap_or(0));
            crate::icons::draw_search(&mut canvas, icon_x, icon_y, colors::TEXT_SECONDARY);
            // Mini Speed Dial tile silhouettes to judge real foreground contrast.
            let tile_w = 24_u32;
            let tile_gap = 8_u32;
            let row_w = tile_w * 4 + tile_gap * 3;
            let start_x = (w - row_w) / 2;
            let tile_y1 = center_y + 30;
            let tile_y2 = (tile_y1 + 22).min(h.saturating_sub(6));
            if tile_y2 > tile_y1 + 8 {
                for i in 0..4_u32 {
                    let tx1 = start_x + i * (tile_w + tile_gap);
                    paint_rect_rounded(
                        &mut canvas,
                        RectPx::new(tx1, tile_y1, tx1 + tile_w, tile_y2),
                        4.0,
                        colors::SURFACE_CARD,
                        216,
                    );
                }
            }
        }
        draw_bitmap(dc, rect, w, h, bits, radius_px);
    }
}

fn repaint(hwnd: HWND) {
    // Child buttons carry the selection borders and live swatches.
    unsafe {
        RedrawWindow(
            hwnd,
            ptr::null(),
            ptr::null_mut(),
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
        )
    };
}

fn preset_choice(index: u16) -> NewTabBackground {
    if index == 0 {
        NewTabBackground::DefaultDark
    } else {
        NewTabBackground::Ambient(AmbientPreset::ALL[usize::from(index - 1)])
    }
}

fn short_title(background: &NewTabBackground) -> &'static str {
    match background {
        NewTabBackground::DefaultDark => "Default Dark",
        NewTabBackground::Ambient(preset) => match preset {
            AmbientPreset::MidnightIndigo => "Indigo Glow",
            AmbientPreset::BotanicalEmerald => "Emerald",
            AmbientPreset::ObsidianRose => "Rose Glow",
            AmbientPreset::Glacier => "Glacier",
            AmbientPreset::EmberDusk => "Ember Dusk",
            AmbientPreset::LavenderHaze => "Lavender",
            AmbientPreset::BlueHour => "Blue Hour",
        },
        NewTabBackground::CustomGradient => "Custom theme",
        NewTabBackground::CustomImage { .. } => "Local image",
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

fn draw_bitmap(dc: HDC, rect: RECT, source_w: u32, source_h: u32, bits: &[u8], radius_px: i32) {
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
        let mut pts = [
            POINT {
                x: rect.left,
                y: rect.top,
            },
            POINT {
                x: rect.right,
                y: rect.bottom,
            },
        ];
        let region = if LPtoDP(dc, pts.as_mut_ptr(), 2) != 0 {
            CreateRoundRectRgn(pts[0].x, pts[0].y, pts[1].x, pts[1].y, radius_px, radius_px)
        } else {
            CreateRoundRectRgn(
                rect.left,
                rect.top,
                rect.right,
                rect.bottom,
                radius_px,
                radius_px,
            )
        };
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
