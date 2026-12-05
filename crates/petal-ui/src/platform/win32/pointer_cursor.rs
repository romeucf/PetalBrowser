//! A short hand-cursor pulse on entering an actionable part of Petal's UI.

use std::{cell::Cell, ptr};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    UI::WindowsAndMessaging::{
        CopyImage, DestroyCursor, GetCursor, GetCursorPos, GetSystemMetrics, HCURSOR, HTCLIENT,
        IDC_HAND, IMAGE_CURSOR, KillTimer, LoadCursorW, SM_CXCURSOR, SM_CYCURSOR, SetCursor,
        SetTimer, WindowFromPoint,
    },
};

use super::client_area_animations_enabled;

const TIMER: usize = 0x5060;
const FRAME_MS: u32 = 45;

thread_local! {
    static PULSE: Pulse = const { Pulse {
        frames: Cell::new([ptr::null_mut(); 2]),
        owner: Cell::new(ptr::null_mut()),
    } };
}

struct Pulse {
    frames: Cell<[HCURSOR; 2]>,
    owner: Cell<HWND>,
}

impl Pulse {
    fn frames(&self, hand: HCURSOR) -> [HCURSOR; 2] {
        let cached = self.frames.get();
        if cached.iter().any(|frame| !frame.is_null()) {
            return cached;
        }
        // SAFETY: The source is a live shared cursor. CopyImage creates an owned cursor
        // and scales the hotspot with the image, leaving the pointing tip anchored.
        let frames = unsafe {
            let w = GetSystemMetrics(SM_CXCURSOR);
            let h = GetSystemMetrics(SM_CYCURSOR);
            [118, 109]
                .map(|scale| CopyImage(hand, IMAGE_CURSOR, w * scale / 100, h * scale / 100, 0))
        };
        self.frames.set(frames);
        frames
    }
}

impl Drop for Pulse {
    fn drop(&mut self) {
        for frame in self
            .frames
            .get()
            .into_iter()
            .filter(|frame| !frame.is_null())
        {
            // SAFETY: These are the independent CopyImage results owned by this thread.
            unsafe { DestroyCursor(frame) };
        }
    }
}

pub(super) fn client_point(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> Option<(u32, u32)> {
    if wparam as HWND != hwnd || (lparam & 0xFFFF) != isize::try_from(HTCLIENT).ok()? {
        return None;
    }
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: The point is writable and hwnd owns the client coordinates.
    let ok =
        unsafe { GetCursorPos(&raw mut point) != 0 && ScreenToClient(hwnd, &raw mut point) != 0 };
    ok.then_some((u32::try_from(point.x).ok()?, u32::try_from(point.y).ok()?))
}

pub(super) fn show(hwnd: HWND) {
    // SAFETY: This runs on the UI thread inside WM_SETCURSOR.
    unsafe {
        let system_hand = LoadCursorW(ptr::null_mut(), IDC_HAND);
        let current = GetCursor();
        if current == system_hand {
            return;
        }
        PULSE.with(|pulse| {
            if client_area_animations_enabled() {
                if pulse.owner.get() == hwnd
                    && !current.is_null()
                    && pulse.frames.get().contains(&current)
                {
                    return;
                }
                let [start, settle] = pulse.frames(system_hand);
                if !start.is_null()
                    && !settle.is_null()
                    && SetTimer(hwnd, TIMER, FRAME_MS, Some(advance)) != 0
                {
                    pulse.owner.set(hwnd);
                    SetCursor(start);
                    return;
                }
            }
            SetCursor(system_hand);
        });
    }
}

unsafe extern "system" fn advance(hwnd: HWND, _: u32, id: usize, _: u32) {
    PULSE.with(|pulse| {
        let [start, settle] = pulse.frames.get();
        let mut point = POINT { x: 0, y: 0 };
        // SAFETY: The timer and cursor changes are confined to the owning UI thread.
        unsafe {
            let current = GetCursor();
            if pulse.owner.get() != hwnd {
                KillTimer(hwnd, id);
                return;
            }
            if GetCursorPos(&raw mut point) != 0 && WindowFromPoint(point) == hwnd {
                if current == start {
                    SetCursor(settle);
                    return;
                }
                if current == settle {
                    SetCursor(LoadCursorW(ptr::null_mut(), IDC_HAND));
                }
            }
            pulse.owner.set(ptr::null_mut());
            KillTimer(hwnd, id);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::{
        Graphics::Gdi::DeleteObject,
        UI::WindowsAndMessaging::{GetIconInfo, ICONINFO},
    };

    #[test]
    fn pulse_uses_distinct_windows_hand_frames_with_scaled_hotspots() {
        fn hotspot(cursor: HCURSOR) -> (u32, u32) {
            // SAFETY: GetIconInfo fills the structure and transfers ownership of both bitmaps.
            unsafe {
                let mut info: ICONINFO = std::mem::zeroed();
                assert_ne!(GetIconInfo(cursor, &raw mut info), 0);
                if !info.hbmColor.is_null() {
                    DeleteObject(info.hbmColor);
                }
                DeleteObject(info.hbmMask);
                (info.xHotspot, info.yHotspot)
            }
        }

        // SAFETY: This loads the shared stock hand without changing the desktop cursor.
        let hand = unsafe { LoadCursorW(ptr::null_mut(), IDC_HAND) };
        let pulse = Pulse {
            frames: Cell::new([ptr::null_mut(); 2]),
            owner: Cell::new(ptr::null_mut()),
        };
        let [start, settle] = pulse.frames(hand);
        assert_ne!(start, settle);
        let anchor = hotspot(hand);
        for (frame, scale) in [(start, 118), (settle, 109)] {
            assert_ne!(frame, hand);
            let (x, y) = hotspot(frame);
            assert!(x.abs_diff(anchor.0 * scale / 100) <= 1);
            assert!(y.abs_diff(anchor.1 * scale / 100) <= 1);
        }
        assert_eq!([start, settle], pulse.frames(hand));
    }
}
