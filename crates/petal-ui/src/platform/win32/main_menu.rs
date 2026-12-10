//! Petal's owner-drawn main menu. Win32 handles navigation, dismissal, and placement.

use super::{
    DT_SINGLELINE_VCENTER, SharedWindowState, color_from_u32, scale_px_for_dpi, to_wide_null,
};
use crate::model::UiCommand;
use crate::theme::colors;
use petal_core::TabId;
use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::ptr;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateRoundRectRgn, CreateSolidBrush, DC_BRUSH, DT_END_ELLIPSIS, DT_NOPREFIX, DT_RIGHT,
    DeleteObject, DrawTextW, FillRect, GetStockObject, HDC, NULL_PEN, RestoreDC, RoundRect, SaveDC,
    SelectObject, SetBkMode, SetDCBrushColor, SetTextColor, SetWindowRgn, TRANSPARENT,
};
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::Controls::{
    DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_CHECKED, ODS_DISABLED, ODS_FOCUS, ODS_GRAYED,
    ODS_SELECTED, ODT_MENU,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GetWindowRect, HMENU, InsertMenuItemW, MENUINFO, MENUITEMINFOW,
    MFS_CHECKED, MFS_DISABLED, MFT_OWNERDRAW, MFT_SEPARATOR, MIIM_DATA, MIIM_FTYPE, MIIM_ID,
    MIIM_STATE, MIIM_STRING, MIM_BACKGROUND, MSGF_MENU, SPI_GETHIGHCONTRAST, SetMenuInfo,
    SystemParametersInfoW, TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_TOPALIGN, TrackPopupMenu,
    WM_DRAWITEM, WM_ENTERIDLE, WM_MEASUREITEM,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetMenuItemCount, GetMenuItemID, GetMenuItemRect, IDC_ARROW, LoadCursorW,
    SetCursor, WM_MOUSEMOVE, WM_NCDESTROY, WM_SETCURSOR, WindowFromPoint,
};

enum MenuRow {
    Item(&'static str, UiCommand),
    Divider,
    Padding,
}

#[derive(Clone)]
enum ActiveRow {
    Item {
        title: String,
        shortcut: &'static str,
        command: UiCommand,
        checked: bool,
        enabled: bool,
    },
    Divider,
    Padding,
}

const ITEMS: &[MenuRow] = &[
    MenuRow::Padding,
    MenuRow::Item("New Tab\tCtrl+T", UiCommand::NewTab),
    MenuRow::Item("New Window\tCtrl+N", UiCommand::NewWindow),
    MenuRow::Item("New Private Tab\tCtrl+Shift+N", UiCommand::NewPrivateTab),
    MenuRow::Item("Merge Windows\tCtrl+Shift+M", UiCommand::MergeWindows),
    MenuRow::Divider,
    MenuRow::Item("Show Bookmarks Bar", UiCommand::ToggleBookmarksBar),
    MenuRow::Item("Bookmarks\tCtrl+Shift+O", UiCommand::OpenBookmarks),
    MenuRow::Item("History\tCtrl+H", UiCommand::OpenHistory),
    MenuRow::Item("Downloads\tCtrl+J", UiCommand::OpenDownloads),
    MenuRow::Item("Print...\tCtrl+P", UiCommand::Print),
    MenuRow::Item("Save as PDF...", UiCommand::ExportPdf),
    MenuRow::Item(
        "Import Passwords & Logins...",
        UiCommand::OpenImportPasswords,
    ),
    MenuRow::Item("Petal Shields (Always On)", UiCommand::ToggleShields),
    MenuRow::Divider,
    MenuRow::Item("Find in Page\tCtrl+F", UiCommand::OpenFindInPage),
    MenuRow::Item("Zoom In\tCtrl++", UiCommand::ZoomDelta(0.1)),
    MenuRow::Item("Zoom Out\tCtrl+-", UiCommand::ZoomDelta(-0.1)),
    MenuRow::Item("Reset Zoom\tCtrl+0", UiCommand::ZoomReset),
    MenuRow::Item("Full Screen\tF11", UiCommand::ToggleFullscreen),
    MenuRow::Divider,
    MenuRow::Item("Task Manager\tShift+Esc", UiCommand::OpenTaskManager),
    MenuRow::Item("Developer Tools\tF12", UiCommand::ToggleDevTools),
    MenuRow::Item("Set as Default Browser", UiCommand::SetDefaultBrowser),
    MenuRow::Divider,
    MenuRow::Item("Exit", UiCommand::CloseWindow),
    MenuRow::Padding,
];

const MENU_WIDTH: u32 = 316;
const ROW_HEIGHT: u32 = 32;
const SEPARATOR_HEIGHT: u32 = 9;
const EDGE_PADDING_HEIGHT: u32 = 6;
const MENU_CORNER_DIAMETER: u32 = 32;
const PILL_INSET_X: u32 = 8;
const PILL_INSET_Y: u32 = 2;
const PILL_CORNER_DIAMETER: u32 = 18;
const CONTENT_INSET_LEFT: u32 = 40;
const CONTENT_INSET_RIGHT: u32 = 20;

thread_local! {
    static PENDING_POPUP: Cell<Option<(HWND, HMENU, bool)>> = const { Cell::new(None) };
    static POINTER_POPUP: Cell<HWND> = const { Cell::new(ptr::null_mut()) };
    static ACTIVE_ROWS: RefCell<Vec<ActiveRow>> = const { RefCell::new(Vec::new()) };
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy)]
pub(super) struct MenuState {
    pub bookmarks: bool,
    pub shields: bool,
    pub fullscreen: bool,
    pub is_default_browser: bool,
    pub can_merge_windows: bool,
}

