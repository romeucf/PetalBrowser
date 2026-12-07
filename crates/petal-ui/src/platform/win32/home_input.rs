//! Interactive Win32 input controller for the native New Tab / Home page:
//! pointer clicks, Ctrl/middle-click background tabs, right-click & `⋯` context menus,
//! drag-and-drop Speed Dial reordering, scrim slider dragging, Add/Edit Shortcut modal
//! lifecycle, Customize drawer toggles, toast timer, and full keyboard navigation.

use std::cell::RefCell;
use std::ptr;
use std::time::Instant;

use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT};
use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_DELETE,
    VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, KillTimer, MoveWindow, SW_HIDE, SW_SHOW, SendMessageW, SetTimer, SetWindowTextW,
    ShowWindow, WM_CANCELMODE, WM_CAPTURECHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
};

use super::home_view::{
    ShortcutModalField, TileDragState, active_toast, compute_home_layout, copy_text_to_clipboard,
    is_plain_new_tab, show_toast,
};
use super::main_menu::{self, SpeedDialMenuAction};
use super::{
    ClickAction, SharedWindowState, chrome_logical_px, read_edit_text, scale_px_for_dpi, to_i32,
    to_wide_null, unpack_signed_coord,
};
use crate::UiCommand;
use crate::home_layout::{
    HomeFocusTarget, HomeNavKey, HomeOverlayKind, HomePageHit, QuickAccessKind,
};
use crate::model::{CHROME_STRIP_HEIGHT_PX, CHROME_WITH_BOOKMARKS_HEIGHT_PX};
use crate::ntp_state::{NewTabBackground, normalize_shortcut_url};
use crate::theme::{ChromeGeometry, RectPx};

pub(super) const HOME_TOAST_TIMER: usize = 0x5049;
const VK_OEM_2: u16 = 0x00BF; // `/` key
const EM_SETSEL: u32 = 0x00B1;
const DRAG_THRESHOLD_PX: u32 = 6;

/// Synchronizes the New Tab editors without holding window state across Win32 callbacks.
pub(super) fn sync_home_edits(state_cell: &RefCell<SharedWindowState>) {
    let (edits, dpi) = {
        let state = state_cell.borrow();
        let mut edits = [
            (state.home_search_hwnd, None),
            (state.modal_name_hwnd, None),
            (state.modal_url_hwnd, None),
        ];
        if is_plain_new_tab(&state) && !state.is_fullscreen {
            let top_logical = if state.show_bookmarks_bar {
                CHROME_WITH_BOOKMARKS_HEIGHT_PX
            } else {
                CHROME_STRIP_HEIGHT_PX
            };
            let layout = compute_home_layout(&state, top_logical);
            match state.home_overlay {
                HomeOverlayKind::None if state.ntp_prefs.show_search_bar => {
                    if let Some(rect) = layout.search_edit_rect
                        && rect.y1 >= top_logical.saturating_add(state.home_scroll_y)
                    {
                        edits[0].1 = Some(RectPx::new(
                            rect.x1,
                            rect.y1.saturating_sub(state.home_scroll_y),
                            rect.x2,
                            rect.y2.saturating_sub(state.home_scroll_y),
                        ));
                    }
                }
                HomeOverlayKind::ShortcutModal => {
                    edits[1].1 = Some(layout.modal.name_edit_rect);
                    edits[2].1 = Some(layout.modal.url_edit_rect);
                }
                _ => {}
            }
        }
        (edits, state.chrome_scale_dpi)
    };

    // Moving or hiding a focused EDIT can send parent messages synchronously.
    for (edit, rect) in edits.into_iter().filter(|(edit, _)| !edit.is_null()) {
        if let Some(rect) = rect {
            position_and_show_edit(edit, rect, dpi);
        } else {
            // SAFETY: The editor belongs to the parent window on this UI thread.
            unsafe { ShowWindow(edit, SW_HIDE) };
        }
    }
    sync_home_editor(state_cell);
}

fn position_and_show_edit(edit: HWND, rect: RectPx, dpi: u32) {
    let x1 = scale_px_for_dpi(rect.x1, dpi);
    let y1 = scale_px_for_dpi(rect.y1, dpi);
    let x2 = scale_px_for_dpi(rect.x2, dpi);
    let y2 = scale_px_for_dpi(rect.y2, dpi);
    if let (Ok(x), Ok(y), Ok(w), Ok(h)) = (
        to_i32(x1),
        to_i32(y1),
        to_i32(x2.saturating_sub(x1)),
        to_i32(y2.saturating_sub(y1)),
    ) {
        // SAFETY: The editor belongs to the parent window on this UI thread.
        unsafe {
            MoveWindow(edit, x, y, w.max(40), h.max(18), 1);
            ShowWindow(edit, SW_SHOW);
        }
    }
}

