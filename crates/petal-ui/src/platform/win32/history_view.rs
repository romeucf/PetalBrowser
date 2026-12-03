//! Flicker-free CPU-rendered native Browsing History surface (`petal://history`, `Ctrl+H`,
//! `0` Blink renderers) matching the Ultra-Dark Obsidian design language of the Password Manager.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr;
use std::time::{SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{COLORREF, GlobalFree, HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, DrawTextW, GdiFlush, HDC, IntersectClipRect, RGBQUAD,
    RestoreDC, SRCCOPY, SaveDC, SelectObject, SetBkMode, SetTextColor, SetViewportOrgEx,
    TRANSPARENT,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::{
    ClickAction, DEFAULT_DPI, DT_LEFT_ELLIPSIS, DT_NOPREFIX_FLAG, SharedWindowState,
    chrome_logical_px, color_from_u32, scale_px_for_dpi, to_i32,
};
use crate::UiCommand;
use crate::canvas::PixelCanvas;
use crate::history_layout::{
    ControlStyle, DialogLayout, EmptyKind, HistoryLayoutInput, HistoryPageHit, HistoryPageLayout,
    MenuLayout, ToastLayout, domain_fallback_badge, entry_span, format_display_url,
};
use crate::history_state::{
    DeleteSpec, Disposition, GroupKind, HistoryAction, HistoryEffect, HistoryKey, HistoryRows,
    TimeCtx,
};
use crate::icons;
use crate::motion::lerp_rgb;
use crate::theme::{AVATAR_RADIUS_PX, CARD_RADIUS_PX, ROW_ICON_BTN_RADIUS_PX, RectPx, colors};

const DT_CENTER_VCENTER_NOPREFIX: u32 = 0x0000_0025 | DT_NOPREFIX_FLAG;
const DT_RIGHT_VCENTER_NOPREFIX: u32 = 0x0000_0026 | DT_NOPREFIX_FLAG;
const DT_CENTER_WORDBREAK_NOPREFIX: u32 = 0x0000_0811;
const TIME_ZONE_ID_STANDARD: u32 = 1;
const TIME_ZONE_ID_DAYLIGHT: u32 = 2;
const CF_UNICODETEXT: u32 = 13;

/// Periodic Win32 timer ID driving undo toast expiry.
pub(super) const HISTORY_TOAST_TIMER: usize = 0x5055;
const HISTORY_TOAST_POLL_MS: u32 = 250;

/// Cached derived [`HistoryRows`] so pointer moves, scroll ticks, and repaints stay `O(log N)`.
#[derive(Debug, Default)]
pub(super) struct HistoryRowsCache {
    data_rev: u64,
    state_rev: u64,
    today_day: i64,
    valid: bool,
    rows: HistoryRows,
}

/// Copies UTF-8 text to the Windows clipboard as `CF_UNICODETEXT`.
pub fn copy_text_to_clipboard(text: &str) -> bool {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let byte_len = wide.len().saturating_mul(size_of::<u16>());
    // SAFETY: Standard Win32 clipboard sequence on the UI thread with valid global memory.
    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if hmem.is_null() {
            return false;
        }
        let dst = GlobalLock(hmem).cast::<u16>();
        if dst.is_null() {
            GlobalFree(hmem);
            return false;
        }
        ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        let _ = GlobalUnlock(hmem);
        if OpenClipboard(GetActiveWindow()) == 0 {
            GlobalFree(hmem);
            return false;
        }
        let ok = EmptyClipboard() != 0 && !SetClipboardData(CF_UNICODETEXT, hmem).is_null();
        let _ = CloseClipboard();
        if !ok {
            GlobalFree(hmem);
        }
        ok
    }
}

/// Returns the current Unix timestamp in seconds.
pub(super) fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// Returns the local Windows timezone offset from UTC in seconds (e.g., `-10800` for UTC-3).
pub(super) fn local_utc_offset_secs() -> i64 {
    // SAFETY: Zero-initializing a plain Win32 POD struct before querying timezone bias.
    let mut tzi: TIME_ZONE_INFORMATION = unsafe { zeroed() };
    // SAFETY: `tzi` is a valid stack buffer owned by this thread.
    let state = unsafe { GetTimeZoneInformation(&raw mut tzi) };
    let extra_bias = match state {
        TIME_ZONE_ID_STANDARD => tzi.StandardBias,
        TIME_ZONE_ID_DAYLIGHT => tzi.DaylightBias,
        _ => 0,
    };
    let total_minutes = i64::from(tzi.Bias).saturating_add(i64::from(extra_bias));
    total_minutes.saturating_mul(-60)
}

pub(super) fn time_ctx(state: &SharedWindowState) -> TimeCtx {
    TimeCtx {
        now_secs: current_unix_secs(),
        now_ms: u64::try_from(state.history_origin.elapsed().as_millis()).unwrap_or(u64::MAX),
        utc_offset_secs: local_utc_offset_secs(),
    }
}

fn ensure_rows_cache(state: &SharedWindowState, time: &TimeCtx) {
    let today = time.today_day();
    let mut cache = state.history_rows_cache.borrow_mut();
    if cache.valid
        && cache.data_rev == state.history_revision
        && cache.state_rev == state.history_state.revision
        && cache.today_day == today
    {
        return;
    }
    cache.rows = state.history_state.build_rows(&state.history, time);
    cache.data_rev = state.history_revision;
    cache.state_rev = state.history_state.revision;
    cache.today_day = today;
    cache.valid = true;
}

/// Computes the current virtualized [`HistoryPageLayout`] for `state` at logical `chrome_top`.
pub(super) fn compute_history_layout(
    state: &SharedWindowState,
    chrome_top: u32,
) -> HistoryPageLayout {
    let time = time_ctx(state);
    ensure_rows_cache(state, &time);
    let cache = state.history_rows_cache.borrow();
    let closed_visible = state.history_state.closed_visible(&state.recently_closed);
    let logical_h = chrome_logical_px(state.client_height_px, state.chrome_scale_dpi);
    let viewport_bottom_y = if chrome_top == 0 {
        logical_h
    } else {
        logical_h.max(chrome_top)
    };
    HistoryPageLayout::compute(&HistoryLayoutInput {
        chrome_width: state.chrome_width(),
        chrome_top,
        viewport_bottom_y,
        scroll_y: state.history_scroll_y,
        items: &state.history,
        rows: &cache.rows,
        closed: &state.recently_closed,
        closed_visible: &closed_visible,
        state: &state.history_state,
        time,
    })
}

/// Computes maximum vertical scroll distance for the timeline area below the sticky header.
pub(super) fn history_max_scroll(state: &SharedWindowState, chrome_top: u32) -> u32 {
    let layout = compute_history_layout(state, 0);
    let view_h = chrome_logical_px(state.client_height_px, state.chrome_scale_dpi)
        .saturating_sub(chrome_top);
    let timeline_view_h = view_h.saturating_sub(layout.header_bottom_y);
    layout.total_timeline_height.saturating_sub(timeline_view_h)
}

/// Hit-tests `(x, y)` in logical window coordinates against the native History page.
pub(super) fn hit_test_history_page(
    state: &SharedWindowState,
    x: u32,
    y: u32,
    chrome_top: u32,
) -> Option<HistoryPageHit> {
    let layout = compute_history_layout(state, chrome_top);
    layout.hit_test(x, y, chrome_top, state.history_scroll_y)
}

/// Arms or disarms the undo-toast expiry timer on `hwnd`.
pub(super) fn sync_toast_timer(hwnd: HWND, state: &mut SharedWindowState) {
    let need = state.showing_native_home
        && state.native_home_show_history
        && state.history_state.toast.is_some();
    if need && !state.history_toast_timer_armed {
        // SAFETY: `hwnd` is a live window owned by this UI thread.
        state.history_toast_timer_armed =
            unsafe { SetTimer(hwnd, HISTORY_TOAST_TIMER, HISTORY_TOAST_POLL_MS, None) } != 0;
    } else if !need && state.history_toast_timer_armed {
        // SAFETY: `hwnd` owns `HISTORY_TOAST_TIMER` on this UI thread.
        unsafe { KillTimer(hwnd, HISTORY_TOAST_TIMER) };
        state.history_toast_timer_armed = false;
    }
}

/// Advances the toast timer; returns `true` when the toast expired and a repaint is needed.
pub(super) fn tick_toast_timer(hwnd: HWND, state: &mut SharedWindowState) -> bool {
    let had = state.history_state.toast.is_some();
    let time = time_ctx(state);
    let _ = state
        .history_state
        .apply(&state.history, &time, HistoryAction::Tick);
    let has = state.history_state.toast.is_some();
    sync_toast_timer(hwnd, state);
    had && !has
}

fn dispatch_effects(state: &mut SharedWindowState, effects: Vec<HistoryEffect>) -> ClickAction {
    let mut action = ClickAction::None;
    for fx in effects {
        match fx {
            HistoryEffect::Navigate { url, disposition } => match disposition {
                Disposition::CurrentTab => state.commands.push_back(UiCommand::Navigate(url)),
                Disposition::BackgroundTab => {
                    state.commands.push_back(UiCommand::OpenUrlInNewTab {
                        url,
                        background: true,
                    })
                }
                Disposition::Incognito => {
                    state.commands.push_back(UiCommand::OpenUrlInIncognito(url));
                }
            },
            HistoryEffect::OpenMany(urls) => {
                for url in urls {
                    state.commands.push_back(UiCommand::OpenUrlInNewTab {
                        url,
                        background: true,
                    });
                }
            }
            HistoryEffect::Delete { spec, .. } => match spec {
                DeleteSpec::Urls(urls) if urls.len() == 1 => {
                    if let Some(url) = urls.into_iter().next() {
                        state.commands.push_back(UiCommand::DeleteHistoryEntry(url));
                    }
                }
                DeleteSpec::Urls(urls) => {
                    state.commands.push_back(UiCommand::DeleteHistoryUrls(urls));
                }
                DeleteSpec::Since { start_secs } => {
                    state
                        .commands
                        .push_back(UiCommand::DeleteHistorySince(start_secs));
                }
                DeleteSpec::Host(host) => {
                    state.commands.push_back(UiCommand::ForgetHistorySite(host));
                }
                DeleteSpec::All => {
                    state.commands.push_back(UiCommand::ClearHistory);
                }
            },
            HistoryEffect::Restore(entries) => {
                state
                    .commands
                    .push_back(UiCommand::RestoreHistoryEntries(entries));
            }
            HistoryEffect::CopyUrl(url) => {
                state.commands.push_back(UiCommand::CopyToClipboard(url));
            }
            HistoryEffect::Bookmark { url, title } => {
                state
                    .commands
                    .push_back(UiCommand::BookmarkUrl { title, url });
            }
            HistoryEffect::RestoreClosedTab(stack_index) => {
                state
                    .commands
                    .push_back(UiCommand::ReopenClosedTabAt(stack_index));
            }
            HistoryEffect::SetSearchText(text) => {
                state.native_home_search.clone_from(&text);
                if text.is_empty() {
                    action = ClickAction::ClearHistorySearch(state.history_search_hwnd);
                }
            }
            HistoryEffect::FocusSearch => {
                if !state.history_search_hwnd.is_null() {
                    action = ClickAction::FocusEdit(state.history_search_hwnd);
                }
            }
        }
    }
    action
}

fn clamp_scroll(state: &mut SharedWindowState, chrome_top: u32) {
    let max_scroll = history_max_scroll(state, chrome_top);
    state.history_scroll_y = state.history_scroll_y.min(max_scroll);
}

fn scroll_focus_into_view(state: &mut SharedWindowState, chrome_top: u32) {
    let Some(focus_url) = state.history_state.focus.as_deref() else {
        return;
    };
    let Some(item_idx) = state.history.iter().position(|it| it.url == focus_url) else {
        return;
    };
    let time = time_ctx(state);
    ensure_rows_cache(state, &time);
    let layout = compute_history_layout(state, 0);
    let cache = state.history_rows_cache.borrow();
    let Some((y1, y2)) = entry_span(&cache.rows, layout.timeline_top_y, item_idx) else {
        return;
    };
    drop(cache);
    let view_h = chrome_logical_px(state.client_height_px, state.chrome_scale_dpi)
        .saturating_sub(chrome_top);
    let vis_top = state
        .history_scroll_y
        .saturating_add(layout.header_bottom_y);
    let vis_bot = state.history_scroll_y.saturating_add(view_h);
    let pad = 12_u32;
    if y1 < vis_top.saturating_add(pad) {
        state.history_scroll_y = y1
            .saturating_sub(layout.header_bottom_y)
            .saturating_sub(pad);
    } else if y2.saturating_add(pad) > vis_bot {
        state.history_scroll_y = y2.saturating_add(pad).saturating_sub(view_h);
    }
    clamp_scroll(state, chrome_top);
}

fn apply_action(
    hwnd: HWND,
    state: &mut SharedWindowState,
    chrome_top: u32,
    action: HistoryAction,
) -> ClickAction {
    let time = time_ctx(state);
    let effects = state.history_state.apply(&state.history, &time, action);
    let click = dispatch_effects(state, effects);
    clamp_scroll(state, chrome_top);
    sync_toast_timer(hwnd, state);
    click
}

/// Handles a primary pointer click inside the native History page and queues [`UiCommand`]s.
pub(super) fn handle_history_page_click(
    hwnd: HWND,
    state: &mut SharedWindowState,
    x: u32,
    y: u32,
    chrome_top: u32,
    ctrl: bool,
    shift: bool,
) -> ClickAction {
    let layout = compute_history_layout(state, chrome_top);
    let Some(hit) = layout.hit_test(x, y, chrome_top, state.history_scroll_y) else {
        return ClickAction::None;
    };
    match hit {
        HistoryPageHit::Inert => ClickAction::None,
        HistoryPageHit::ClearHistory => {
            if !state.history.is_empty() {
                apply_action(hwnd, state, chrome_top, HistoryAction::OpenClearDialog)
            } else {
                ClickAction::None
            }
        }
        HistoryPageHit::ClearSearch => {
            state.native_home_search.clear();
            let _ = apply_action(
                hwnd,
                state,
                chrome_top,
                HistoryAction::SetQuery(String::new()),
            );
            state
                .commands
                .push_back(UiCommand::SearchHistory(String::new()));
            ClickAction::ClearHistorySearch(state.history_search_hwnd)
        }
        HistoryPageHit::EmptyClearSearch => {
            state.native_home_search.clear();
            state.history_state.date_filter = crate::history_state::DateFilter::All;
            state.history_state.site_filter = None;
            let _ = apply_action(
                hwnd,
                state,
                chrome_top,
                HistoryAction::SetQuery(String::new()),
            );
            state.history_state.revision = state.history_state.revision.wrapping_add(1);
            state
                .commands
                .push_back(UiCommand::SearchHistory(String::new()));
            ClickAction::ClearHistorySearch(state.history_search_hwnd)
        }
        HistoryPageHit::SearchBox => {
            if state.history_search_hwnd.is_null() {
                ClickAction::None
            } else {
                ClickAction::FocusEdit(state.history_search_hwnd)
            }
        }
        HistoryPageHit::Checkbox(idx) => {
            let Some(url) = state.history.get(idx).map(|it| it.url.clone()) else {
                return ClickAction::None;
            };
            apply_action(
                hwnd,
                state,
                chrome_top,
                HistoryAction::ToggleCheckbox { url, shift },
            )
        }
        HistoryPageHit::Entry(idx) => {
            let Some(url) = state.history.get(idx).map(|it| it.url.clone()) else {
                return ClickAction::None;
            };
            apply_action(
                hwnd,
                state,
                chrome_top,
                HistoryAction::ClickEntry { url, ctrl, shift },
            )
        }
        HistoryPageHit::MenuBtn(idx) => {
            let Some(url) = state.history.get(idx).map(|it| it.url.clone()) else {
                return ClickAction::None;
            };
            apply_action(
                hwnd,
                state,
                chrome_top,
                HistoryAction::OpenMenu { url, x, y },
            )
        }
        HistoryPageHit::DeleteEntry(idx) => {
            let Some(url) = state.history.get(idx).map(|it| it.url.clone()) else {
                return ClickAction::None;
            };
            apply_action(hwnd, state, chrome_top, HistoryAction::DeleteEntry(url))
        }
        HistoryPageHit::RunToggle(idx) => {
            let Some(url) = state.history.get(idx).map(|it| it.url.clone()) else {
                return ClickAction::None;
            };
            apply_action(hwnd, state, chrome_top, HistoryAction::ToggleRun(url))
        }
        HistoryPageHit::SiteHeader(group_idx) => {
            let site = site_key_for_group(state, group_idx);
            if let Some(site) = site {
                apply_action(hwnd, state, chrome_top, HistoryAction::ToggleSite(site))
            } else {
                ClickAction::None
            }
        }
        HistoryPageHit::SiteClear(group_idx) => {
            let site = site_key_for_group(state, group_idx);
            if let Some(site) = site {
                apply_action(hwnd, state, chrome_top, HistoryAction::ForgetSite(site))
            } else {
                ClickAction::None
            }
        }
        HistoryPageHit::PaneTab(pane) => {
            apply_action(hwnd, state, chrome_top, HistoryAction::SetPane(pane))
        }
        HistoryPageHit::ViewToggle(view) => {
            apply_action(hwnd, state, chrome_top, HistoryAction::SetView(view))
        }
        HistoryPageHit::DateChip => {
            apply_action(hwnd, state, chrome_top, HistoryAction::CycleDateFilter)
        }
        HistoryPageHit::SortChip => apply_action(hwnd, state, chrome_top, HistoryAction::CycleSort),
        HistoryPageHit::CollapseToggle => {
            apply_action(hwnd, state, chrome_top, HistoryAction::ToggleCollapseRuns)
        }
        HistoryPageHit::SiteFilterClear => {
            apply_action(hwnd, state, chrome_top, HistoryAction::ClearSiteFilter)
        }
        HistoryPageHit::BulkOpen => {
            apply_action(hwnd, state, chrome_top, HistoryAction::OpenSelected)
        }
        HistoryPageHit::BulkDelete => {
            apply_action(hwnd, state, chrome_top, HistoryAction::DeleteSelected)
        }
        HistoryPageHit::BulkCancel => {
            apply_action(hwnd, state, chrome_top, HistoryAction::CancelSelection)
        }
        HistoryPageHit::ClosedEntry(ci) => {
            let Some(stack_index) = state.recently_closed.get(ci).map(|c| c.stack_index) else {
                return ClickAction::None;
            };
            apply_action(
                hwnd,
                state,
                chrome_top,
                HistoryAction::RestoreClosed(stack_index),
            )
        }
        HistoryPageHit::DialogOption(range) => {
            apply_action(hwnd, state, chrome_top, HistoryAction::DialogSelect(range))
        }
        HistoryPageHit::DialogConfirm => {
            apply_action(hwnd, state, chrome_top, HistoryAction::DialogConfirm)
        }
        HistoryPageHit::DialogCancel | HistoryPageHit::DialogBackdrop => {
            apply_action(hwnd, state, chrome_top, HistoryAction::DialogCancel)
        }
        HistoryPageHit::MenuItem(idx) => {
            apply_action(hwnd, state, chrome_top, HistoryAction::MenuActivate(idx))
        }
        HistoryPageHit::MenuBackdrop => {
            apply_action(hwnd, state, chrome_top, HistoryAction::CloseMenu)
        }
        HistoryPageHit::ToastUndo => apply_action(hwnd, state, chrome_top, HistoryAction::Undo),
    }
}

/// Handles a middle-click inside the native History page (opens row in background tab).
pub(super) fn handle_history_middle_click(
    hwnd: HWND,
    state: &mut SharedWindowState,
    x: u32,
    y: u32,
    chrome_top: u32,
) -> bool {
    let layout = compute_history_layout(state, chrome_top);
    match layout.hit_test(x, y, chrome_top, state.history_scroll_y) {
        Some(HistoryPageHit::Entry(idx) | HistoryPageHit::Checkbox(idx)) => {
            if let Some(url) = state.history.get(idx).map(|it| it.url.clone()) {
                let _ = apply_action(
                    hwnd,
                    state,
                    chrome_top,
                    HistoryAction::MiddleClickEntry(url),
                );
                return true;
            }
            false
        }
        _ => false,
    }
}

/// Handles a right-click inside the native History page (opens context menu on row).
pub(super) fn handle_history_right_click(
    hwnd: HWND,
    state: &mut SharedWindowState,
    x: u32,
    y: u32,
    chrome_top: u32,
) -> bool {
    let layout = compute_history_layout(state, chrome_top);
    let hit = layout.hit_test(x, y, chrome_top, state.history_scroll_y);
    match hit {
        Some(
            HistoryPageHit::Entry(idx)
            | HistoryPageHit::Checkbox(idx)
            | HistoryPageHit::MenuBtn(idx)
            | HistoryPageHit::DeleteEntry(idx)
            | HistoryPageHit::RunToggle(idx),
        ) => {
            if let Some(url) = state.history.get(idx).map(|it| it.url.clone()) {
                let _ = apply_action(
                    hwnd,
                    state,
                    chrome_top,
                    HistoryAction::OpenMenu { url, x, y },
                );
                return true;
            }
            false
        }
        _ => {
            if state.history_state.menu.is_some() {
                let _ = apply_action(hwnd, state, chrome_top, HistoryAction::CloseMenu);
                return true;
            }
            false
        }
    }
}

/// Handles `WM_KEYDOWN` when the native History page is active.
///
/// Returns `Some(ClickAction)` when the key was consumed by the History page.
pub(super) fn handle_history_keydown(
    hwnd: HWND,
    state: &mut SharedWindowState,
    vk: u16,
    ctrl: bool,
    alt: bool,
    chrome_top: u32,
) -> Option<ClickAction> {
    if alt {
        return None;
    }
    if ctrl {
        return match vk {
            0x46 => Some(apply_action(
                hwnd,
                state,
                chrome_top,
                HistoryAction::FocusSearch,
            )),
            0x41 => Some(apply_action(
                hwnd,
                state,
                chrome_top,
                HistoryAction::SelectAll,
            )),
            _ => None,
        };
    }
    let action = match vk {
        0x1B => HistoryAction::Escape,
        0x26 => HistoryAction::Key(HistoryKey::Up),
        0x28 => HistoryAction::Key(HistoryKey::Down),
        0x21 => HistoryAction::Key(HistoryKey::PageUp),
        0x22 => HistoryAction::Key(HistoryKey::PageDown),
        0x24 => HistoryAction::Key(HistoryKey::Home),
        0x23 => HistoryAction::Key(HistoryKey::End),
        0x0D => HistoryAction::Key(HistoryKey::Enter),
        0x2E => HistoryAction::Key(HistoryKey::Delete),
        0x20 => HistoryAction::Key(HistoryKey::Space),
        _ => return None,
    };
    let is_nav = matches!(
        action,
        HistoryAction::Key(
            HistoryKey::Up
                | HistoryKey::Down
                | HistoryKey::PageUp
                | HistoryKey::PageDown
                | HistoryKey::Home
                | HistoryKey::End
        )
    );
    let click = apply_action(hwnd, state, chrome_top, action);
    if is_nav {
        scroll_focus_into_view(state, chrome_top);
    }
    Some(click)
}

fn site_key_for_group(state: &SharedWindowState, group_idx: usize) -> Option<String> {
    let time = time_ctx(state);
    ensure_rows_cache(state, &time);
    let cache = state.history_rows_cache.borrow();
    match cache.rows.groups.get(group_idx).map(|g| &g.kind) {
        Some(GroupKind::Site { site, .. }) => Some(site.clone()),
        _ => None,
    }
}

/// Paints the entire native History surface below `top` using an off-screen 32bpp DIB.
#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
pub(super) fn paint_native_history_cpu(
    hdc: HDC,
    state: &SharedWindowState,
    top: i32,
    w: i32,
    h: i32,
) {
    let body_w = w.max(1);
    let body_h = (h - top).max(1);
    let Ok(w_u32) = u32::try_from(body_w) else {
        return;
    };
    let Ok(h_u32) = u32::try_from(body_h) else {
        return;
    };

    // SAFETY: Transient off-screen 32bpp DIB for flicker-free CPU rendering; cleaned up below.
    unsafe {
        let mem_dc = CreateCompatibleDC(ptr::null_mut());
        if mem_dc.is_null() {
            return;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
                biWidth: body_w,
                biHeight: -body_h,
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
        let bitmap = CreateDIBSection(
            mem_dc,
            &raw const bmi,
            DIB_RGB_COLORS,
            &raw mut bits_ptr,
            ptr::null_mut(),
            0,
        );
        if bitmap.is_null() || bits_ptr.is_null() {
            if !bitmap.is_null() {
                DeleteObject(bitmap.cast());
            }
            DeleteDC(mem_dc);
            return;
        }
        let old_bmp = SelectObject(mem_dc, bitmap.cast());
        let byte_len = (w_u32 as usize)
            .saturating_mul(h_u32 as usize)
            .saturating_mul(4);
        let bits = std::slice::from_raw_parts_mut(bits_ptr.cast::<u8>(), byte_len);

        let dpi = state.chrome_scale_dpi.max(DEFAULT_DPI);
        let scale = dpi as f32 / DEFAULT_DPI as f32;
        let layout = compute_history_layout(state, 0);
        let logical_height = chrome_logical_px(h_u32, dpi);
        let logical_width = chrome_logical_px(w_u32, dpi);
        let scroll_y = state.history_scroll_y;
        let scroll_phys = to_i32(scale_px_for_dpi(scroll_y, dpi)).unwrap_or(0);
        let header_bottom_phys = to_i32(scale_px_for_dpi(layout.header_bottom_y, dpi)).unwrap_or(0);

        // Pass 1: Scrollable timeline vector shapes and favicons.
        {
            let mut canvas = PixelCanvas::new(bits, w_u32, h_u32);
            canvas.clear(colors::NATIVE_HOME_BG);
            canvas.set_transform(scale, scroll_phys);
            paint_timeline_shapes(&mut canvas, state, &layout, scroll_y, logical_height);
        }

        // Pass 2: Scrollable timeline ClearType text, clipped cleanly beneath the sticky header.
        GdiFlush();
        let saved_dc = SaveDC(mem_dc);
        IntersectClipRect(mem_dc, 0, header_bottom_phys, body_w, body_h);
        SetViewportOrgEx(mem_dc, 0, -scroll_phys, ptr::null_mut());
        paint_timeline_texts(mem_dc, state, &layout, dpi, scroll_y, logical_height);
        RestoreDC(mem_dc, saved_dc);

        // Pass 3: Sticky header shapes and optional scrollbar thumb (unshifted).
        GdiFlush();
        {
            let mut canvas = PixelCanvas::new(bits, w_u32, h_u32);
            canvas.set_transform(scale, 0);
            paint_sticky_header_shapes(
                &mut canvas,
                state,
                &layout,
                scroll_y,
                logical_width,
                logical_height,
            );
        }

        // Pass 4: Sticky header ClearType text.
        GdiFlush();
        paint_sticky_header_texts(mem_dc, state, &layout, dpi);

        // Pass 5: In-surface overlays (toast, context menu, clear dialog) above everything.
        if layout.toast.is_some() || layout.menu.is_some() || layout.dialog.is_some() {
            GdiFlush();
            {
                let mut canvas = PixelCanvas::new(bits, w_u32, h_u32);
                canvas.set_transform(scale, 0);
                paint_overlay_shapes(&mut canvas, state, &layout);
            }
            GdiFlush();
            paint_overlay_texts(mem_dc, state, &layout, dpi);
        }

        BitBlt(hdc, 0, top, body_w, body_h, mem_dc, 0, 0, SRCCOPY);

        SelectObject(mem_dc, old_bmp);
        DeleteObject(bitmap.cast());
        DeleteDC(mem_dc);
    }
}

fn is_visible(y1: u32, y2: u32, min_y: u32, max_y: u32) -> bool {
    y2 > min_y && y1 < max_y
}

#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
fn paint_timeline_shapes(
    canvas: &mut PixelCanvas<'_>,
    state: &SharedWindowState,
    layout: &HistoryPageLayout,
    scroll_y: u32,
    view_h: u32,
) {
    let vis_min = scroll_y.saturating_add(layout.header_bottom_y);
    let vis_max = scroll_y.saturating_add(view_h);

    if let Some(empty_card) = layout.empty_card_rect {
        if is_visible(empty_card.y1, empty_card.y2, vis_min, vis_max) {
            paint_rect_rounded(
                canvas,
                empty_card,
                CARD_RADIUS_PX,
                colors::SURFACE_CARD,
                255,
            );
            stroke_rect_rounded(
                canvas,
                empty_card,
                CARD_RADIUS_PX,
                1.0,
                colors::BORDER_SUBTLE,
                255,
            );

            let well_size = 44_u32;
            let wx1 = empty_card.center_x().saturating_sub(well_size / 2);
            let wy1 = empty_card.y1.saturating_add(26);
            let well = RectPx::new(
                wx1,
                wy1,
                wx1.saturating_add(well_size),
                wy1.saturating_add(well_size),
            );
            paint_rect_rounded(canvas, well, 12.0, colors::SURFACE_ELEVATED, 255);
            stroke_rect_rounded(canvas, well, 12.0, 1.0, colors::BORDER_SUBTLE, 255);

            let ic_x = well.center_x() as f32;
            let ic_y = well.center_y() as f32;
            if layout.empty_kind == Some(EmptyKind::NoMatches) {
                icons::draw_search(canvas, ic_x, ic_y, colors::TEXT_MUTED);
            } else {
                icons::draw_history_clock(canvas, ic_x, ic_y, colors::TEXT_MUTED);
            }

            if let Some(btn) = layout.empty_clear_search_btn {
                let hovered = state.history_hovered == Some(HistoryPageHit::EmptyClearSearch);
                let radius = btn.height() as f32 * 0.5;
                paint_rect_rounded(
                    canvas,
                    btn,
                    radius,
                    if hovered {
                        colors::SURFACE_GHOST_HOVER
                    } else {
                        colors::SURFACE_ELEVATED
                    },
                    255,
                );
                stroke_rect_rounded(
                    canvas,
                    btn,
                    radius,
                    1.0,
                    if hovered {
                        colors::BORDER_DEFAULT
                    } else {
                        colors::BORDER_SUBTLE
                    },
                    255,
                );
            }
        }
        return;
    }

    if let Some(card) = layout.closed_card {
        paint_rect_rounded(canvas, card, CARD_RADIUS_PX, colors::SURFACE_CARD, 255);
        stroke_rect_rounded(
            canvas,
            card,
            CARD_RADIUS_PX,
            1.0,
            colors::BORDER_SUBTLE,
            255,
        );
        for (pos, row) in layout.closed_rows.iter().enumerate() {
            if pos > 0 || row.row_rect.y1 > card.y1 {
                canvas.h_line(
                    to_i32(row.row_rect.x1.saturating_add(16)).unwrap_or(0),
                    to_i32(row.row_rect.y1).unwrap_or(0),
                    to_i32(row.row_rect.x2.saturating_sub(16)).unwrap_or(0),
                    colors::BORDER_SUBTLE,
                );
            }
            if state.history_hovered == Some(HistoryPageHit::ClosedEntry(row.closed_index)) {
                let highlight = RectPx::new(
                    row.row_rect.x1.saturating_add(5),
                    row.row_rect.y1.saturating_add(3),
                    row.row_rect.x2.saturating_sub(5),
                    row.row_rect.y2.saturating_sub(3),
                );
                paint_rect_rounded(canvas, highlight, 9.0, colors::SURFACE_ROW_HOVER, 255);
            }
            if let Some(item) = state.recently_closed.get(row.closed_index) {
                paint_avatar(
                    canvas,
                    row.avatar_rect,
                    &item.url,
                    item.favicon_rgba_16x16.as_deref(),
                );
            }
        }
        return;
    }

    let multi = state.history_state.multi_select();
    for section in &layout.sections {
        if !is_visible(section.heading_y, section.card_rect.y2, vis_min, vis_max) {
            continue;
        }
        paint_rect_rounded(
            canvas,
            section.card_rect,
            CARD_RADIUS_PX,
            colors::SURFACE_CARD,
            255,
        );
        stroke_rect_rounded(
            canvas,
            section.card_rect,
            CARD_RADIUS_PX,
            1.0,
            colors::BORDER_SUBTLE,
            255,
        );

        if let Some(hdr) = &section.site_header {
            let hdr_hovered = matches!(
                state.history_hovered,
                Some(HistoryPageHit::SiteHeader(gi) | HistoryPageHit::SiteClear(gi))
                    if gi == section.group_index
            );
            if hdr_hovered {
                let hi = RectPx::new(
                    hdr.rect.x1 + 4,
                    hdr.rect.y1 + 3,
                    hdr.rect.x2 - 4,
                    hdr.rect.y2 - 3,
                );
                paint_rect_rounded(canvas, hi, 9.0, colors::SURFACE_ROW_HOVER, 255);
            }
            if hdr.expanded {
                icons::draw_chevron_down(
                    canvas,
                    hdr.chevron_cx as f32,
                    hdr.chevron_cy as f32,
                    colors::TEXT_SECONDARY,
                );
            } else {
                icons::draw_chevron_right(
                    canvas,
                    hdr.chevron_cx as f32,
                    hdr.chevron_cy as f32,
                    colors::TEXT_MUTED,
                );
            }
            if let Some(rep) = state.history.get(hdr.rep_item) {
                paint_avatar(
                    canvas,
                    hdr.avatar_rect,
                    &rep.url,
                    rep.favicon_rgba_16x16.as_deref(),
                );
            }
            let clr_hover =
                state.history_hovered == Some(HistoryPageHit::SiteClear(section.group_index));
            let rad = hdr.clear_btn.height() as f32 * 0.5;
            paint_rect_rounded(
                canvas,
                hdr.clear_btn,
                rad,
                if clr_hover {
                    colors::DANGER_GHOST_BG_HOVER
                } else {
                    colors::DANGER_GHOST_BG
                },
                255,
            );
            stroke_rect_rounded(
                canvas,
                hdr.clear_btn,
                rad,
                1.0,
                if clr_hover {
                    colors::DANGER_GHOST_BORDER_HOVER
                } else {
                    colors::DANGER_GHOST_BORDER
                },
                255,
            );
        }

        for row in &section.rows {
            if !is_visible(row.row_rect.y1, row.row_rect.y2, vis_min, vis_max) {
                continue;
            }
            if row.row_rect.y1 > section.card_rect.y1 {
                canvas.h_line(
                    to_i32(row.row_rect.x1.saturating_add(16)).unwrap_or(0),
                    to_i32(row.row_rect.y1).unwrap_or(0),
                    to_i32(row.row_rect.x2.saturating_sub(16)).unwrap_or(0),
                    colors::BORDER_SUBTLE,
                );
            }

            let Some(item) = state.history.get(row.entry_index) else {
                continue;
            };
            let selected = state.history_state.selected.contains(&item.url);
            let focused = state.history_state.focus.as_deref() == Some(item.url.as_str());
            let row_hovered = matches!(
                state.history_hovered,
                Some(
                    HistoryPageHit::Entry(idx)
                        | HistoryPageHit::Checkbox(idx)
                        | HistoryPageHit::MenuBtn(idx)
                        | HistoryPageHit::DeleteEntry(idx)
                        | HistoryPageHit::RunToggle(idx)
                ) if idx == row.entry_index
            );
            let highlight = RectPx::new(
                row.row_rect.x1.saturating_add(5),
                row.row_rect.y1.saturating_add(3),
                row.row_rect.x2.saturating_sub(5),
                row.row_rect.y2.saturating_sub(3),
            );
            if selected {
                let tint = lerp_rgb(colors::SURFACE_CARD, colors::ACCENT_INDIGO, 0.16);
                paint_rect_rounded(canvas, highlight, 9.0, tint, 255);
            } else if row_hovered {
                paint_rect_rounded(canvas, highlight, 9.0, colors::SURFACE_ROW_HOVER, 255);
            }
            if focused {
                stroke_rect_rounded(canvas, highlight, 9.0, 1.5, colors::ACCENT_INDIGO, 220);
            }

            // Checkbox replaces the avatar on hover, selection, or active multi-select mode.
            let show_checkbox = multi || selected || row_hovered;
            if show_checkbox {
                let cb_size = 20_u32;
                let cx1 = row.avatar_rect.center_x().saturating_sub(cb_size / 2);
                let cy1 = row.avatar_rect.center_y().saturating_sub(cb_size / 2);
                let cb = RectPx::new(cx1, cy1, cx1 + cb_size, cy1 + cb_size);
                let cb_hover =
                    state.history_hovered == Some(HistoryPageHit::Checkbox(row.entry_index));
                if selected {
                    paint_rect_rounded(canvas, cb, 6.0, colors::ACCENT_INDIGO, 255);
                    icons::draw_check(
                        canvas,
                        cb.center_x() as f32,
                        cb.center_y() as f32,
                        0.85,
                        colors::WHITE,
                    );
                } else {
                    paint_rect_rounded(canvas, cb, 6.0, colors::SURFACE_ELEVATED, 255);
                    stroke_rect_rounded(
                        canvas,
                        cb,
                        6.0,
                        1.2,
                        if cb_hover {
                            colors::ACCENT_INDIGO
                        } else {
                            colors::BORDER_STRONG
                        },
                        255,
                    );
                }
            } else {
                paint_avatar(
                    canvas,
                    row.avatar_rect,
                    &item.url,
                    item.favicon_rgba_16x16.as_deref(),
                );
            }

            if let Some(pill) = row.run_pill {
                let p_hover =
                    state.history_hovered == Some(HistoryPageHit::RunToggle(row.entry_index));
                paint_rect_rounded(
                    canvas,
                    pill,
                    pill.height() as f32 * 0.5,
                    if row.run_expanded || p_hover {
                        colors::SURFACE_GHOST_HOVER
                    } else {
                        colors::SURFACE_ELEVATED
                    },
                    255,
                );
                stroke_rect_rounded(
                    canvas,
                    pill,
                    pill.height() as f32 * 0.5,
                    1.0,
                    if row.run_expanded {
                        colors::ACCENT_INDIGO
                    } else {
                        colors::BORDER_DEFAULT
                    },
                    255,
                );
            }

            // Trailing `⋯` context-menu button.
            let menu_hovered =
                state.history_hovered == Some(HistoryPageHit::MenuBtn(row.entry_index));
            if menu_hovered {
                paint_rect_rounded(
                    canvas,
                    row.menu_btn,
                    ROW_ICON_BTN_RADIUS_PX,
                    colors::SURFACE_GHOST_HOVER,
                    255,
                );
                stroke_rect_rounded(
                    canvas,
                    row.menu_btn,
                    ROW_ICON_BTN_RADIUS_PX,
                    1.0,
                    colors::BORDER_DEFAULT,
                    255,
                );
            }
            let dot_col = if menu_hovered {
                colors::TEXT_PRIMARY
            } else if row_hovered {
                colors::TEXT_SECONDARY
            } else {
                colors::ICON_MUTED
            };
            let mcy = row.menu_btn.center_y() as f32;
            let mcx = row.menu_btn.center_x() as f32;
            for dx in [-4.5_f32, 0.0, 4.5] {
                canvas.fill_circle(mcx + dx, mcy, 1.4, dot_col, 255);
            }

            // Trailing `×` delete button.
            let del_hovered =
                state.history_hovered == Some(HistoryPageHit::DeleteEntry(row.entry_index));
            if del_hovered {
                paint_rect_rounded(
                    canvas,
                    row.delete_btn,
                    ROW_ICON_BTN_RADIUS_PX,
                    colors::DANGER_ICON_HOVER_BG,
                    255,
                );
                stroke_rect_rounded(
                    canvas,
                    row.delete_btn,
                    ROW_ICON_BTN_RADIUS_PX,
                    1.0,
                    colors::DANGER_GHOST_BORDER,
                    255,
                );
            }
            icons::draw_close(
                canvas,
                row.delete_btn.center_x() as f32,
                row.delete_btn.center_y() as f32,
                4.0,
                1.35,
                if del_hovered {
                    colors::DANGER_GHOST_TEXT_HOVER
                } else if row_hovered {
                    colors::TEXT_SECONDARY
                } else {
                    colors::ICON_MUTED
                },
            );
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_avatar(
    canvas: &mut PixelCanvas<'_>,
    avatar_rect: RectPx,
    url: &str,
    favicon: Option<&[u8; 1024]>,
) {
    if let Some(favicon) = favicon {
        paint_rect_rounded(
            canvas,
            avatar_rect,
            AVATAR_RADIUS_PX,
            colors::SURFACE_ELEVATED,
            255,
        );
        stroke_rect_rounded(
            canvas,
            avatar_rect,
            AVATAR_RADIUS_PX,
            1.0,
            colors::BORDER_SUBTLE,
            255,
        );
        let dst_x = to_i32(avatar_rect.x1.saturating_add(7)).unwrap_or(0);
        let dst_y = to_i32(avatar_rect.y1.saturating_add(7)).unwrap_or(0);
        canvas.blit_rgba_16x16(dst_x, dst_y, favicon);
        return;
    }

    if let Some((_initial, hue)) = domain_fallback_badge(url) {
        let base = 0x18_18_22;
        let bg = lerp_rgb(base, hue, 0.16);
        let border = lerp_rgb(base, hue, 0.34);
        paint_rect_rounded(canvas, avatar_rect, AVATAR_RADIUS_PX, bg, 255);
        stroke_rect_rounded(canvas, avatar_rect, AVATAR_RADIUS_PX, 1.0, border, 255);
        return;
    }

    paint_rect_rounded(
        canvas,
        avatar_rect,
        AVATAR_RADIUS_PX,
        colors::SURFACE_ELEVATED,
        255,
    );
    stroke_rect_rounded(
        canvas,
        avatar_rect,
        AVATAR_RADIUS_PX,
        1.0,
        colors::BORDER_SUBTLE,
        255,
    );
    icons::draw_globe(
        canvas,
        avatar_rect.center_x() as f32,
        avatar_rect.center_y() as f32,
        colors::TEXT_MUTED,
    );
}

#[allow(clippy::too_many_lines)]
fn paint_timeline_texts(
    dc: HDC,
    state: &SharedWindowState,
    layout: &HistoryPageLayout,
    dpi: u32,
    scroll_y: u32,
    view_h: u32,
) {
    let sc = |v: u32| to_i32(scale_px_for_dpi(v, dpi)).unwrap_or(0);
    let vis_min = scroll_y.saturating_add(layout.header_bottom_y);
    let vis_max = scroll_y.saturating_add(view_h);
    let primary_font = if state.semibold_font.is_null() {
        state.ui_font
    } else {
        state.semibold_font
    };
    let old_font = if primary_font.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `primary_font` is valid for the window lifetime.
        unsafe { SelectObject(dc, primary_font.cast()) }
    };

    if let Some(empty_card) = layout.empty_card_rect {
        if is_visible(empty_card.y1, empty_card.y2, vis_min, vis_max) {
            let query = state.history_state.query.trim();
            let (title, detail) = match layout.empty_kind {
                Some(EmptyKind::NoClosedTabs) => (
                    "No recently closed tabs".to_owned(),
                    "Tabs you close in this window will appear here so you can restore them in one click."
                        .to_owned(),
                ),
                Some(EmptyKind::NoMatches) => {
                    let msg = if query.is_empty() {
                        "No history entries match the active filters.".to_owned()
                    } else {
                        format!("No pages matched \"{query}\". Try another keyword or clear your filters.")
                    };
                    ("No matching history".to_owned(), msg)
                }
                _ => (
                    "No browsing history yet".to_owned(),
                    "Pages you visit in Petal will appear here, stored locally on your device."
                        .to_owned(),
                ),
            };
            draw_text_rect(
                dc,
                &title,
                sc(empty_card.x1.saturating_add(24)),
                sc(empty_card.y1.saturating_add(82)),
                sc(empty_card.x2.saturating_sub(24)),
                sc(empty_card.y1.saturating_add(106)),
                color_from_u32(colors::TEXT_PRIMARY),
                DT_CENTER_VCENTER_NOPREFIX,
            );
            if !state.small_font.is_null() {
                unsafe { SelectObject(dc, state.small_font.cast()) };
            }
            let detail_bottom = layout.empty_clear_search_btn.map_or_else(
                || empty_card.y2.saturating_sub(20),
                |b| b.y1.saturating_sub(10),
            );
            draw_text_rect(
                dc,
                &detail,
                sc(empty_card.x1.saturating_add(36)),
                sc(empty_card.y1.saturating_add(108)),
                sc(empty_card.x2.saturating_sub(36)),
                sc(detail_bottom),
                color_from_u32(colors::TEXT_MUTED),
                DT_CENTER_WORDBREAK_NOPREFIX,
            );
            if let Some(btn) = layout.empty_clear_search_btn {
                let hovered = state.history_hovered == Some(HistoryPageHit::EmptyClearSearch);
                draw_text_rect(
                    dc,
                    "Clear filters",
                    sc(btn.x1),
                    sc(btn.y1),
                    sc(btn.x2),
                    sc(btn.y2),
                    color_from_u32(if hovered {
                        colors::TEXT_PRIMARY
                    } else {
                        colors::TEXT_SECONDARY
                    }),
                    DT_CENTER_VCENTER_NOPREFIX,
                );
            }
        }
    } else if layout.closed_card.is_some() {
        for row in &layout.closed_rows {
            let Some(item) = state.recently_closed.get(row.closed_index) else {
                continue;
            };
            if item.favicon_rgba_16x16.is_none() {
                draw_monogram(dc, primary_font, row.avatar_rect, &item.url, dpi);
            }
            if !primary_font.is_null() {
                unsafe { SelectObject(dc, primary_font.cast()) };
            }
            let display_url = format_display_url(&item.url);
            let title_text = if item.title.trim().is_empty() {
                display_url.as_str()
            } else {
                item.title.as_str()
            };
            draw_text_rect(
                dc,
                title_text,
                sc(row.text_x1),
                sc(row.row_rect.y1.saturating_add(8)),
                sc(row.text_x2),
                sc(row.row_rect.y1.saturating_add(30)),
                color_from_u32(colors::TEXT_PRIMARY),
                DT_LEFT_ELLIPSIS,
            );
            if !state.small_font.is_null() {
                unsafe { SelectObject(dc, state.small_font.cast()) };
            }
            draw_text_rect(
                dc,
                &display_url,
                sc(row.text_x1),
                sc(row.row_rect.y1.saturating_add(31)),
                sc(row.text_x2),
                sc(row.row_rect.y1.saturating_add(50)),
                color_from_u32(colors::TEXT_MUTED),
                DT_LEFT_ELLIPSIS,
            );
            if row.time_rect.width() > 0 {
                draw_text_rect(
                    dc,
                    &row.time_label,
                    sc(row.time_rect.x1),
                    sc(row.time_rect.y1),
                    sc(row.time_rect.x2),
                    sc(row.time_rect.y2),
                    color_from_u32(colors::TEXT_MUTED),
                    DT_RIGHT_VCENTER_NOPREFIX,
                );
            }
        }
    } else {
        let multi = state.history_state.multi_select();
        for section in &layout.sections {
            if !is_visible(section.heading_y, section.card_rect.y2, vis_min, vis_max) {
                continue;
            }
            if section.has_heading {
                if !primary_font.is_null() {
                    unsafe { SelectObject(dc, primary_font.cast()) };
                }
                let section_heading = if section.count == 1 {
                    format!("{}  ·  1 visit", section.label)
                } else {
                    format!("{}  ·  {} visits", section.label, section.count)
                };
                draw_text_rect(
                    dc,
                    &section_heading,
                    sc(layout.left.saturating_add(4)),
                    sc(section.heading_y),
                    sc(layout.right),
                    sc(section.heading_y.saturating_add(22)),
                    color_from_u32(colors::TEXT_SECONDARY),
                    DT_LEFT_ELLIPSIS,
                );
            }
            if let Some(hdr) = &section.site_header {
                if let Some(rep) = state.history.get(hdr.rep_item)
                    && rep.favicon_rgba_16x16.is_none()
                {
                    draw_monogram(dc, primary_font, hdr.avatar_rect, &rep.url, dpi);
                }
                if !primary_font.is_null() {
                    unsafe { SelectObject(dc, primary_font.cast()) };
                }
                draw_text_rect(
                    dc,
                    &section.label,
                    sc(hdr.text_x1),
                    sc(hdr.rect.y1 + 5),
                    sc(hdr.text_x2),
                    sc(hdr.rect.y1 + 24),
                    color_from_u32(colors::TEXT_PRIMARY),
                    DT_LEFT_ELLIPSIS,
                );
                if !state.small_font.is_null() {
                    unsafe { SelectObject(dc, state.small_font.cast()) };
                }
                draw_text_rect(
                    dc,
                    &hdr.subtitle,
                    sc(hdr.text_x1),
                    sc(hdr.rect.y1 + 24),
                    sc(hdr.text_x2),
                    sc(hdr.rect.y1 + 42),
                    color_from_u32(colors::TEXT_MUTED),
                    DT_LEFT_ELLIPSIS,
                );
                let clr_hover =
                    state.history_hovered == Some(HistoryPageHit::SiteClear(section.group_index));
                draw_text_rect(
                    dc,
                    "Clear",
                    sc(hdr.clear_btn.x1),
                    sc(hdr.clear_btn.y1),
                    sc(hdr.clear_btn.x2),
                    sc(hdr.clear_btn.y2),
                    color_from_u32(if clr_hover {
                        colors::DANGER_GHOST_TEXT_HOVER
                    } else {
                        colors::DANGER_GHOST_TEXT
                    }),
                    DT_CENTER_VCENTER_NOPREFIX,
                );
            }

            for row in &section.rows {
                if !is_visible(row.row_rect.y1, row.row_rect.y2, vis_min, vis_max) {
                    continue;
                }
                let Some(item) = state.history.get(row.entry_index) else {
                    continue;
                };
                let selected = state.history_state.selected.contains(&item.url);
                let row_hovered = matches!(
                    state.history_hovered,
                    Some(
                        HistoryPageHit::Entry(idx)
                            | HistoryPageHit::Checkbox(idx)
                            | HistoryPageHit::MenuBtn(idx)
                            | HistoryPageHit::DeleteEntry(idx)
                            | HistoryPageHit::RunToggle(idx)
                    ) if idx == row.entry_index
                );
                let show_checkbox = multi || selected || row_hovered;
                if !show_checkbox && item.favicon_rgba_16x16.is_none() {
                    draw_monogram(dc, primary_font, row.avatar_rect, &item.url, dpi);
                }

                if !primary_font.is_null() {
                    unsafe { SelectObject(dc, primary_font.cast()) };
                }
                let display_url = format_display_url(&item.url);
                let title_text = if item.title.trim().is_empty() {
                    display_url.as_str()
                } else {
                    item.title.as_str()
                };
                draw_text_rect(
                    dc,
                    title_text,
                    sc(row.text_x1),
                    sc(row.row_rect.y1.saturating_add(8)),
                    sc(row.text_x2),
                    sc(row.row_rect.y1.saturating_add(30)),
                    color_from_u32(colors::TEXT_PRIMARY),
                    DT_LEFT_ELLIPSIS,
                );

                if !state.small_font.is_null() {
                    unsafe { SelectObject(dc, state.small_font.cast()) };
                }
                draw_text_rect(
                    dc,
                    &display_url,
                    sc(row.text_x1),
                    sc(row.row_rect.y1.saturating_add(31)),
                    sc(row.text_x2),
                    sc(row.row_rect.y1.saturating_add(50)),
                    color_from_u32(colors::TEXT_MUTED),
                    DT_LEFT_ELLIPSIS,
                );
                if let Some(pill) = row.run_pill {
                    let lbl = if row.run_expanded {
                        "Hide".to_owned()
                    } else {
                        format!("+{}", row.run_extra)
                    };
                    draw_text_rect(
                        dc,
                        &lbl,
                        sc(pill.x1),
                        sc(pill.y1),
                        sc(pill.x2),
                        sc(pill.y2),
                        color_from_u32(colors::TEXT_SECONDARY),
                        DT_CENTER_VCENTER_NOPREFIX,
                    );
                }
                if row.time_rect.width() > 0 {
                    draw_text_rect(
                        dc,
                        &row.time_label,
                        sc(row.time_rect.x1),
                        sc(row.time_rect.y1),
                        sc(row.time_rect.x2),
                        sc(row.time_rect.y2),
                        color_from_u32(colors::TEXT_MUTED),
                        DT_RIGHT_VCENTER_NOPREFIX,
                    );
                }
            }
        }
    }

    if is_visible(
        layout.footer_y,
        layout.footer_y.saturating_add(24),
        vis_min,
        vis_max,
    ) {
        if !state.small_font.is_null() {
            unsafe { SelectObject(dc, state.small_font.cast()) };
        }
        draw_text_rect(
            dc,
            "Stored locally on this device  ·  0 Blink Renderers",
            sc(layout.left),
            sc(layout.footer_y),
            sc(layout.right),
            sc(layout.footer_y.saturating_add(22)),
            color_from_u32(colors::TEXT_MUTED),
            DT_CENTER_VCENTER_NOPREFIX,
        );
    }

    if !old_font.is_null() {
        // SAFETY: Restore previous font on `dc`.
        unsafe { SelectObject(dc, old_font) };
    }
}

fn draw_monogram(
    dc: HDC,
    font: windows_sys::Win32::Graphics::Gdi::HFONT,
    avatar_rect: RectPx,
    url: &str,
    dpi: u32,
) {
    let Some((initial, hue)) = domain_fallback_badge(url) else {
        return;
    };
    let sc = |v: u32| to_i32(scale_px_for_dpi(v, dpi)).unwrap_or(0);
    if !font.is_null() {
        // SAFETY: `font` is owned by the window.
        unsafe { SelectObject(dc, font.cast()) };
    }
    let mut buf = [0_u8; 4];
    let letter = initial.encode_utf8(&mut buf);
    let ink = lerp_rgb(hue, colors::WHITE, 0.30);
    draw_text_rect(
        dc,
        letter,
        sc(avatar_rect.x1),
        sc(avatar_rect.y1),
        sc(avatar_rect.x2),
        sc(avatar_rect.y2),
        color_from_u32(ink),
        DT_CENTER_VCENTER_NOPREFIX,
    );
}

#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
fn paint_sticky_header_shapes(
    canvas: &mut PixelCanvas<'_>,
    state: &SharedWindowState,
    layout: &HistoryPageLayout,
    scroll_y: u32,
    view_w: u32,
    view_h: u32,
) {
    canvas.fill_rect(
        0,
        0,
        to_i32(view_w).unwrap_or(0),
        to_i32(layout.header_bottom_y).unwrap_or(0),
        colors::NATIVE_HOME_BG,
    );
    if scroll_y > 0 {
        canvas.h_line(
            0,
            to_i32(layout.header_bottom_y.saturating_sub(1)).unwrap_or(0),
            to_i32(view_w).unwrap_or(0),
            colors::BORDER_SUBTLE,
        );
    }

    let count_rad = layout.count_pill_rect.height() as f32 * 0.5;
    paint_rect_rounded(
        canvas,
        layout.count_pill_rect,
        count_rad,
        colors::SURFACE_ELEVATED,
        255,
    );
    stroke_rect_rounded(
        canvas,
        layout.count_pill_rect,
        count_rad,
        1.0,
        colors::BORDER_SUBTLE,
        255,
    );

    if let Some(status_rect) = layout.status_pill_rect {
        let status_rad = status_rect.height() as f32 * 0.5;
        paint_rect_rounded(canvas, status_rect, status_rad, colors::SURFACE_CARD, 255);
        stroke_rect_rounded(
            canvas,
            status_rect,
            status_rad,
            1.0,
            colors::BORDER_SUBTLE,
            255,
        );
    }

    if let Some(clear_rect) = layout.clear_btn {
        let clear_hover = state.history_hovered == Some(HistoryPageHit::ClearHistory);
        let clear_rad = clear_rect.height() as f32 * 0.5;
        paint_rect_rounded(
            canvas,
            clear_rect,
            clear_rad,
            if clear_hover {
                colors::DANGER_GHOST_BG_HOVER
            } else {
                colors::DANGER_GHOST_BG
            },
            255,
        );
        stroke_rect_rounded(
            canvas,
            clear_rect,
            clear_rad,
            1.0,
            if clear_hover {
                colors::DANGER_GHOST_BORDER_HOVER
            } else {
                colors::DANGER_GHOST_BORDER
            },
            255,
        );
    }

    let search_rad = layout.search_rect.height() as f32 * 0.5;
    let search_hovered = matches!(
        state.history_hovered,
        Some(HistoryPageHit::SearchBox | HistoryPageHit::ClearSearch)
    );
    paint_rect_rounded(
        canvas,
        layout.search_rect,
        search_rad,
        colors::OMNIBOX_FILL,
        255,
    );
    let (border_w, border_col) = if state.history_search_focused {
        (1.5, colors::OMNIBOX_BORDER_FOCUSED)
    } else if search_hovered {
        (1.0, colors::BORDER_STRONG)
    } else {
        (1.0, colors::BORDER_DEFAULT)
    };
    stroke_rect_rounded(
        canvas,
        layout.search_rect,
        search_rad,
        border_w,
        border_col,
        255,
    );
    icons::draw_search(
        canvas,
        layout.search_icon_cx as f32,
        layout.search_rect.center_y() as f32,
        if state.history_search_focused {
            colors::TEXT_PRIMARY
        } else {
            colors::TEXT_MUTED
        },
    );

    if let Some(clear_search_rect) = layout.search_clear_btn {
        let hovered = state.history_hovered == Some(HistoryPageHit::ClearSearch);
        if hovered {
            canvas.fill_circle(
                clear_search_rect.center_x() as f32,
                clear_search_rect.center_y() as f32,
                11.0,
                colors::SURFACE_GHOST_HOVER,
                255,
            );
        }
        icons::draw_close(
            canvas,
            clear_search_rect.center_x() as f32,
            clear_search_rect.center_y() as f32,
            3.8,
            1.35,
            if hovered {
                colors::TEXT_PRIMARY
            } else {
                colors::TEXT_MUTED
            },
        );
    }

    // Header controls (segmented toggles, filter chips, or bulk-action bar).
    for c in &layout.controls {
        if c.style == ControlStyle::Caption {
            continue;
        }
        let hovered = state.history_hovered == Some(c.hit);
        let rad = match c.style {
            ControlStyle::SegLeft | ControlStyle::SegRight => 8.0,
            _ => c.rect.height() as f32 * 0.5,
        };
        let (fill, border) = match c.style {
            ControlStyle::DangerButton => (
                if hovered {
                    colors::DANGER_GHOST_BG_HOVER
                } else {
                    colors::DANGER_GHOST_BG
                },
                if hovered {
                    colors::DANGER_GHOST_BORDER_HOVER
                } else {
                    colors::DANGER_GHOST_BORDER
                },
            ),
            ControlStyle::SegLeft
            | ControlStyle::SegRight
            | ControlStyle::Chip
            | ControlStyle::ChipClose => {
                if c.active {
                    (
                        lerp_rgb(colors::SURFACE_ELEVATED, colors::ACCENT_INDIGO, 0.22),
                        colors::ACCENT_INDIGO,
                    )
                } else if hovered {
                    (colors::SURFACE_GHOST_HOVER, colors::BORDER_STRONG)
                } else {
                    (colors::SURFACE_CARD, colors::BORDER_SUBTLE)
                }
            }
            ControlStyle::Button => (
                if hovered {
                    colors::SURFACE_GHOST_HOVER
                } else {
                    colors::SURFACE_ELEVATED
                },
                if hovered {
                    colors::BORDER_STRONG
                } else {
                    colors::BORDER_DEFAULT
                },
            ),
            ControlStyle::Caption => unreachable!(),
        };
        paint_rect_rounded(canvas, c.rect, rad, fill, 255);
        stroke_rect_rounded(canvas, c.rect, rad, 1.0, border, 255);
        if c.style == ControlStyle::ChipClose {
            icons::draw_close(
                canvas,
                c.rect.x2.saturating_sub(12) as f32,
                c.rect.center_y() as f32,
                3.2,
                1.2,
                colors::TEXT_PRIMARY,
            );
        }
    }

    // Minimalist scrollbar thumb when timeline content overflows the visible viewport.
    let timeline_view_h = view_h.saturating_sub(layout.header_bottom_y);
    if layout.total_timeline_height > timeline_view_h && timeline_view_h > 40 {
        let track_top = layout.header_bottom_y.saturating_add(8);
        let track_h = timeline_view_h.saturating_sub(16);
        let thumb_h = ((u64::from(track_h) * u64::from(timeline_view_h))
            / u64::from(layout.total_timeline_height))
        .clamp(28, u64::from(track_h));
        let max_scroll = layout.total_timeline_height.saturating_sub(timeline_view_h);
        let thumb_travel = u64::from(track_h).saturating_sub(thumb_h);
        let thumb_offset = if max_scroll > 0 {
            (u64::from(scroll_y.min(max_scroll)) * thumb_travel) / u64::from(max_scroll)
        } else {
            0
        };
        let ty1 = track_top.saturating_add(u32::try_from(thumb_offset).unwrap_or(0));
        let ty2 = ty1.saturating_add(u32::try_from(thumb_h).unwrap_or(28));
        let tx2 = view_w.saturating_sub(4);
        let tx1 = tx2.saturating_sub(5);
        paint_rect_rounded(
            canvas,
            RectPx::new(tx1, ty1, tx2, ty2),
            2.5,
            colors::BORDER_STRONG,
            180,
        );
    }
}

fn paint_sticky_header_texts(
    dc: HDC,
    state: &SharedWindowState,
    layout: &HistoryPageLayout,
    dpi: u32,
) {
    let sc = |v: u32| to_i32(scale_px_for_dpi(v, dpi)).unwrap_or(0);
    let heading_font = if state.title_font.is_null() {
        state.ui_font
    } else {
        state.title_font
    };
    let old_font = if heading_font.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `heading_font` is valid for the window lifetime.
        unsafe { SelectObject(dc, heading_font.cast()) }
    };

    draw_text_rect(
        dc,
        "History",
        sc(layout.title_rect.x1),
        sc(layout.title_rect.y1),
        sc(layout.title_rect.x2),
        sc(layout.title_rect.y2),
        color_from_u32(colors::TEXT_PRIMARY),
        DT_LEFT_ELLIPSIS,
    );

    if !state.small_font.is_null() {
        unsafe { SelectObject(dc, state.small_font.cast()) };
    }
    draw_text_rect(
        dc,
        &layout.count_label,
        sc(layout.count_pill_rect.x1),
        sc(layout.count_pill_rect.y1),
        sc(layout.count_pill_rect.x2),
        sc(layout.count_pill_rect.y2),
        color_from_u32(colors::TEXT_SECONDARY),
        DT_CENTER_VCENTER_NOPREFIX,
    );

    if let Some(status_rect) = layout.status_pill_rect {
        draw_text_rect(
            dc,
            "0 Blink Renderers",
            sc(status_rect.x1),
            sc(status_rect.y1),
            sc(status_rect.x2),
            sc(status_rect.y2),
            color_from_u32(colors::TEXT_MUTED),
            DT_CENTER_VCENTER_NOPREFIX,
        );
    }

    if let Some(clear_rect) = layout.clear_btn {
        let clear_hover = state.history_hovered == Some(HistoryPageHit::ClearHistory);
        draw_text_rect(
            dc,
            "Clear History",
            sc(clear_rect.x1),
            sc(clear_rect.y1),
            sc(clear_rect.x2),
            sc(clear_rect.y2),
            color_from_u32(if clear_hover {
                colors::DANGER_GHOST_TEXT_HOVER
            } else {
                colors::DANGER_GHOST_TEXT
            }),
            DT_CENTER_VCENTER_NOPREFIX,
        );
    }

    for c in &layout.controls {
        let hovered = state.history_hovered == Some(c.hit);
        let col = match c.style {
            ControlStyle::DangerButton => {
                if hovered {
                    colors::DANGER_GHOST_TEXT_HOVER
                } else {
                    colors::DANGER_GHOST_TEXT
                }
            }
            ControlStyle::Caption => colors::TEXT_PRIMARY,
            _ if c.active || hovered => colors::TEXT_PRIMARY,
            _ => colors::TEXT_SECONDARY,
        };
        let x2 = if c.style == ControlStyle::ChipClose {
            c.rect.x2.saturating_sub(18)
        } else {
            c.rect.x2
        };
        let flags = if c.style == ControlStyle::Caption {
            DT_LEFT_ELLIPSIS
        } else {
            DT_CENTER_VCENTER_NOPREFIX
        };
        draw_text_rect(
            dc,
            &c.label,
            sc(c.rect.x1.saturating_add(4)),
            sc(c.rect.y1),
            sc(x2.saturating_sub(4)),
            sc(c.rect.y2),
            color_from_u32(col),
            flags,
        );
    }

    // Headless / test fallback when no native Win32 child EDIT control is attached.
    if state.history_search_hwnd.is_null() {
        if !state.ui_font.is_null() {
            unsafe { SelectObject(dc, state.ui_font.cast()) };
        }
        let (text, color) = if state.history_state.query.is_empty() {
            ("Search history...", color_from_u32(colors::TEXT_MUTED))
        } else {
            (
                state.history_state.query.as_str(),
                color_from_u32(colors::TEXT_PRIMARY),
            )
        };
        draw_text_rect(
            dc,
            text,
            sc(layout.search_edit_rect.x1),
            sc(layout.search_rect.y1),
            sc(layout.search_edit_rect.x2),
            sc(layout.search_rect.y2),
            color,
            DT_LEFT_ELLIPSIS,
        );
    }

    if !old_font.is_null() {
        // SAFETY: Restore previous font on `dc`.
        unsafe { SelectObject(dc, old_font) };
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_overlay_shapes(
    canvas: &mut PixelCanvas<'_>,
    state: &SharedWindowState,
    layout: &HistoryPageLayout,
) {
    if let Some(toast) = &layout.toast {
        paint_toast_shapes(canvas, state, toast);
    }
    if let Some(menu) = &layout.menu {
        paint_menu_shapes(canvas, state, menu);
    }
    if let Some(dlg) = &layout.dialog {
        paint_dialog_shapes(canvas, state, dlg);
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_toast_shapes(
    canvas: &mut PixelCanvas<'_>,
    state: &SharedWindowState,
    toast: &ToastLayout,
) {
    let rad = toast.rect.height() as f32 * 0.5;
    paint_rect_rounded(canvas, toast.rect, rad, colors::SURFACE_ELEVATED, 250);
    stroke_rect_rounded(canvas, toast.rect, rad, 1.0, colors::BORDER_STRONG, 255);
    if state.history_hovered == Some(HistoryPageHit::ToastUndo) {
        paint_rect_rounded(
            canvas,
            toast.undo_rect,
            toast.undo_rect.height() as f32 * 0.5,
            colors::SURFACE_GHOST_HOVER,
            255,
        );
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_menu_shapes(canvas: &mut PixelCanvas<'_>, state: &SharedWindowState, menu: &MenuLayout) {
    paint_rect_rounded(canvas, menu.rect, 11.0, colors::SURFACE_ELEVATED, 255);
    stroke_rect_rounded(canvas, menu.rect, 11.0, 1.0, colors::BORDER_STRONG, 255);
    let key_hover = state.history_state.menu.as_ref().and_then(|m| m.hover);
    for (i, item) in menu.items.iter().enumerate() {
        let hovered = item.enabled
            && (state.history_hovered == Some(HistoryPageHit::MenuItem(i)) || key_hover == Some(i));
        if hovered {
            let fill = if item.item.is_danger() {
                colors::DANGER_GHOST_BG_HOVER
            } else {
                colors::SURFACE_GHOST_HOVER
            };
            paint_rect_rounded(canvas, item.rect, 7.0, fill, 255);
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_dialog_shapes(
    canvas: &mut PixelCanvas<'_>,
    state: &SharedWindowState,
    dlg: &DialogLayout,
) {
    paint_rect_rounded(canvas, dlg.backdrop, 0.0, 0x05_05_08, 175);
    paint_rect_rounded(canvas, dlg.card, CARD_RADIUS_PX, colors::SURFACE_CARD, 255);
    stroke_rect_rounded(
        canvas,
        dlg.card,
        CARD_RADIUS_PX,
        1.0,
        colors::BORDER_STRONG,
        255,
    );

    let selected_range = state.history_state.dialog.map(|d| d.range);
    for &(rect, range, _) in &dlg.options {
        let chosen = selected_range == Some(range);
        let hovered = state.history_hovered == Some(HistoryPageHit::DialogOption(range));
        let fill = if chosen {
            lerp_rgb(colors::SURFACE_ELEVATED, colors::ACCENT_INDIGO, 0.18)
        } else if hovered {
            colors::SURFACE_ROW_HOVER
        } else {
            colors::SURFACE_ELEVATED
        };
        paint_rect_rounded(canvas, rect, 9.0, fill, 255);
        stroke_rect_rounded(
            canvas,
            rect,
            9.0,
            1.0,
            if chosen {
                colors::ACCENT_INDIGO
            } else {
                colors::BORDER_SUBTLE
            },
            255,
        );
        let rcx = rect.x1.saturating_add(18) as f32;
        let rcy = rect.center_y() as f32;
        canvas.stroke_circle(
            rcx,
            rcy,
            6.5,
            1.4,
            if chosen {
                colors::ACCENT_INDIGO
            } else {
                colors::BORDER_STRONG
            },
            255,
        );
        if chosen {
            canvas.fill_circle(rcx, rcy, 3.2, colors::ACCENT_INDIGO, 255);
        }
    }

    let cancel_hover = state.history_hovered == Some(HistoryPageHit::DialogCancel);
    paint_rect_rounded(
        canvas,
        dlg.cancel,
        dlg.cancel.height() as f32 * 0.5,
        if cancel_hover {
            colors::SURFACE_GHOST_HOVER
        } else {
            colors::SURFACE_ELEVATED
        },
        255,
    );
    stroke_rect_rounded(
        canvas,
        dlg.cancel,
        dlg.cancel.height() as f32 * 0.5,
        1.0,
        colors::BORDER_DEFAULT,
        255,
    );

    let can_confirm = dlg.selected_count > 0;
    let confirm_hover = can_confirm && state.history_hovered == Some(HistoryPageHit::DialogConfirm);
    paint_rect_rounded(
        canvas,
        dlg.confirm,
        dlg.confirm.height() as f32 * 0.5,
        if !can_confirm {
            colors::SURFACE_ELEVATED
        } else if confirm_hover {
            colors::DANGER_GHOST_BG_HOVER
        } else {
            colors::DANGER_GHOST_BG
        },
        255,
    );
    stroke_rect_rounded(
        canvas,
        dlg.confirm,
        dlg.confirm.height() as f32 * 0.5,
        1.0,
        if !can_confirm {
            colors::BORDER_SUBTLE
        } else if confirm_hover {
            colors::DANGER_GHOST_BORDER_HOVER
        } else {
            colors::DANGER_GHOST_BORDER
        },
        255,
    );
}

#[allow(clippy::too_many_lines)]
fn paint_overlay_texts(dc: HDC, state: &SharedWindowState, layout: &HistoryPageLayout, dpi: u32) {
    let sc = |v: u32| to_i32(scale_px_for_dpi(v, dpi)).unwrap_or(0);
    let primary = if state.semibold_font.is_null() {
        state.ui_font
    } else {
        state.semibold_font
    };
    let old_font = if primary.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `primary` is owned by the window.
        unsafe { SelectObject(dc, primary.cast()) }
    };

    if let (Some(toast), Some(toast_state)) = (&layout.toast, &state.history_state.toast) {
        if !state.ui_font.is_null() {
            unsafe { SelectObject(dc, state.ui_font.cast()) };
        }
        draw_text_rect(
            dc,
            &toast_state.text,
            sc(toast.text_rect.x1),
            sc(toast.text_rect.y1),
            sc(toast.text_rect.x2),
            sc(toast.text_rect.y2),
            color_from_u32(colors::TEXT_PRIMARY),
            DT_LEFT_ELLIPSIS,
        );
        if !primary.is_null() {
            unsafe { SelectObject(dc, primary.cast()) };
        }
        draw_text_rect(
            dc,
            "Undo",
            sc(toast.undo_rect.x1),
            sc(toast.undo_rect.y1),
            sc(toast.undo_rect.x2),
            sc(toast.undo_rect.y2),
            color_from_u32(colors::ACCENT_INDIGO),
            DT_CENTER_VCENTER_NOPREFIX,
        );
    }

    if let Some(menu) = &layout.menu {
        if !state.ui_font.is_null() {
            unsafe { SelectObject(dc, state.ui_font.cast()) };
        }
        let key_hover = state.history_state.menu.as_ref().and_then(|m| m.hover);
        for (i, item) in menu.items.iter().enumerate() {
            let hovered = item.enabled
                && (state.history_hovered == Some(HistoryPageHit::MenuItem(i))
                    || key_hover == Some(i));
            let col = if !item.enabled {
                colors::ICON_MUTED
            } else if item.item.is_danger() {
                if hovered {
                    colors::DANGER_GHOST_TEXT_HOVER
                } else {
                    colors::DANGER_GHOST_TEXT
                }
            } else {
                colors::TEXT_PRIMARY
            };
            draw_text_rect(
                dc,
                item.item.label(),
                sc(item.rect.x1 + 12),
                sc(item.rect.y1),
                sc(item.rect.x2 - 12),
                sc(item.rect.y2),
                color_from_u32(col),
                DT_LEFT_ELLIPSIS,
            );
        }
    }

    if let Some(dlg) = &layout.dialog {
        if !primary.is_null() {
            unsafe { SelectObject(dc, primary.cast()) };
        }
        draw_text_rect(
            dc,
            "Clear browsing history",
            sc(dlg.title_rect.x1),
            sc(dlg.title_rect.y1),
            sc(dlg.title_rect.x2),
            sc(dlg.title_rect.y1 + 24),
            color_from_u32(colors::TEXT_PRIMARY),
            DT_LEFT_ELLIPSIS,
        );
        if !state.small_font.is_null() {
            unsafe { SelectObject(dc, state.small_font.cast()) };
        }
        let sub = if dlg.selected_count == 1 {
            "1 entry will be removed".to_owned()
        } else {
            format!("{} entries will be removed", dlg.selected_count)
        };
        draw_text_rect(
            dc,
            &sub,
            sc(dlg.title_rect.x1),
            sc(dlg.title_rect.y1 + 25),
            sc(dlg.title_rect.x2),
            sc(dlg.title_rect.y2),
            color_from_u32(colors::TEXT_MUTED),
            DT_LEFT_ELLIPSIS,
        );

        for &(rect, range, count) in &dlg.options {
            if !state.ui_font.is_null() {
                unsafe { SelectObject(dc, state.ui_font.cast()) };
            }
            draw_text_rect(
                dc,
                range.label(),
                sc(rect.x1 + 34),
                sc(rect.y1),
                sc(rect.x2 - 64),
                sc(rect.y2),
                color_from_u32(colors::TEXT_PRIMARY),
                DT_LEFT_ELLIPSIS,
            );
            if !state.small_font.is_null() {
                unsafe { SelectObject(dc, state.small_font.cast()) };
            }
            draw_text_rect(
                dc,
                &count.to_string(),
                sc(rect.x2 - 64),
                sc(rect.y1),
                sc(rect.x2 - 14),
                sc(rect.y2),
                color_from_u32(colors::TEXT_MUTED),
                DT_RIGHT_VCENTER_NOPREFIX,
            );
        }

        if !primary.is_null() {
            unsafe { SelectObject(dc, primary.cast()) };
        }
        draw_text_rect(
            dc,
            "Cancel",
            sc(dlg.cancel.x1),
            sc(dlg.cancel.y1),
            sc(dlg.cancel.x2),
            sc(dlg.cancel.y2),
            color_from_u32(colors::TEXT_SECONDARY),
            DT_CENTER_VCENTER_NOPREFIX,
        );
        let confirm_col = if dlg.selected_count == 0 {
            colors::ICON_MUTED
        } else if state.history_hovered == Some(HistoryPageHit::DialogConfirm) {
            colors::DANGER_GHOST_TEXT_HOVER
        } else {
            colors::DANGER_GHOST_TEXT
        };
        draw_text_rect(
            dc,
            "Clear",
            sc(dlg.confirm.x1),
            sc(dlg.confirm.y1),
            sc(dlg.confirm.x2),
            sc(dlg.confirm.y2),
            color_from_u32(confirm_col),
            DT_CENTER_VCENTER_NOPREFIX,
        );
    }

    if !old_font.is_null() {
        // SAFETY: Restore previous font on `dc`.
        unsafe { SelectObject(dc, old_font) };
    }
}

#[allow(clippy::cast_precision_loss)]
pub(super) fn paint_rect_rounded(
    canvas: &mut PixelCanvas<'_>,
    rect: RectPx,
    radius: f32,
    rgb: u32,
    alpha: u8,
) {
    canvas.fill_rounded_rect(
        rect.x1 as f32,
        rect.y1 as f32,
        rect.x2 as f32,
        rect.y2 as f32,
        radius,
        rgb,
        alpha,
    );
}

#[allow(clippy::cast_precision_loss)]
pub(super) fn stroke_rect_rounded(
    canvas: &mut PixelCanvas<'_>,
    rect: RectPx,
    radius: f32,
    stroke_w: f32,
    rgb: u32,
    alpha: u8,
) {
    canvas.stroke_rounded_rect(
        rect.x1 as f32,
        rect.y1 as f32,
        rect.x2 as f32,
        rect.y2 as f32,
        radius,
        stroke_w,
        rgb,
        alpha,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_text_rect(
    dc: HDC,
    text: &str,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    color: COLORREF,
    flags: u32,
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
        DrawTextW(dc, wide.as_mut_ptr(), len, &raw mut rect, flags);
    }
}