pub(super) fn track(hwnd: HWND, anchor: POINT, state: MenuState) -> Option<UiCommand> {
    let rows: Vec<ActiveRow> = ITEMS
        .iter()
        .map(|row| match row {
            MenuRow::Item(label, command) => {
                let checked = match command {
                    UiCommand::ToggleBookmarksBar => state.bookmarks,
                    UiCommand::ToggleShields => state.shields,
                    UiCommand::ToggleFullscreen => state.fullscreen,
                    UiCommand::SetDefaultBrowser => state.is_default_browser,
                    _ => false,
                };
                let enabled = match command {
                    UiCommand::MergeWindows => state.can_merge_windows,
                    _ => true,
                };
                let (title, shortcut) = label.split_once('\t').unwrap_or((*label, ""));
                ActiveRow::Item {
                    title: title.to_owned(),
                    shortcut,
                    command: command.clone(),
                    checked,
                    enabled,
                }
            }
            MenuRow::Divider => ActiveRow::Divider,
            MenuRow::Padding => ActiveRow::Padding,
        })
        .collect();
    track_rows(hwnd, anchor, rows)
}

pub(super) fn track_merge_picker(
    hwnd: HWND,
    anchor: POINT,
    other_windows: &[String],
) -> Option<UiCommand> {
    if other_windows.is_empty() {
        return None;
    }
    let mut rows = Vec::with_capacity(other_windows.len() + 4);
    rows.push(ActiveRow::Padding);
    for (idx, summary) in other_windows.iter().enumerate() {
        rows.push(ActiveRow::Item {
            title: format!(
                "Merge: {}",
                truncate_menu_label(&sanitize_menu_title(summary), 28)
            ),
            shortcut: "",
            command: UiCommand::MergeWindow(idx),
            checked: false,
            enabled: true,
        });
    }
    rows.push(ActiveRow::Divider);
    rows.push(ActiveRow::Item {
        title: "Merge All Windows".to_owned(),
        shortcut: "",
        command: UiCommand::MergeWindows,
        checked: false,
        enabled: true,
    });
    rows.push(ActiveRow::Padding);
    track_rows(hwnd, anchor, rows)
}

pub(super) fn track_tab_list(
    hwnd: HWND,
    anchor: POINT,
    tabs: &[(TabId, String, bool)],
) -> Option<UiCommand> {
    if tabs.is_empty() {
        return None;
    }
    let rows = tab_list_rows(tabs);
    track_rows(hwnd, anchor, rows)
}