pub(super) fn clear_home_search(state_cell: &RefCell<SharedWindowState>, edit: HWND) {
    if !edit.is_null() {
        state_cell.borrow_mut().home_search_programmatic = true;
        // SAFETY: The child EDIT belongs to this thread, and EN_CHANGE can borrow window state.
        unsafe { SetWindowTextW(edit, [0_u16].as_ptr()) };
        state_cell.borrow_mut().home_search_programmatic = false;
    }
}

/// Arms the one-shot toast expiration timer on `hwnd`.
pub(super) fn arm_toast_timer(hwnd: HWND) {
    // SAFETY: `hwnd` is owned by this UI thread.
    unsafe {
        SetTimer(hwnd, HOME_TOAST_TIMER, 6_200, None);
    }
}

/// Handles `HOME_TOAST_TIMER` ticks, dismissing expired toasts cleanly.
pub(super) fn tick_toast_timer(hwnd: HWND, state: &mut SharedWindowState) -> bool {
    // SAFETY: `hwnd` owns `HOME_TOAST_TIMER`.
    unsafe {
        KillTimer(hwnd, HOME_TOAST_TIMER);
    }
    let now = Instant::now();
    let expired = state
        .home_toast
        .as_ref()
        .is_some_and(|t| now >= t.expires_at);
    if expired {
        let had_undo = state.home_toast.as_ref().is_some_and(|t| t.has_undo);
        state.home_toast = None;
        if had_undo {
            state.undo_removed_shortcut_title = None;
            state.commands.push_back(UiCommand::DismissUndoToast);
        }
        return true;
    }
    false
}

/// Opens the Password Manager-styled Add or Edit Shortcut modal and populates its Win32 `EDIT`s.
pub(super) fn open_shortcut_modal(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    editing_index: Option<usize>,
) {
    let (name_edit, url_edit, init_title, init_url) = {
        let mut st = state_cell.borrow_mut();
        st.home_overlay = HomeOverlayKind::ShortcutModal;
        st.shortcut_modal.editing_index = editing_index;
        st.shortcut_modal.error = None;
        st.shortcut_modal.focused_field = ShortcutModalField::Name;
        st.home_focus = None;
        let (title, url) = editing_index
            .and_then(|i| st.pinned_tiles.get(i))
            .map(|t| (t.title.clone(), t.url.clone()))
            .unwrap_or_default();
        (st.modal_name_hwnd, st.modal_url_hwnd, title, url)
    };
    sync_home_edits(state_cell);
    // SAFETY: Modal child EDIT controls belong to this UI thread; borrow is released.
    unsafe {
        if !name_edit.is_null() {
            SetWindowTextW(name_edit, to_wide_null(&init_title).as_ptr());
        }
        if !url_edit.is_null() {
            SetWindowTextW(url_edit, to_wide_null(&init_url).as_ptr());
        }
        if !name_edit.is_null() {
            SetFocus(name_edit);
            SendMessageW(name_edit, EM_SETSEL, 0, -1);
        }
        InvalidateRect(hwnd, ptr::null(), 0);
    }
}

/// Closes any active New Tab overlay (Shortcut Modal or Customize Drawer) and restores child edits.
pub(super) fn close_overlay(hwnd: HWND, state_cell: &RefCell<SharedWindowState>) {
    {
        let mut st = state_cell.borrow_mut();
        if st.home_overlay == HomeOverlayKind::None {
            return;
        }
        st.home_overlay = HomeOverlayKind::None;
        st.shortcut_modal.error = None;
        st.home_scrim_dragging = false;
        st.home_drawer_scroll_y = 0;
    }
    sync_home_edits(state_cell);
    // SAFETY: Returning focus to parent window after borrow drop.
    unsafe {
        SetFocus(hwnd);
        InvalidateRect(hwnd, ptr::null(), 0);
    }
}

/// Validates and submits the Add/Edit Shortcut modal, keeping it open with inline rose error on failure.
pub(super) fn submit_shortcut_modal(hwnd: HWND, state_cell: &RefCell<SharedWindowState>) {
    let (name_edit, url_edit) = {
        let st = state_cell.borrow();
        if st.home_overlay != HomeOverlayKind::ShortcutModal {
            return;
        }
        (st.modal_name_hwnd, st.modal_url_hwnd)
    };
    let raw_title = read_edit_text(name_edit);
    let raw_url = read_edit_text(url_edit);

    match normalize_shortcut_url(&raw_url) {
        Ok(url) => {
            {
                let mut st = state_cell.borrow_mut();
                let cmd = match st.shortcut_modal.editing_index {
                    Some(index) => UiCommand::EditSpeedDialTile {
                        index,
                        title: raw_title,
                        url,
                    },
                    None => UiCommand::AddSpeedDialTile {
                        title: raw_title,
                        url,
                    },
                };
                st.commands.push_back(cmd);
                st.home_overlay = HomeOverlayKind::None;
                st.shortcut_modal.error = None;
            }
            sync_home_edits(state_cell);
            // SAFETY: Borrow released before SetFocus / InvalidateRect.
            unsafe {
                SetFocus(hwnd);
                InvalidateRect(hwnd, ptr::null(), 0);
            }
        }
        Err(msg) => {
            {
                let mut st = state_cell.borrow_mut();
                st.shortcut_modal.error = Some(msg.to_owned());
                st.shortcut_modal.focused_field = ShortcutModalField::Url;
            }
            unsafe {
                if !url_edit.is_null() {
                    SetFocus(url_edit);
                    SendMessageW(url_edit, EM_SETSEL, 0, -1);
                }
                InvalidateRect(hwnd, ptr::null(), 0);
            }
        }
    }
}

