//! Native Home clock rendering, time zone conversion and timer lifecycle.

use std::mem::zeroed;
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HWND, RECT, SYSTEMTIME};
use windows_sys::Win32::Graphics::Gdi::{
    AddFontResourceExW, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
    DEFAULT_QUALITY, DeleteObject, FR_PRIVATE, HDC, HFONT, InvalidateRect, OUT_DEFAULT_PRECIS,
    RemoveFontResourceExW, SelectObject,
};
use windows_sys::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
use windows_sys::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, EnumDynamicTimeZoneInformation,
    SystemTimeToTzSpecificLocalTimeEx,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::history_view::draw_text_rect;
use super::home_view::{compute_home_layout, is_plain_new_tab};
use super::{SharedWindowState, color_from_u32, scale_px_for_dpi, to_i32, to_wide_null};
use crate::ntp_state::{ClockTextStyle, HomeClockPrefs};
use crate::theme::RectPx;

pub(super) const CLOCK_TIMER: usize = 0x5050;

#[derive(Default)]
pub(super) struct ClockRuntime {
    timer_seconds: Option<bool>,
    zone_key: String,
    zone: Option<DYNAMIC_TIME_ZONE_INFORMATION>,
    fonts: [Option<ClockFont>; 3],
}

pub(super) struct PrivateFont(Vec<u16>);

impl PrivateFont {
    pub(super) fn load(path: &str) -> Option<Self> {
        let path = to_wide_null(path);
        // SAFETY: The path is NUL-terminated. Only this process can use the registered font.
        (unsafe { AddFontResourceExW(path.as_ptr(), FR_PRIVATE, ptr::null_mut()) } > 0)
            .then(|| Self(path))
    }
}

impl Drop for PrivateFont {
    fn drop(&mut self) {
        // SAFETY: This balances the successful registration for this path.
        unsafe { RemoveFontResourceExW(self.0.as_ptr(), FR_PRIVATE, ptr::null_mut()) };
    }
}

struct ClockFont {
    handle: HFONT,
    style: ClockTextStyle,
    dpi: u32,
    _private: Option<PrivateFont>,
}

impl ClockFont {
    fn new(style: &ClockTextStyle, dpi: u32, weight: i32) -> Self {
        let private = if style.font_path.is_empty() {
            None
        } else {
            PrivateFont::load(&style.font_path)
        };
        let family = if style.font_path.is_empty() || private.is_some() {
            style.family.as_str()
        } else {
            "Segoe UI"
        };
        let size = u32::from(
            style
                .size
                .clamp(ClockTextStyle::MIN_SIZE, ClockTextStyle::MAX_SIZE),
        );
        let height = to_i32(scale_px_for_dpi(size, dpi)).unwrap_or(16);
        let wide = to_wide_null(family);
        // SAFETY: The family name is NUL-terminated and GDI returns an owned handle.
        let handle = unsafe {
            CreateFontW(
                -height,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                u32::from(DEFAULT_CHARSET),
                u32::from(OUT_DEFAULT_PRECIS),
                u32::from(CLIP_DEFAULT_PRECIS),
                u32::from(DEFAULT_QUALITY),
                u32::from(DEFAULT_PITCH),
                wide.as_ptr(),
            )
        };
        Self {
            handle,
            style: style.clone(),
            dpi,
            _private: private,
        }
    }
}

impl Drop for ClockFont {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: The painter restored the prior font before returning from paint.
            unsafe { DeleteObject(self.handle.cast()) };
        }
    }
}

pub(super) fn wide_string(wide: &[u16]) -> String {
    let end = wide.iter().position(|&ch| ch == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end])
}

pub(super) fn time_zones() -> impl Iterator<Item = DYNAMIC_TIME_ZONE_INFORMATION> {
    (0..).map_while(|index| {
        // SAFETY: The output struct is plain Win32 data. Windows supplies each available zone.
        let mut zone = unsafe { zeroed() };
        (unsafe { EnumDynamicTimeZoneInformation(index, &raw mut zone) } == ERROR_SUCCESS)
            .then_some(zone)
    })
}