fn tab_list_rows(tabs: &[(TabId, String, bool)]) -> Vec<ActiveRow> {
    let mut rows = Vec::with_capacity(tabs.len() + 2);
    rows.push(ActiveRow::Padding);
    for (id, title, active) in tabs {
        let title = if title.is_empty() {
            "New tab".to_owned()
        } else {
            sanitize_menu_title(title)
        };
        rows.push(ActiveRow::Item {
            title,
            shortcut: "",
            command: UiCommand::SelectTab(*id),
            checked: *active,
            enabled: true,
        });
    }
    rows.push(ActiveRow::Padding);
    rows
}

/// Action chosen from a Speed Dial tile context menu (`⋯` button or right-click).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SpeedDialMenuAction {
    /// Open shortcut URL in a new normal tab.
    OpenInNewTab(String),
    /// Open shortcut URL in a separate browser window.
    OpenInNewWindow(Vec<String>),
    /// Open shortcut URL in a new private (incognito) tab.
    OpenInPrivateTab(String),
    /// Open the native Edit Shortcut modal prefilled for `index`.
    EditShortcut(usize),
    /// Move shortcut left by one slot.
    MoveLeft(usize),
    /// Move shortcut right by one slot.
    MoveRight(usize),
    /// Copy shortcut URL to the Windows clipboard.
    CopyUrl(String),
    /// Remove shortcut at `index` (with non-blocking Undo toast).
    RemoveShortcut(usize),
}

pub(super) fn track_speed_dial_menu(
    hwnd: HWND,
    anchor: POINT,
    index: usize,
    url: &str,
    can_move_left: bool,
    can_move_right: bool,
) -> Option<SpeedDialMenuAction> {
    let url_owned = url.to_owned();
    let rows = vec![
        ActiveRow::Padding,
        ActiveRow::Item {
            title: "Open in new tab".to_owned(),
            shortcut: "",
            command: UiCommand::OpenUrlInNewTab {
                url: url_owned.clone(),
                background: false,
            },
            checked: false,
            enabled: true,
        },
        ActiveRow::Item {
            title: "Open in new window".to_owned(),
            shortcut: "",
            command: UiCommand::NewWindowWithUrls(vec![url_owned.clone()]),
            checked: false,
            enabled: true,
        },
        ActiveRow::Item {
            title: "Open in incognito".to_owned(),
            shortcut: "",
            command: UiCommand::OpenUrlInPrivateTab(url_owned.clone()),
            checked: false,
            enabled: true,
        },
        ActiveRow::Divider,
        ActiveRow::Item {
            title: "Edit shortcut...".to_owned(),
            shortcut: "",
            command: UiCommand::EditSpeedDialTile {
                index,
                title: String::new(),
                url: url_owned.clone(),
            },
            checked: false,
            enabled: true,
        },
        ActiveRow::Item {
            title: "Move left".to_owned(),
            shortcut: "",
            command: UiCommand::MoveSpeedDialTile {
                from: index,
                to: index.saturating_sub(1),
            },
            checked: false,
            enabled: can_move_left,
        },
        ActiveRow::Item {
            title: "Move right".to_owned(),
            shortcut: "",
            command: UiCommand::MoveSpeedDialTile {
                from: index,
                to: index.saturating_add(1),
            },
            checked: false,
            enabled: can_move_right,
        },
        ActiveRow::Item {
            title: "Copy URL".to_owned(),
            shortcut: "",
            command: UiCommand::OpenExternalUrl(url_owned.clone()),
            checked: false,
            enabled: true,
        },
        ActiveRow::Divider,
        ActiveRow::Item {
            title: "Remove shortcut".to_owned(),
            shortcut: "Del",
            command: UiCommand::RemoveSpeedDialTile(index),
            checked: false,
            enabled: true,
        },
        ActiveRow::Padding,
    ];
    let cmd = track_rows(hwnd, anchor, rows)?;
    match cmd {
        UiCommand::OpenUrlInNewTab { url, .. } => Some(SpeedDialMenuAction::OpenInNewTab(url)),
        UiCommand::NewWindowWithUrls(urls) => Some(SpeedDialMenuAction::OpenInNewWindow(urls)),
        UiCommand::OpenUrlInPrivateTab(url) => Some(SpeedDialMenuAction::OpenInPrivateTab(url)),
        UiCommand::EditSpeedDialTile { index, .. } => {
            Some(SpeedDialMenuAction::EditShortcut(index))
        }
        UiCommand::MoveSpeedDialTile { from, to } if to < from => {
            Some(SpeedDialMenuAction::MoveLeft(from))
        }
        UiCommand::MoveSpeedDialTile { from, .. } => Some(SpeedDialMenuAction::MoveRight(from)),
        UiCommand::OpenExternalUrl(url) => Some(SpeedDialMenuAction::CopyUrl(url)),
        UiCommand::RemoveSpeedDialTile(idx) => Some(SpeedDialMenuAction::RemoveShortcut(idx)),
        _ => None,
    }
}