/// Handles a primary left-click on the native New Tab page and returns a deferred [`ClickAction`].
#[allow(clippy::too_many_lines)]
pub(super) fn handle_home_page_click(
    hwnd: HWND,
    state: &mut SharedWindowState,
    x: u32,
    y: u32,
    chrome_top: u32,
    ctrl: bool,
) -> ClickAction {
    let layout = compute_home_layout(state, chrome_top);
    let Some(hit) = layout.hit_test_scrolled(
        x,
        y,
        chrome_top,
        state.home_scroll_y,
        state.home_drawer_scroll_y,
        state.home_overlay,
    ) else {
        state.home_focus = None;
        return ClickAction::BlurToParent;
    };

    match hit {
        HomePageHit::SearchBox => {
            state.home_focus = None;
            if state.home_search_hwnd.is_null() {
                ClickAction::None
            } else {
                ClickAction::FocusEdit(state.home_search_hwnd)
            }
        }
        HomePageHit::SubmitSearch => ClickAction::SubmitHomeSearch(state.home_search_hwnd),
        HomePageHit::ClearSearch => {
            state.native_home_search.clear();
            state.commands.push_back(UiCommand::HomeSearchInputChanged {
                query: String::new(),
            });
            ClickAction::ClearHomeSearch(state.home_search_hwnd)
        }
        HomePageHit::PinnedTile(idx) => {
            if let Some(tile) = state.pinned_tiles.get(idx) {
                let url = tile.url.clone();
                if ctrl {
                    state.commands.push_back(UiCommand::OpenUrlInNewTab {
                        url,
                        background: true,
                    });
                } else {
                    state.commands.push_back(UiCommand::Navigate(url));
                }
            }
            ClickAction::None
        }
        HomePageHit::PinnedTileMenu(idx) => {
            if let Some(slot) = layout.pinned_tiles.get(idx) {
                let anchor_x = slot.menu_btn_rect.x2;
                let anchor_y = slot.menu_btn_rect.y2.saturating_sub(state.home_scroll_y);
                ClickAction::SpeedDialMenu(idx, anchor_x, anchor_y)
            } else {
                ClickAction::None
            }
        }
        HomePageHit::AddShortcutTile => ClickAction::OpenShortcutModal(None),
        HomePageHit::MostVisitedTile(idx) => {
            if let Some(site) = state.most_visited.get(idx) {
                let url = site.url.clone();
                if ctrl {
                    state.commands.push_back(UiCommand::OpenUrlInNewTab {
                        url,
                        background: true,
                    });
                } else {
                    state.commands.push_back(UiCommand::Navigate(url));
                }
            }
            ClickAction::None
        }
        HomePageHit::PinMostVisited(idx) => {
            if let Some(site) = state.most_visited.get(idx) {
                state.commands.push_back(UiCommand::PinMostVisitedSite {
                    title: site.title.clone(),
                    url: site.url.clone(),
                });
            }
            ClickAction::None
        }
        HomePageHit::DismissMostVisited(idx) => {
            if let Some(site) = state.most_visited.get(idx) {
                state
                    .commands
                    .push_back(UiCommand::DismissMostVisitedSite(site.host.clone()));
            }
            ClickAction::None
        }
        HomePageHit::QuickAccess(kind) => {
            let cmd = match kind {
                QuickAccessKind::History => UiCommand::OpenHistory,
                QuickAccessKind::Downloads => UiCommand::OpenDownloads,
                QuickAccessKind::Passwords => UiCommand::OpenImportPasswords,
                QuickAccessKind::Bookmarks => UiCommand::OpenBookmarks,
            };
            state.commands.push_back(cmd);
            ClickAction::None
        }
        HomePageHit::CustomizeButton => {
            state.home_overlay = if state.home_overlay == HomeOverlayKind::CustomizeDrawer {
                HomeOverlayKind::None
            } else {
                HomeOverlayKind::CustomizeDrawer
            };
            ClickAction::SyncHomeEdits
        }
        HomePageHit::ToastUndo => {
            state.home_toast = None;
            state.undo_removed_shortcut_title = None;
            state.commands.push_back(UiCommand::UndoRemoveSpeedDialTile);
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            ClickAction::None
        }
        HomePageHit::ToastDismiss => {
            state.home_toast = None;
            state.undo_removed_shortcut_title = None;
            state.commands.push_back(UiCommand::DismissUndoToast);
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            ClickAction::None
        }
        HomePageHit::ModalBackdrop | HomePageHit::ModalClose | HomePageHit::ModalCancel => {
            ClickAction::CloseHomeOverlay
        }
        HomePageHit::ModalBody | HomePageHit::DrawerBody => ClickAction::None,
        HomePageHit::ModalNameField => {
            state.shortcut_modal.focused_field = ShortcutModalField::Name;
            ClickAction::FocusEdit(state.modal_name_hwnd)
        }
        HomePageHit::ModalUrlField => {
            state.shortcut_modal.focused_field = ShortcutModalField::Url;
            ClickAction::FocusEdit(state.modal_url_hwnd)
        }
        HomePageHit::ModalSave => ClickAction::SubmitShortcutModal,
        HomePageHit::DrawerBackdrop | HomePageHit::DrawerClose => ClickAction::CloseHomeOverlay,
        HomePageHit::DrawerReset => {
            state.ntp_prefs = crate::NewTabPrefs::default();
            state.wallpaper_missing = false;
            state.home_drawer_scroll_y = 0;
            show_toast(state, "Home settings reset", false);
            arm_toast_timer(hwnd);
            push_prefs(state)
        }
        HomePageHit::EditClock => ClickAction::EditHomeClock,
        HomePageHit::EditBackground => ClickAction::EditHomeBackground,
        HomePageHit::ToggleClockGreeting => {
            state.ntp_prefs.show_clock_greeting = !state.ntp_prefs.show_clock_greeting;
            push_prefs(state)
        }
        HomePageHit::ToggleSearchBar => {
            state.ntp_prefs.show_search_bar = !state.ntp_prefs.show_search_bar;
            push_prefs(state)
        }
        HomePageHit::TogglePinnedShortcuts => {
            state.ntp_prefs.show_pinned_shortcuts = !state.ntp_prefs.show_pinned_shortcuts;
            push_prefs(state)
        }
        HomePageHit::ToggleMostVisited => {
            state.ntp_prefs.show_most_visited = !state.ntp_prefs.show_most_visited;
            push_prefs(state)
        }
        HomePageHit::ToggleQuickAccess => {
            state.ntp_prefs.show_quick_access = !state.ntp_prefs.show_quick_access;
            push_prefs(state)
        }
        HomePageHit::BgDefaultDark | HomePageHit::BgCustomImageClear => {
            state.ntp_prefs.background = NewTabBackground::DefaultDark;
            state.wallpaper_missing = false;
            push_prefs(state)
        }
        HomePageHit::BgAmbient(preset) => {
            state.ntp_prefs.background = NewTabBackground::Ambient(preset);
            state.wallpaper_missing = false;
            push_prefs(state)
        }
        HomePageHit::BgCustomImagePick => {
            state.commands.push_back(UiCommand::PickNewTabWallpaper);
            ClickAction::None
        }
        HomePageHit::ScrimSlider(pct) => {
            state.ntp_prefs.scrim_opacity_pct = pct;
            push_prefs(state)
        }
    }
}

