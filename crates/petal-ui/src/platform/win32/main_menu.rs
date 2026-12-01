//! Petal's owner-drawn main menu. Win32 handles navigation, dismissal, and placement.

use super::{
    DT_SINGLELINE_VCENTER, SharedWindowState, color_from_u32, scale_px_for_dpi, to_wide_null,
};
use crate::model::UiCommand;
use crate::theme::colors;
use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::ptr;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateRoundRectRgn, CreateSolidBrush, DC_BRUSH, DT_NOPREFIX, DT_RIGHT, DeleteObject, DrawTextW,
    FillRect, GetStockObject, HDC, NULL_PEN, RestoreDC, RoundRect, SaveDC, SelectObject, SetBkMode,
    SetDCBrushColor, SetTextColor, SetWindowRgn, TRANSPARENT,
};
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::Controls::{
    DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_CHECKED, ODS_FOCUS, ODS_SELECTED, ODT_MENU,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GetWindowRect, HMENU, InsertMenuItemW, MENUINFO, MENUITEMINFOW,
    MFS_CHECKED, MFT_OWNERDRAW, MFT_SEPARATOR, MIIM_DATA, MIIM_FTYPE, MIIM_ID, MIIM_STATE,
    MIIM_STRING, MIM_BACKGROUND, MSGF_MENU, SPI_GETHIGHCONTRAST, SetMenuInfo,
    SystemParametersInfoW, TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_TOPALIGN, TrackPopupMenu,
    WM_DRAWITEM, WM_ENTERIDLE, WM_MEASUREITEM,
};

const SEPARATOR: (&str, Option<UiCommand>) = ("", None);
const ITEMS: &[(&str, Option<UiCommand>)] = &[
    ("New Tab\tCtrl+T", Some(UiCommand::NewTab)),
    (
        "New Private Tab\tCtrl+Shift+N",
        Some(UiCommand::NewPrivateTab),
    ),
    SEPARATOR,
    ("Show Bookmarks Bar", Some(UiCommand::ToggleBookmarksBar)),
    ("Bookmarks\tCtrl+Shift+O", Some(UiCommand::OpenBookmarks)),
    ("Downloads\tCtrl+J", Some(UiCommand::OpenDownloads)),
    (
        "Petal Shields\tCtrl+Shift+B",
        Some(UiCommand::ToggleShields),
    ),
    SEPARATOR,
    ("Find in Page\tCtrl+F", Some(UiCommand::OpenFindInPage)),
    ("Zoom In\tCtrl++", Some(UiCommand::ZoomDelta(0.1))),
    ("Zoom Out\tCtrl+-", Some(UiCommand::ZoomDelta(-0.1))),
    ("Reset Zoom\tCtrl+0", Some(UiCommand::ZoomReset)),
    ("Full Screen\tF11", Some(UiCommand::ToggleFullscreen)),
    SEPARATOR,
    ("Task Manager\tShift+Esc", Some(UiCommand::OpenTaskManager)),
    ("Developer Tools\tF12", Some(UiCommand::ToggleDevTools)),
    SEPARATOR,
    ("Exit", Some(UiCommand::CloseWindow)),
];

const MENU_WIDTH: u32 = 292;
const ROW_HEIGHT: u32 = 28;
const SEPARATOR_HEIGHT: u32 = 9;

thread_local! {
    static PENDING_FRAME: Cell<Option<HWND>> = const { Cell::new(None) };
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy)]
pub(super) struct MenuState {
    pub bookmarks: bool,
    pub shields: bool,
    pub fullscreen: bool,
}

pub(super) fn track(hwnd: HWND, anchor: POINT, state: MenuState) -> Option<UiCommand> {
    // SAFETY: This runs on the owner's UI thread. The background brush outlives the menu,
    // and TrackPopupMenu returns before the menu and brush are destroyed.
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
        if populate(menu, owner_draw, state) {
            PENDING_FRAME.set(owner_draw.then_some(hwnd));
            chosen = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTALIGN | TPM_TOPALIGN,
                anchor.x,
                anchor.y,
                0,
                hwnd,
                ptr::null(),
            );
            PENDING_FRAME.set(None);
        }
        DestroyMenu(menu);
        if !brush.is_null() {
            DeleteObject(brush);
        }
        ITEMS
            .get(usize::try_from(chosen).ok()?.checked_sub(1)?)
            .and_then(|(_, command)| command.clone())
    }
}