pub(super) fn track_downloads(
    hwnd: HWND,
    anchor: POINT,
    items: &[(String, String, bool)],
) -> Option<UiCommand> {
    let rows = downloads_rows(items);
    track_rows(hwnd, anchor, rows)
}

pub(super) fn track_actions(
    hwnd: HWND,
    anchor: POINT,
    actions: impl IntoIterator<Item = (&'static str, UiCommand, bool)>,
) -> Option<UiCommand> {
    let mut rows = vec![ActiveRow::Padding];
    rows.extend(
        actions
            .into_iter()
            .map(|(title, command, enabled)| ActiveRow::Item {
                title: title.to_owned(),
                shortcut: "",
                command,
                checked: false,
                enabled,
            }),
    );
    rows.push(ActiveRow::Padding);
    track_rows(hwnd, anchor, rows)
}

fn downloads_rows(items: &[(String, String, bool)]) -> Vec<ActiveRow> {
    let mut rows = Vec::with_capacity(items.len().max(1) + 4);
    rows.push(ActiveRow::Padding);
    if items.is_empty() {
        rows.push(ActiveRow::Item {
            title: "No recent downloads".to_owned(),
            shortcut: "",
            command: UiCommand::OpenDownloads,
            checked: false,
            enabled: false,
        });
    } else {
        for (label, target_path, enabled) in items {
            rows.push(ActiveRow::Item {
                title: sanitize_menu_title(label),
                shortcut: "",
                command: UiCommand::OpenDownload(target_path.clone()),
                checked: false,
                enabled: *enabled,
            });
        }
    }
    rows.push(ActiveRow::Divider);
    rows.push(ActiveRow::Item {
        title: "All Downloads".to_owned(),
        shortcut: "Ctrl+J",
        command: UiCommand::OpenDownloads,
        checked: false,
        enabled: true,
    });
    rows.push(ActiveRow::Padding);
    rows
}

fn sanitize_menu_title(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            '\t' | '\r' | '\n' => ' ',
            _ => ch,
        })
        .collect()
}

fn truncate_menu_label(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let prefix: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

fn track_rows(hwnd: HWND, anchor: POINT, rows: Vec<ActiveRow>) -> Option<UiCommand> {
    // SAFETY: This runs on the owner's UI thread. The background brush and ACTIVE_ROWS outlive
    // TrackPopupMenu, and both are cleared before track_rows returns.
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return None;
        }
        let mut contrast = HIGHCONTRASTW {
            cbSize: u32::try_from(size_of::<HIGHCONTRASTW>()).ok()?,
            dwFlags: 0,
            lpszDefaultScheme: ptr::null_mut(),
        };
        let themed = SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            (&raw mut contrast).cast(),
            0,
        ) != 0
            && contrast.dwFlags & HCF_HIGHCONTRASTON == 0;
        let brush = if themed {
            CreateSolidBrush(color_from_u32(colors::TAB_HOVER_FILL))
        } else {
            ptr::null_mut()
        };
        let info = MENUINFO {
            cbSize: u32::try_from(size_of::<MENUINFO>()).unwrap_or(0),
            fMask: MIM_BACKGROUND,
            hbrBack: brush,
            ..std::mem::zeroed()
        };
        let owner_draw = !brush.is_null() && SetMenuInfo(menu, &raw const info) != 0;
        let mut chosen = 0;
        if populate(menu, owner_draw, &rows) {
            ACTIVE_ROWS.with(|slot| *slot.borrow_mut() = rows);
            PENDING_POPUP.set(Some((hwnd, menu, owner_draw)));
            chosen = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTALIGN | TPM_TOPALIGN,
                anchor.x,
                anchor.y,
                0,
                hwnd,
                ptr::null(),
            );
            PENDING_POPUP.set(None);
            let popup = POINTER_POPUP.replace(ptr::null_mut());
            if !popup.is_null() {
                RemoveWindowSubclass(popup, Some(menu_pointer_proc), MENU_POINTER_SUBCLASS);
            }
        }
        let selected = usize::try_from(chosen)
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|idx| {
                ACTIVE_ROWS.with(|slot| match slot.borrow().get(idx)? {
                    ActiveRow::Item {
                        command, enabled, ..
                    } if *enabled => Some(command.clone()),
                    _ => None,
                })
            });
        ACTIVE_ROWS.with(|slot| slot.borrow_mut().clear());
        DestroyMenu(menu);
        if !brush.is_null() {
            DeleteObject(brush);
        }
        selected
    }
}