impl ClockRuntime {
    fn local_time(&mut self, key: &str) -> SYSTEMTIME {
        if self.zone_key != key {
            key.clone_into(&mut self.zone_key);
            self.zone = if key.is_empty() {
                None
            } else {
                time_zones().find(|zone| wide_string(&zone.TimeZoneKeyName) == key)
            };
        }

        // SAFETY: SYSTEMTIME is plain Win32 data and both output APIs initialize it.
        let mut local = unsafe { zeroed() };
        if let Some(zone) = &self.zone {
            let mut utc = unsafe { zeroed() };
            unsafe { GetSystemTime(&raw mut utc) };
            if unsafe { SystemTimeToTzSpecificLocalTimeEx(zone, &raw const utc, &raw mut local) }
                != 0
            {
                return local;
            }
        }
        unsafe { GetLocalTime(&raw mut local) };
        local
    }
}

pub(super) fn sync_timer(hwnd: HWND, state: &mut SharedWindowState) {
    let active = state.window_visible
        && !state.is_fullscreen
        && state.home_editor_hwnd.is_null()
        && is_plain_new_tab(state)
        && state.ntp_prefs.show_clock_greeting;
    let clock = state.home_clock.get_mut();
    let desired = active.then_some(state.ntp_prefs.clock.show_seconds);
    if clock.timer_seconds == desired {
        return;
    }
    // SAFETY: This timer belongs to the Home window on the UI thread.
    unsafe { KillTimer(hwnd, CLOCK_TIMER) };
    clock.timer_seconds = None;
    if let Some(seconds) = desired {
        if unsafe { SetTimer(hwnd, CLOCK_TIMER, tick_delay(seconds), None) } != 0 {
            clock.timer_seconds = Some(seconds);
        }
    } else {
        clock.fonts = Default::default();
    }
}

pub(super) fn tick_delay(seconds: bool) -> u32 {
    let mut now: SYSTEMTIME = unsafe { zeroed() };
    unsafe { GetSystemTime(&raw mut now) };
    let millis = 1000 - u32::from(now.wMilliseconds);
    if seconds {
        millis
    } else {
        millis + (59 - u32::from(now.wSecond)) * 1000
    }
}

pub(super) fn tick(hwnd: HWND, state: &mut SharedWindowState) {
    let clock = state.home_clock.get_mut();
    if clock.timer_seconds.take().is_none() {
        return;
    }
    // SAFETY: This window owns the timer. Re-arm against the next wall-clock boundary.
    unsafe { KillTimer(hwnd, CLOCK_TIMER) };
    sync_timer(hwnd, state);
    if state.home_clock.get_mut().timer_seconds.is_some()
        && let Some(rect) = compute_home_layout(state, state.strip_height_px).clock_rect
    {
        let scale = |value| to_i32(scale_px_for_dpi(value, state.chrome_scale_dpi)).unwrap_or(0);
        let bounds = RECT {
            left: scale(rect.x1),
            right: scale(rect.x2),
            top: scale(
                rect.y1
                    .saturating_sub(state.home_scroll_y)
                    .max(state.strip_height_px),
            ),
            bottom: scale(rect.y2.saturating_sub(state.home_scroll_y)),
        };
        if bounds.bottom > bounds.top {
            unsafe { InvalidateRect(hwnd, &raw const bounds, 0) };
        }
    }
}

pub(super) fn paint(dc: HDC, state: &SharedWindowState, rect: RectPx, dpi: u32) {
    let px = |value| to_i32(scale_px_for_dpi(value, dpi)).unwrap_or(0);
    let bounds = RECT {
        left: px(rect.x1),
        top: px(rect.y1),
        right: px(rect.x2),
        bottom: px(rect.y2),
    };
    paint_clock(
        dc,
        &state.ntp_prefs.clock,
        &mut state.home_clock.borrow_mut(),
        bounds,
        dpi,
    );
}