fn push_prefs(state: &mut SharedWindowState) -> ClickAction {
    let prefs = state.ntp_prefs.clone();
    state
        .commands
        .push_back(UiCommand::UpdateNewTabPrefs(prefs));
    ClickAction::SyncHomeEdits
}

pub(super) fn edit_clock(hwnd: HWND, state_cell: &RefCell<SharedWindowState>) {
    let (clock, visible, dpi) = {
        let state = state_cell.borrow();
        if !state.home_editor_hwnd.is_null() {
            return;
        }
        (
            state.ntp_prefs.clock.as_ref().clone(),
            state.ntp_prefs.show_clock_greeting,
            state.chrome_scale_dpi,
        )
    };
    let editor = super::home_editor::create_clock_editor(hwnd, clock, visible, dpi);
    show_home_editor(hwnd, state_cell, editor);
}

pub(super) fn edit_background(hwnd: HWND, state_cell: &RefCell<SharedWindowState>) {
    let (prefs, wallpaper, dpi) = {
        let state = state_cell.borrow();
        if !state.home_editor_hwnd.is_null() {
            return;
        }
        (
            state.ntp_prefs.clone(),
            state.wallpaper.clone(),
            state.chrome_scale_dpi,
        )
    };
    let editor = super::home_editor::create_background_editor(hwnd, &prefs, wallpaper, dpi);
    show_home_editor(hwnd, state_cell, editor);
}

fn show_home_editor(hwnd: HWND, state_cell: &RefCell<SharedWindowState>, editor: HWND) {
    if editor.is_null() {
        return;
    }
    {
        let mut state = state_cell.borrow_mut();
        state.home_editor_hwnd = editor;
        state.home_editor_bounds = [0; 3];
        super::home_clock::sync_timer(hwnd, &mut state);
    }
    sync_home_edits(state_cell);
    super::home_editor::show_editor(editor);
}