fn populate(menu: HMENU, owner_draw: bool, rows: &[ActiveRow]) -> bool {
    let mut position = 0u32;
    for (index, row) in rows.iter().enumerate() {
        let (label, separator, checked, enabled) = match row {
            ActiveRow::Item {
                title,
                shortcut,
                checked,
                enabled,
                ..
            } => {
                let text = if owner_draw || shortcut.is_empty() {
                    title.clone()
                } else {
                    format!("{title}\t{shortcut}")
                };
                (text, false, *checked, *enabled)
            }
            ActiveRow::Divider => (String::new(), true, false, true),
            ActiveRow::Padding => {
                if !owner_draw {
                    continue;
                }
                (String::new(), true, false, true)
            }
        };
        let mut label = to_wide_null(&label);
        let item = MENUITEMINFOW {
            cbSize: u32::try_from(size_of::<MENUITEMINFOW>()).unwrap_or(0),
            fMask: MIIM_FTYPE | MIIM_ID | MIIM_STATE | MIIM_DATA | MIIM_STRING,
            fType: (if separator { MFT_SEPARATOR } else { 0 })
                | if owner_draw { MFT_OWNERDRAW } else { 0 },
            fState: (if checked { MFS_CHECKED } else { 0 })
                | if enabled { 0 } else { MFS_DISABLED },
            wID: u32::try_from(index + 1).unwrap_or(0),
            dwItemData: if owner_draw { index + 1 } else { 0 },
            dwTypeData: label.as_mut_ptr(),
            ..unsafe { std::mem::zeroed() }
        };
        // SAFETY: Menu is live and Win32 copies the item and its string synchronously.
        if unsafe { InsertMenuItemW(menu, position, 1, &raw const item) } == 0 {
            return false;
        }
        position += 1;
    }
    true
}