pub(super) fn paint_clock(
    dc: HDC,
    prefs: &HomeClockPrefs,
    runtime: &mut ClockRuntime,
    bounds: RECT,
    dpi: u32,
) {
    let now = runtime.local_time(&prefs.time_zone);
    let time = format_time(&now, prefs);
    let greeting = if prefs.greeting_text.is_empty() {
        match now.wHour {
            5..=11 => "Good morning",
            12..=17 => "Good afternoon",
            _ => "Good evening",
        }
    } else {
        &prefs.greeting_text
    };
    let date = if prefs.show_date {
        format_date(&now, &prefs.date_text)
    } else {
        String::new()
    };
    let sc = |value| to_i32(scale_px_for_dpi(value, dpi)).unwrap_or(0);
    let mut y = bounds.top;
    for (index, ((style, height), text)) in prefs
        .styles()
        .into_iter()
        .zip(prefs.line_heights())
        .zip([time.as_str(), greeting, date.as_str()])
        .enumerate()
    {
        if height == 0 {
            runtime.fonts[index] = None;
            continue;
        }
        let slot = &mut runtime.fonts[index];
        if slot
            .as_ref()
            .is_none_or(|font| font.style != *style || font.dpi != dpi)
        {
            *slot = Some(ClockFont::new(
                style,
                dpi,
                if index == 0 { 600 } else { 400 },
            ));
        }
        let old = if let Some(font) = slot.as_ref().filter(|font| !font.handle.is_null()) {
            // SAFETY: The cached font lives for the duration of the draw.
            unsafe { SelectObject(dc, font.handle.cast()) }
        } else {
            ptr::null_mut()
        };
        let bottom = y.saturating_add(sc(height));
        // DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX
        draw_text_rect(
            dc,
            text,
            bounds.left,
            y,
            bounds.right,
            bottom,
            color_from_u32(style.color),
            0x0000_8825,
        );
        if !old.is_null() {
            unsafe { SelectObject(dc, old) };
        }
        y = bottom;
    }
}

fn format_time(now: &SYSTEMTIME, prefs: &HomeClockPrefs) -> String {
    use std::fmt::Write as _;
    let hour = now.wHour;
    let mut text = if prefs.hour_24 {
        format!("{hour:02}:{:02}", now.wMinute)
    } else {
        let display_hour = if hour % 12 == 0 { 12 } else { hour % 12 };
        format!("{display_hour}:{:02}", now.wMinute)
    };
    if prefs.show_seconds {
        let _ = write!(text, ":{:02}", now.wSecond);
    }
    if !prefs.hour_24 {
        text.push_str(if hour < 12 { " AM" } else { " PM" });
    }
    text
}

fn format_date(now: &SYSTEMTIME, template: &str) -> String {
    use std::fmt::Write as _;
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let mut text = String::with_capacity(template.len());
    let mut parts = template.split('{');
    text.push_str(parts.next().unwrap_or_default());
    for part in parts {
        let Some((token, tail)) = part.split_once('}') else {
            text.push('{');
            text.push_str(part);
            continue;
        };
        match token {
            "weekday" => {
                text.push_str(DAYS.get(usize::from(now.wDayOfWeek)).copied().unwrap_or(""));
            }
            "month" => text.push_str(
                MONTHS
                    .get(usize::from(now.wMonth.saturating_sub(1)))
                    .copied()
                    .unwrap_or(""),
            ),
            "day" => {
                let _ = write!(text, "{}", now.wDay);
            }
            "year" => {
                let _ = write!(text, "{:04}", now.wYear);
            }
            "mm" => {
                let _ = write!(text, "{:02}", now.wMonth);
            }
            "dd" => {
                let _ = write!(text, "{:02}", now.wDay);
            }
            _ => {
                text.push('{');
                text.push_str(token);
                text.push('}');
            }
        }
        text.push_str(tail);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_formats_midnight_noon_and_seconds() {
        let mut time: SYSTEMTIME = unsafe { zeroed() };
        time.wMinute = 7;
        time.wSecond = 9;
        let mut prefs = HomeClockPrefs::default();
        assert_eq!(format_time(&time, &prefs), "12:07 AM");
        time.wHour = 12;
        prefs.show_seconds = true;
        assert_eq!(format_time(&time, &prefs), "12:07:09 PM");
        time.wHour = 23;
        prefs.hour_24 = true;
        assert_eq!(format_time(&time, &prefs), "23:07:09");
    }

    #[test]
    fn date_template_expands_fields_and_preserves_custom_text() {
        let date = SYSTEMTIME {
            wYear: 2026,
            wMonth: 12,
            wDayOfWeek: 0,
            wDay: 6,
            ..unsafe { zeroed() }
        };
        assert_eq!(
            format_date(&date, "Today is {weekday}, {month} {day}"),
            "Today is Sunday, December 6"
        );
        assert_eq!(format_date(&date, "{year}-{mm}-{dd}"), "2026-12-06");
        assert_eq!(
            format_date(&date, "A quiet Sunday {local}"),
            "A quiet Sunday {local}"
        );
    }
}