fn sync_home_editor(state_cell: &RefCell<SharedWindowState>) {
    let (editor, bounds) = {
        let mut state = state_cell.borrow_mut();
        if state.home_editor_hwnd.is_null() {
            return;
        }
        if !is_plain_new_tab(&state)
            || state.is_fullscreen
            || state.home_overlay != HomeOverlayKind::CustomizeDrawer
        {
            (
                std::mem::replace(&mut state.home_editor_hwnd, ptr::null_mut()),
                None,
            )
        } else {
            let bounds = [
                state.chrome_height(),
                state.client_width_px,
                state.client_height_px,
            ];
            if state.home_editor_bounds == bounds {
                return;
            }
            state.home_editor_bounds = bounds;
            (state.home_editor_hwnd, Some(bounds))
        }
    };
    // SAFETY: The form is a child of the Home window and owned by this thread.
    unsafe {
        if let Some([top, width, height]) = bounds {
            MoveWindow(
                editor,
                0,
                to_i32(top).unwrap_or(0),
                to_i32(width).unwrap_or(0),
                to_i32(height.saturating_sub(top)).unwrap_or(0),
                1,
            );
        } else {
            let owner = windows_sys::Win32::UI::WindowsAndMessaging::GetParent(editor);
            DestroyWindow(editor);
            super::home_clock::sync_timer(owner, &mut state_cell.borrow_mut());
        }
    }
}

pub(super) fn home_editor_result(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    editor: HWND,
    save: bool,
) {
    {
        let mut state = state_cell.borrow_mut();
        if editor.is_null() || state.home_editor_hwnd != editor {
            return;
        }
        if save && let Some(result) = super::home_editor::editor_result(editor) {
            match result {
                super::home_editor::EditorResult::Clock(clock, visible) => {
                    state.ntp_prefs.clock = clock;
                    state.ntp_prefs.show_clock_greeting = visible;
                }
                super::home_editor::EditorResult::Background(background, gradient) => {
                    if !matches!(background, NewTabBackground::CustomImage { .. }) {
                        state.wallpaper_missing = false;
                    }
                    state.ntp_prefs.background = background;
                    state.ntp_prefs.custom_gradient = gradient;
                }
            }
            state.home_overlay = HomeOverlayKind::None;
            state.home_drawer_scroll_y = 0;
            let _ = push_prefs(&mut state);
        }
        state.home_editor_hwnd = ptr::null_mut();
        super::home_clock::sync_timer(hwnd, &mut state);
    }
    // SAFETY: The form posted this result after its event handler returned.
    unsafe { DestroyWindow(editor) };
    sync_home_edits(state_cell);
    unsafe {
        SetFocus(hwnd);
        InvalidateRect(hwnd, ptr::null(), 0);
    }
}