pub(super) unsafe fn handle_message(
    hwnd: HWND,
    state: &RefCell<SharedWindowState>,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    if msg == WM_ENTERIDLE
        && wparam == MSGF_MENU as WPARAM
        && lparam != 0
        && let Some((owner, menu, owner_draw)) = PENDING_POPUP.get()
        && owner == hwnd
    {
        PENDING_POPUP.set(None);
        let popup = lparam as HWND;
        if owner_draw {
            round_popup_frame(popup, state.borrow().chrome_scale_dpi);
        }
        // SAFETY: The menu popup belongs to this UI thread and TrackPopupMenu owns its lifetime.
        if unsafe {
            SetWindowSubclass(
                popup,
                Some(menu_pointer_proc),
                MENU_POINTER_SUBCLASS,
                menu as usize,
            )
        } != 0
        {
            POINTER_POPUP.set(popup);
        }
        return Some(0);
    }
    if wparam != 0 || lparam == 0 {
        return None;
    }
    match msg {
        WM_MEASUREITEM => {
            // SAFETY: Win32 provides a writable MEASUREITEMSTRUCT for this message.
            let item = unsafe { &mut *(lparam as *mut MEASUREITEMSTRUCT) };
            let idx = item.itemData.checked_sub(1)?;
            if item.CtlType != ODT_MENU {
                return None;
            }
            let height = ACTIVE_ROWS.with(|slot| match slot.borrow().get(idx)? {
                ActiveRow::Item { .. } => Some(ROW_HEIGHT),
                ActiveRow::Divider => Some(SEPARATOR_HEIGHT),
                ActiveRow::Padding => Some(EDGE_PADDING_HEIGHT),
            })?;
            let dpi = state.borrow().chrome_scale_dpi;
            item.itemWidth = scale_px_for_dpi(MENU_WIDTH, dpi);
            item.itemHeight = scale_px_for_dpi(height, dpi);
        }
        WM_DRAWITEM => {
            // SAFETY: Win32 provides a DRAWITEMSTRUCT and its menu DC for this message.
            let item = unsafe { &*(lparam as *const DRAWITEMSTRUCT) };
            let idx = item.itemData.checked_sub(1)?;
            if item.CtlType != ODT_MENU {
                return None;
            }
            ACTIVE_ROWS.with(|slot| {
                if let Some(row) = slot.borrow().get(idx) {
                    paint(item, &state.borrow(), row);
                    Some(())
                } else {
                    None
                }
            })?;
        }
        _ => return None,
    }
    Some(1)
}

const MENU_POINTER_SUBCLASS: usize = 0x5061;

unsafe extern "system" fn menu_pointer_proc(
    popup: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass: usize,
    menu: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        POINTER_POPUP.set(ptr::null_mut());
        // SAFETY: Remove the callback before the popup HWND is destroyed.
        unsafe { RemoveWindowSubclass(popup, Some(menu_pointer_proc), subclass) };
    }
    // Win32 menu tracking may capture input, so update after processing mouse movement as well.
    let result =
        (msg == WM_MOUSEMOVE).then(|| unsafe { DefSubclassProc(popup, msg, wparam, lparam) });
    if matches!(msg, WM_MOUSEMOVE | WM_SETCURSOR) && POINTER_POPUP.get() == popup {
        let mut point = POINT { x: 0, y: 0 };
        // SAFETY: The popup is current and TrackPopupMenu keeps the supplied HMENU alive.
        unsafe {
            if GetCursorPos(&raw mut point) != 0 && WindowFromPoint(point) == popup {
                let menu = menu as HMENU;
                let position = (0..GetMenuItemCount(menu)).find(|&pos| {
                    let mut rect = RECT {
                        left: 0,
                        top: 0,
                        right: 0,
                        bottom: 0,
                    };
                    u32::try_from(pos).is_ok_and(|index| {
                        GetMenuItemRect(ptr::null_mut(), menu, index, &raw mut rect) != 0
                            && (rect.left..rect.right).contains(&point.x)
                            && (rect.top..rect.bottom).contains(&point.y)
                    })
                });
                let enabled = position
                    .and_then(|pos| usize::try_from(GetMenuItemID(menu, pos)).ok())
                    .and_then(|id| id.checked_sub(1))
                    .is_some_and(|index| {
                        ACTIVE_ROWS.with(|rows| {
                            matches!(
                                rows.borrow().get(index),
                                Some(ActiveRow::Item { enabled: true, .. })
                            )
                        })
                    });
                if enabled {
                    super::pointer_cursor::show(popup);
                    return result.unwrap_or(1);
                }
                SetCursor(LoadCursorW(ptr::null_mut(), IDC_ARROW));
            }
        }
    }
    // SAFETY: The subclass forwards each unhandled message to the next procedure.
    result.unwrap_or_else(|| unsafe { DefSubclassProc(popup, msg, wparam, lparam) })
}