fn populate(menu: HMENU, owner_draw: bool, state: MenuState) -> bool {
    for (index, (label, command)) in ITEMS.iter().enumerate() {
        let position = u32::try_from(index).unwrap_or(0);
        let separator = command.is_none();
        let checked = match command {
            Some(UiCommand::ToggleBookmarksBar) => state.bookmarks,
            Some(UiCommand::ToggleShields) => state.shields,
            Some(UiCommand::ToggleFullscreen) => state.fullscreen,
            _ => false,
        };
        let mut label = to_wide_null(label);
        let item = MENUITEMINFOW {
            cbSize: u32::try_from(size_of::<MENUITEMINFOW>()).unwrap_or(0),
            fMask: MIIM_FTYPE | MIIM_ID | MIIM_STATE | MIIM_DATA | MIIM_STRING,
            fType: (if separator { MFT_SEPARATOR } else { 0 })
                | if owner_draw { MFT_OWNERDRAW } else { 0 },
            fState: if checked { MFS_CHECKED } else { 0 },
            wID: position + 1,
            dwItemData: if owner_draw { index + 1 } else { 0 },
            dwTypeData: label.as_mut_ptr(),
            ..unsafe { std::mem::zeroed() }
        };
        // SAFETY: Menu is live and Win32 copies the item and its string synchronously.
        if unsafe { InsertMenuItemW(menu, position, 1, &raw const item) } == 0 {
            return false;
        }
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
        && PENDING_FRAME.get() == Some(hwnd)
    {
        PENDING_FRAME.set(None);
        let dpi = state.borrow().chrome_scale_dpi;
        round_popup_frame(lparam as HWND, dpi);
        return Some(0);
    }
    if wparam != 0 || lparam == 0 {
        return None;
    }
    match msg {
        WM_MEASUREITEM => {
            // SAFETY: Win32 provides a writable MEASUREITEMSTRUCT for this message.
            let item = unsafe { &mut *(lparam as *mut MEASUREITEMSTRUCT) };
            let (_, command) = ITEMS.get(item.itemData.checked_sub(1)?)?;
            if item.CtlType != ODT_MENU {
                return None;
            }
            let dpi = state.borrow().chrome_scale_dpi;
            item.itemWidth = scale_px_for_dpi(MENU_WIDTH, dpi);
            let height = if command.is_some() {
                ROW_HEIGHT
            } else {
                SEPARATOR_HEIGHT
            };
            item.itemHeight = scale_px_for_dpi(height, dpi);
        }
        WM_DRAWITEM => {
            // SAFETY: Win32 provides a DRAWITEMSTRUCT and its menu DC for this message.
            let item = unsafe { &*(lparam as *const DRAWITEMSTRUCT) };
            let (label, _) = ITEMS.get(item.itemData.checked_sub(1)?)?;
            if item.CtlType != ODT_MENU {
                return None;
            }
            paint(item, &state.borrow(), label);
        }
        _ => return None,
    }
    Some(1)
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
        let diameter = i32::try_from(scale_px_for_dpi(18, dpi)).unwrap_or(18);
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

fn paint(item: &DRAWITEMSTRUCT, state: &SharedWindowState, label: &str) {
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
        if label.is_empty() {
            let middle = bounds.top + (bounds.bottom - bounds.top) / 2;
            let divider = RECT {
                top: middle,
                bottom: middle + 1,
                ..item_rect(12, 12)
            };
            SetDCBrushColor(dc, color_from_u32(colors::OMNIBOX_BORDER_UNFOCUSED));
            FillRect(dc, &raw const divider, brush);
        } else {
            if item.itemState & (ODS_SELECTED | ODS_FOCUS) != 0 {
                let pill = item_rect(5, 5);
                SelectObject(dc, brush);
                SelectObject(dc, GetStockObject(NULL_PEN));
                SetDCBrushColor(dc, color_from_u32(0x30_32_49));
                RoundRect(
                    dc,
                    pill.left,
                    pill.top + 1,
                    pill.right,
                    pill.bottom - 1,
                    px(10),
                    px(10),
                );
                let accent = RECT {
                    left: bounds.left + px(9),
                    right: bounds.left + px(11),
                    top: bounds.top + px(7),
                    bottom: bounds.bottom - px(7),
                };
                SetDCBrushColor(dc, color_from_u32(colors::ACCENT_INDIGO));
                FillRect(dc, &raw const accent, brush);
            }

            let (title, shortcut) = label.split_once('\t').unwrap_or((label, ""));
            SetBkMode(dc, i32::try_from(TRANSPARENT).unwrap_or(1));
            SelectObject(dc, state.ui_font);
            SetTextColor(dc, color_from_u32(colors::TEXT_PRIMARY));
            draw_text(dc, title, item_rect(35, 14), 0);
            if item.itemState & ODS_CHECKED != 0 {
                SetTextColor(dc, color_from_u32(colors::ACCENT_INDIGO));
                draw_text(dc, "✓", item_rect(16, 14), 0);
            }
            if !shortcut.is_empty() {
                SelectObject(dc, state.small_font);
                SetTextColor(dc, color_from_u32(colors::TEXT_SECONDARY));
                draw_text(dc, shortcut, item_rect(35, 15), DT_RIGHT);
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