/// Handles drag-and-drop Speed Dial tile reordering and Customize scrim slider dragging.
/// Returns `true` when the message was consumed.
#[allow(clippy::too_many_lines)]
pub(super) fn handle_home_drag_message(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    msg: u32,
    lparam: LPARAM,
) -> bool {
    if !matches!(
        msg,
        WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP | WM_CAPTURECHANGED | WM_CANCELMODE
    ) {
        return false;
    }
    let mut state = state_cell.borrow_mut();
    if !is_plain_new_tab(&state) || state.is_fullscreen {
        state.home_tile_drag = None;
        state.home_scrim_dragging = false;
        return false;
    }
    let dpi = state.chrome_scale_dpi;
    let chrome_top =
        ChromeGeometry::compute(state.chrome_width(), state.show_bookmarks_bar).total_height_px;
    let px = u32::try_from(unpack_signed_coord(lparam).max(0)).unwrap_or(0);
    let py = u32::try_from(unpack_signed_coord(lparam >> 16).max(0)).unwrap_or(0);
    let lx = chrome_logical_px(px, dpi);
    let ly = chrome_logical_px(py, dpi);

    match msg {
        WM_LBUTTONDOWN => {
            let layout = compute_home_layout(&state, chrome_top);
            let hit = layout.hit_test_scrolled(
                lx,
                ly,
                chrome_top,
                state.home_scroll_y,
                state.home_drawer_scroll_y,
                state.home_overlay,
            );
            if let Some(HomePageHit::ScrimSlider(pct)) = hit {
                state.home_scrim_dragging = true;
                state.ntp_prefs.scrim_opacity_pct = pct;
                drop(state);
                unsafe {
                    SetCapture(hwnd);
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
                return true;
            }
            if state.home_overlay == HomeOverlayKind::None
                && let Some(HomePageHit::PinnedTile(idx)) = hit
                && state.pinned_tiles.len() > 1
            {
                state.home_tile_drag = Some(TileDragState {
                    source_index: idx,
                    start_x: lx,
                    start_y: ly,
                    current_x: lx,
                    current_y: ly,
                    active: false,
                    target_index: idx,
                });
                drop(state);
                unsafe { SetCapture(hwnd) };
                return false;
            }
            false
        }
        WM_MOUSEMOVE => {
            if state.home_scrim_dragging {
                let layout = compute_home_layout(&state, chrome_top);
                if let Some(track) = layout.drawer.scrim_track_rect {
                    let pct = crate::home_layout::scrim_pct_for_x(track, lx);
                    if pct != state.ntp_prefs.scrim_opacity_pct {
                        state.ntp_prefs.scrim_opacity_pct = pct;
                        drop(state);
                        unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
                    }
                }
                return true;
            }
            if let Some(mut drag) = state.home_tile_drag {
                drag.current_x = lx;
                drag.current_y = ly;
                if !drag.active
                    && (lx.abs_diff(drag.start_x) >= DRAG_THRESHOLD_PX
                        || ly.abs_diff(drag.start_y) >= DRAG_THRESHOLD_PX)
                {
                    drag.active = true;
                }
                if drag.active {
                    let layout = compute_home_layout(&state, chrome_top);
                    if let Some(dst) =
                        layout.drop_index_for_point(lx, ly.saturating_add(state.home_scroll_y))
                    {
                        drag.target_index = dst;
                    }
                    state.home_tile_drag = Some(drag);
                    drop(state);
                    unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
                    return true;
                }
                state.home_tile_drag = Some(drag);
            }
            false
        }
        WM_LBUTTONUP => {
            if state.home_scrim_dragging {
                state.home_scrim_dragging = false;
                let prefs = state.ntp_prefs.clone();
                state
                    .commands
                    .push_back(UiCommand::UpdateNewTabPrefs(prefs));
                drop(state);
                unsafe {
                    if GetCapture() == hwnd {
                        ReleaseCapture();
                    }
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
                return true;
            }
            if let Some(drag) = state.home_tile_drag.take() {
                let was_dragging = drag.active;
                if was_dragging && drag.source_index != drag.target_index {
                    state.commands.push_back(UiCommand::MoveSpeedDialTile {
                        from: drag.source_index,
                        to: drag.target_index,
                    });
                }
                drop(state);
                unsafe {
                    if GetCapture() == hwnd {
                        ReleaseCapture();
                    }
                    if was_dragging {
                        InvalidateRect(hwnd, ptr::null(), 0);
                    }
                }
                return was_dragging;
            }
            false
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            let was_scrim = state.home_scrim_dragging;
            let had = state.home_tile_drag.take().is_some() || was_scrim;
            state.home_scrim_dragging = false;
            if was_scrim {
                let prefs = state.ntp_prefs.clone();
                state
                    .commands
                    .push_back(UiCommand::UpdateNewTabPrefs(prefs));
            }
            if had {
                drop(state);
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
            false
        }
        _ => false,
    }
}

/// Opens a hovered Speed Dial or Most Visited tile in a new background tab on middle-click.
pub(super) fn handle_home_middle_click(
    state: &mut SharedWindowState,
    x: u32,
    y: u32,
    chrome_top: u32,
) -> bool {
    if state.home_overlay != HomeOverlayKind::None {
        return false;
    }
    let layout = compute_home_layout(state, chrome_top);
    match layout.hit_test(x, y, chrome_top, state.home_scroll_y, HomeOverlayKind::None) {
        Some(HomePageHit::PinnedTile(idx) | HomePageHit::PinnedTileMenu(idx)) => {
            if let Some(tile) = state.pinned_tiles.get(idx) {
                state.commands.push_back(UiCommand::OpenUrlInNewTab {
                    url: tile.url.clone(),
                    background: true,
                });
                return true;
            }
            false
        }
        Some(HomePageHit::MostVisitedTile(idx)) => {
            if let Some(site) = state.most_visited.get(idx) {
                state.commands.push_back(UiCommand::OpenUrlInNewTab {
                    url: site.url.clone(),
                    background: true,
                });
                return true;
            }
            false
        }
        _ => false,
    }
}

/// Opens the Speed Dial context menu at the cursor on right-click over any pinned tile.
pub(super) fn handle_home_right_click(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    x: u32,
    y: u32,
    chrome_top: u32,
) -> bool {
    let target = {
        let state = state_cell.borrow();
        if state.home_overlay != HomeOverlayKind::None {
            return false;
        }
        let layout = compute_home_layout(&state, chrome_top);
        match layout.hit_test(x, y, chrome_top, state.home_scroll_y, HomeOverlayKind::None) {
            Some(HomePageHit::PinnedTile(idx) | HomePageHit::PinnedTileMenu(idx)) => Some(idx),
            _ => None,
        }
    };
    let Some(idx) = target else {
        return false;
    };
    show_speed_dial_menu(hwnd, state_cell, idx, x, y);
    true
}

/// Displays the dark owner-drawn Speed Dial context menu and dispatches the chosen action.
pub(super) fn show_speed_dial_menu(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    index: usize,
    logical_x: u32,
    logical_y: u32,
) {
    let (dpi, url, can_left, can_right) = {
        let st = state_cell.borrow();
        let Some(tile) = st.pinned_tiles.get(index) else {
            return;
        };
        (
            st.chrome_scale_dpi,
            tile.url.clone(),
            index > 0,
            index + 1 < st.pinned_tiles.len(),
        )
    };
    let mut pt = POINT {
        x: to_i32(scale_px_for_dpi(logical_x, dpi)).unwrap_or(0),
        y: to_i32(scale_px_for_dpi(logical_y, dpi)).unwrap_or(0),
    };
    // SAFETY: `hwnd` is live on this UI thread.
    unsafe { ClientToScreen(hwnd, &raw mut pt) };
    let Some(action) = main_menu::track_speed_dial_menu(hwnd, pt, index, &url, can_left, can_right)
    else {
        return;
    };
    execute_speed_dial_menu_action(hwnd, state_cell, action);
}

fn execute_speed_dial_menu_action(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    action: SpeedDialMenuAction,
) {
    match action {
        SpeedDialMenuAction::OpenInNewTab(url) => {
            state_cell
                .borrow_mut()
                .commands
                .push_back(UiCommand::OpenUrlInNewTab {
                    url,
                    background: false,
                });
        }
        SpeedDialMenuAction::OpenInNewWindow(urls) => {
            state_cell
                .borrow_mut()
                .commands
                .push_back(UiCommand::NewWindowWithUrls(urls));
        }
        SpeedDialMenuAction::OpenInPrivateTab(url) => {
            state_cell
                .borrow_mut()
                .commands
                .push_back(UiCommand::OpenUrlInPrivateTab(url));
        }
        SpeedDialMenuAction::EditShortcut(idx) => {
            open_shortcut_modal(hwnd, state_cell, Some(idx));
        }
        SpeedDialMenuAction::MoveLeft(idx) => {
            if idx > 0 {
                state_cell
                    .borrow_mut()
                    .commands
                    .push_back(UiCommand::MoveSpeedDialTile {
                        from: idx,
                        to: idx - 1,
                    });
            }
        }
        SpeedDialMenuAction::MoveRight(idx) => {
            let mut st = state_cell.borrow_mut();
            if idx + 1 < st.pinned_tiles.len() {
                st.commands.push_back(UiCommand::MoveSpeedDialTile {
                    from: idx,
                    to: idx + 1,
                });
            }
        }
        SpeedDialMenuAction::CopyUrl(url) => {
            let copied = copy_text_to_clipboard(hwnd, &url);
            if copied {
                show_toast(&mut state_cell.borrow_mut(), "URL copied", false);
                arm_toast_timer(hwnd);
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
        }
        SpeedDialMenuAction::RemoveShortcut(idx) => {
            {
                let mut st = state_cell.borrow_mut();
                st.commands.push_back(UiCommand::RemoveSpeedDialTile(idx));
                show_toast(&mut st, "Shortcut removed", true);
            }
            arm_toast_timer(hwnd);
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
        }
    }
}

/// Handles keyboard shortcuts and tile navigation on the native New Tab page.
/// Returns `true` when the keystroke was consumed.
#[allow(clippy::too_many_lines)]
pub(super) fn handle_home_keydown(
    hwnd: HWND,
    state_cell: &RefCell<SharedWindowState>,
    vk: u16,
    ctrl: bool,
    shift: bool,
    alt: bool,
) -> bool {
    let plain = {
        let st = state_cell.borrow();
        is_plain_new_tab(&st) && !st.is_fullscreen
    };
    if !plain {
        return false;
    }

    // Escape closes open overlays first, or clears keyboard tile focus.
    if vk == VK_ESCAPE {
        let overlay = state_cell.borrow().home_overlay;
        if overlay != HomeOverlayKind::None {
            close_overlay(hwnd, state_cell);
            return true;
        }
        if state_cell.borrow_mut().home_focus.take().is_some() {
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            return true;
        }
        return false;
    }

    // Do not intercept keys for background canvas while modal/drawer is open.
    if state_cell.borrow().home_overlay != HomeOverlayKind::None {
        return false;
    }

    // `/` immediately focuses the New Tab Hero Search Bar when not typing in an input.
    if vk == VK_OEM_2 && !ctrl && !shift && !alt {
        let search_hwnd = {
            let st = state_cell.borrow();
            if st.ntp_prefs.show_search_bar {
                st.home_search_hwnd
            } else {
                ptr::null_mut()
            }
        };
        if !search_hwnd.is_null() {
            unsafe {
                SetFocus(search_hwnd);
                SendMessageW(search_hwnd, EM_SETSEL, 0, -1);
            }
            return true;
        }
    }

    // `Ctrl+Z` triggers Undo while the removal Undo toast is active.
    if ctrl && !shift && !alt && vk == u16::from(b'Z') {
        let can_undo = {
            let st = state_cell.borrow();
            active_toast(&st, Instant::now()).is_some_and(|(_, has_undo)| has_undo)
        };
        if can_undo {
            let mut st = state_cell.borrow_mut();
            st.home_toast = None;
            st.undo_removed_shortcut_title = None;
            st.commands.push_back(UiCommand::UndoRemoveSpeedDialTile);
            drop(st);
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            return true;
        }
    }

    // Arrow keys, Tab/Shift+Tab, Enter/Space, Delete on the New Tab surface.
    let focused_is_parent = unsafe { GetFocus() == hwnd };
    let nav_key = match vk {
        VK_LEFT if !ctrl && !alt => Some(HomeNavKey::Left),
        VK_RIGHT if !ctrl && !alt => Some(HomeNavKey::Right),
        VK_UP if !ctrl && !alt => Some(HomeNavKey::Up),
        VK_DOWN if !ctrl && !alt => Some(HomeNavKey::Down),
        VK_TAB if !ctrl && !alt && focused_is_parent => Some(if shift {
            HomeNavKey::TabPrev
        } else {
            HomeNavKey::TabNext
        }),
        _ => None,
    };

    if let Some(key) = nav_key {
        let next = {
            let mut st = state_cell.borrow_mut();
            let chrome_top =
                ChromeGeometry::compute(st.chrome_width(), st.show_bookmarks_bar).total_height_px;
            let layout = compute_home_layout(&st, chrome_top);
            let next = layout.move_focus(st.home_focus, key);
            st.home_focus = next;
            next
        };
        if next == Some(HomeFocusTarget::SearchBox) {
            let search_hwnd = state_cell.borrow().home_search_hwnd;
            if !search_hwnd.is_null() {
                state_cell.borrow_mut().home_focus = None;
                unsafe {
                    SetFocus(search_hwnd);
                    SendMessageW(search_hwnd, EM_SETSEL, 0, -1);
                }
                return true;
            }
        }
        if next.is_some() {
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            return true;
        }
        return false;
    }

    // Activate focused Speed Dial tile / button via Enter or Space.
    let current_focus = state_cell.borrow().home_focus;
    if (vk == VK_RETURN || vk == VK_SPACE)
        && !alt
        && let Some(target) = current_focus
    {
        let open_bg = ctrl || unsafe { GetKeyState(i32::from(VK_CONTROL)) < 0 };
        match target {
            HomeFocusTarget::SearchBox => {
                let search_hwnd = state_cell.borrow().home_search_hwnd;
                if !search_hwnd.is_null() {
                    unsafe { SetFocus(search_hwnd) };
                }
            }
            HomeFocusTarget::PinnedTile(idx) => {
                let mut st = state_cell.borrow_mut();
                if let Some(tile) = st.pinned_tiles.get(idx) {
                    let url = tile.url.clone();
                    st.commands.push_back(if open_bg {
                        UiCommand::OpenUrlInNewTab {
                            url,
                            background: true,
                        }
                    } else {
                        UiCommand::Navigate(url)
                    });
                }
            }
            HomeFocusTarget::AddShortcutTile => {
                open_shortcut_modal(hwnd, state_cell, None);
            }
            HomeFocusTarget::MostVisitedTile(idx) => {
                let mut st = state_cell.borrow_mut();
                if let Some(site) = st.most_visited.get(idx) {
                    let url = site.url.clone();
                    st.commands.push_back(if open_bg {
                        UiCommand::OpenUrlInNewTab {
                            url,
                            background: true,
                        }
                    } else {
                        UiCommand::Navigate(url)
                    });
                }
            }
            HomeFocusTarget::QuickAccess(kind) => {
                let cmd = match kind {
                    QuickAccessKind::History => UiCommand::OpenHistory,
                    QuickAccessKind::Downloads => UiCommand::OpenDownloads,
                    QuickAccessKind::Passwords => UiCommand::OpenImportPasswords,
                    QuickAccessKind::Bookmarks => UiCommand::OpenBookmarks,
                };
                state_cell.borrow_mut().commands.push_back(cmd);
            }
            HomeFocusTarget::CustomizeButton => {
                state_cell.borrow_mut().home_overlay = HomeOverlayKind::CustomizeDrawer;
                sync_home_edits(state_cell);
                unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            }
        }
        return true;
    }

    // Delete removes the currently focused Speed Dial tile with Undo toast.
    if vk == VK_DELETE
        && !ctrl
        && !shift
        && !alt
        && let Some(HomeFocusTarget::PinnedTile(idx)) = current_focus
    {
        {
            let mut st = state_cell.borrow_mut();
            if idx < st.pinned_tiles.len() {
                st.commands.push_back(UiCommand::RemoveSpeedDialTile(idx));
                show_toast(&mut st, "Shortcut removed", true);
                if st.pinned_tiles.len() <= 1 {
                    st.home_focus = None;
                } else if idx + 1 >= st.pinned_tiles.len() {
                    st.home_focus = Some(HomeFocusTarget::PinnedTile(idx.saturating_sub(1)));
                }
            }
        }
        arm_toast_timer(hwnd);
        unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
        return true;
    }

    false
}