fn round_popup_frame(popup: HWND, dpi: u32) {
    // SAFETY: WM_ENTERIDLE supplies the live popup HWND. On success the window
    // owns the region. On failure we still own it and must delete it.
    unsafe {
        let mut bounds: RECT = std::mem::zeroed();
        if GetWindowRect(popup, &raw mut bounds) == 0 {
            return;
        }
        let inset = i32::try_from(scale_px_for_dpi(2, dpi)).unwrap_or(2);
        let diameter = i32::try_from(scale_px_for_dpi(MENU_CORNER_DIAMETER, dpi)).unwrap_or(32);
        let region = CreateRoundRectRgn(
            inset,
            inset,
            bounds.right - bounds.left - inset,
            bounds.bottom - bounds.top - inset,
            diameter,
            diameter,
        );
        if !region.is_null() && SetWindowRgn(popup, region, 1) == 0 {
            DeleteObject(region);
        }
    }
}

fn paint(item: &DRAWITEMSTRUCT, state: &SharedWindowState, row: &ActiveRow) {
    let px = |size| i32::try_from(scale_px_for_dpi(size, state.chrome_scale_dpi)).unwrap_or(0);
    let bounds = item.rcItem;
    let dc = item.hDC;
    let item_rect = |left, right| RECT {
        left: bounds.left + px(left),
        right: bounds.right - px(right),
        ..bounds
    };
    // SAFETY: All GDI operations use the menu DC during WM_DRAWITEM. RestoreDC returns
    // it to its original state, including the borrowed stock objects and cached fonts.
    unsafe {
        let saved = SaveDC(dc);
        if saved == 0 {
            return;
        }
        let brush = GetStockObject(DC_BRUSH);
        SetDCBrushColor(dc, color_from_u32(colors::TAB_HOVER_FILL));
        FillRect(dc, &raw const bounds, brush);
        match row {
            ActiveRow::Padding => {}
            ActiveRow::Divider => {
                let middle = bounds.top + (bounds.bottom - bounds.top) / 2;
                let divider = RECT {
                    top: middle,
                    bottom: middle + 1,
                    ..item_rect(14, 14)
                };
                SetDCBrushColor(dc, color_from_u32(colors::OMNIBOX_BORDER_UNFOCUSED));
                FillRect(dc, &raw const divider, brush);
            }
            ActiveRow::Item {
                title, shortcut, ..
            } => {
                let disabled = item.itemState & (ODS_DISABLED | ODS_GRAYED) != 0;
                if !disabled && item.itemState & (ODS_SELECTED | ODS_FOCUS) != 0 {
                    let pill = item_rect(PILL_INSET_X, PILL_INSET_X);
                    let inset_y = px(PILL_INSET_Y);
                    let pill_diameter = px(PILL_CORNER_DIAMETER);
                    SelectObject(dc, brush);
                    SelectObject(dc, GetStockObject(NULL_PEN));
                    SetDCBrushColor(dc, color_from_u32(0x30_32_49));
                    RoundRect(
                        dc,
                        pill.left,
                        pill.top + inset_y,
                        pill.right,
                        pill.bottom - inset_y,
                        pill_diameter,
                        pill_diameter,
                    );
                    let accent = RECT {
                        left: bounds.left + px(13),
                        right: bounds.left + px(15),
                        top: bounds.top + px(8),
                        bottom: bounds.bottom - px(8),
                    };
                    SetDCBrushColor(dc, color_from_u32(colors::ACCENT_INDIGO));
                    FillRect(dc, &raw const accent, brush);
                }

                SetBkMode(dc, i32::try_from(TRANSPARENT).unwrap_or(1));
                SelectObject(dc, state.ui_font);
                SetTextColor(
                    dc,
                    color_from_u32(if disabled {
                        colors::ICON_MUTED
                    } else {
                        colors::TEXT_PRIMARY
                    }),
                );
                draw_text(
                    dc,
                    title,
                    item_rect(CONTENT_INSET_LEFT, CONTENT_INSET_RIGHT),
                    DT_END_ELLIPSIS,
                );
                if item.itemState & ODS_CHECKED != 0 {
                    SetTextColor(dc, color_from_u32(colors::ACCENT_INDIGO));
                    draw_text(dc, "✓", item_rect(20, CONTENT_INSET_RIGHT), 0);
                }
                if !shortcut.is_empty() {
                    SelectObject(dc, state.small_font);
                    SetTextColor(
                        dc,
                        color_from_u32(if disabled {
                            colors::ICON_MUTED
                        } else {
                            colors::TEXT_SECONDARY
                        }),
                    );
                    draw_text(
                        dc,
                        shortcut,
                        item_rect(CONTENT_INSET_LEFT, CONTENT_INSET_RIGHT),
                        DT_RIGHT,
                    );
                }
            }
        }
        RestoreDC(dc, saved);
    }
}

fn draw_text(dc: HDC, text: &str, mut bounds: RECT, align: u32) {
    let text = to_wide_null(text);
    // SAFETY: The text is terminated, the DC is live, and bounds is writable.
    unsafe {
        DrawTextW(
            dc,
            text.as_ptr(),
            -1,
            &raw mut bounds,
            DT_SINGLELINE_VCENTER | DT_NOPREFIX | align,
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_layout_has_edge_padding_and_matching_rounded_corners() {
        assert!(matches!(ITEMS.first(), Some(MenuRow::Padding)));
        assert!(matches!(ITEMS.last(), Some(MenuRow::Padding)));

        // Outer menu corners and hover pill corners follow concentric geometry.
        const {
            let outer_radius = MENU_CORNER_DIAMETER / 2;
            let inner_radius = PILL_CORNER_DIAMETER / 2;
            assert!(outer_radius >= 14);
            assert!(inner_radius >= 8);
            assert!(outer_radius - PILL_INSET_X == inner_radius - 1);
            assert!(EDGE_PADDING_HEIGHT + PILL_INSET_Y == PILL_INSET_X);
            assert!(CONTENT_INSET_LEFT > PILL_INSET_X + 20);
            assert!(CONTENT_INSET_RIGHT >= PILL_INSET_X + 10);
        }

        assert!(
            ITEMS
                .iter()
                .any(|r| matches!(r, MenuRow::Item(_, UiCommand::NewWindow)))
        );
        assert!(
            ITEMS
                .iter()
                .any(|r| matches!(r, MenuRow::Item(_, UiCommand::MergeWindows)))
        );
        assert!(
            ITEMS
                .iter()
                .any(|r| matches!(r, MenuRow::Item(_, UiCommand::OpenImportPasswords)))
        );
    }

    #[test]
    fn tab_list_rows_preserve_active_checkmark_and_sanitize_titles() {
        let tabs = vec![
            (
                TabId::new(1),
                "my viewers\tMOST EMBARRASSING\nstories".to_owned(),
                true,
            ),
            (TabId::new(2), String::new(), false),
        ];
        let rows = tab_list_rows(&tabs);
        assert_eq!(rows.len(), 4);
        assert!(matches!(rows.first(), Some(ActiveRow::Padding)));
        assert!(matches!(rows.last(), Some(ActiveRow::Padding)));
        assert!(matches!(
            &rows[1],
            ActiveRow::Item {
                title,
                shortcut: "",
                command: UiCommand::SelectTab(id),
                checked: true,
                enabled: true,
            } if title == "my viewers MOST EMBARRASSING stories" && *id == TabId::new(1)
        ));
        assert!(matches!(
            &rows[2],
            ActiveRow::Item {
                title,
                shortcut: "",
                command: UiCommand::SelectTab(id),
                checked: false,
                enabled: true,
            } if title == "New tab" && *id == TabId::new(2)
        ));
    }

    #[test]
    fn downloads_rows_include_all_downloads_shortcut_and_empty_state() {
        let empty = downloads_rows(&[]);
        assert!(matches!(empty.first(), Some(ActiveRow::Padding)));
        assert!(matches!(
            &empty[1],
            ActiveRow::Item {
                title,
                enabled: false,
                ..
            } if title == "No recent downloads"
        ));
        assert!(matches!(empty[2], ActiveRow::Divider));
        assert!(matches!(
            &empty[3],
            ActiveRow::Item {
                title,
                shortcut: "Ctrl+J",
                command: UiCommand::OpenDownloads,
                enabled: true,
                ..
            } if title == "All Downloads"
        ));
        assert!(matches!(empty.last(), Some(ActiveRow::Padding)));
    }
}
