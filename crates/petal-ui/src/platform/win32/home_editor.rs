//! Shared inline Home settings surface for the clock and background editors.

mod background;

use std::cell::{Cell, RefCell};
use std::ptr;
use std::rc::Rc;

use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_ISOLATED, DWRITE_FONT_SIMULATIONS_NONE, DWriteCreateFactory,
    IDWriteFactory3,
};
use windows::Win32::Graphics::Gdi::LOGFONTW;
use windows::core::PCWSTR;
use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateRoundRectRgn,
    CreateSolidBrush, DC_BRUSH, DeleteDC, DeleteObject, EndPaint, ExtSelectClipRgn, FillRect,
    GRADIENT_FILL_RECT_V, GRADIENT_RECT, GetStockObject, GradientFill, HBRUSH, HDC, HPEN,
    IntersectClipRect, InvalidateRect, LPtoDP, OPAQUE, PAINTSTRUCT, PS_SOLID, RDW_ALLCHILDREN,
    RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW, RGN_AND, RedrawWindow, RestoreDC, RoundRect, SRCCOPY,
    SaveDC, SelectObject, SetBkColor, SetBkMode, SetDCBrushColor, SetTextColor, TRANSPARENT,
    TRIVERTEX,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    COMBOBOXINFO, DRAWITEMSTRUCT, GetComboBoxInfo, MEASUREITEMSTRUCT, ODS_DISABLED, ODS_FOCUS,
    ODS_SELECTED, ODT_BUTTON, ODT_COMBOBOX, SetWindowTheme,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, IsWindowEnabled, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE,
    TRACKMOUSEEVENT, TrackMouseEvent, VK_TAB,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BS_OWNERDRAW, BeginDeferWindowPos, CB_ADDSTRING, CB_GETCURSEL, CB_GETLBTEXT, CB_GETLBTEXTLEN,
    CB_LIMITTEXT, CB_SETCURSEL, CB_SETEDITSEL, CBN_EDITCHANGE, CBN_SELCHANGE, CBS_AUTOHSCROLL,
    CBS_DROPDOWN, CBS_DROPDOWNLIST, CBS_HASSTRINGS, CBS_OWNERDRAWFIXED, CreateDialogIndirectParamW,
    CreateWindowExW, DLGTEMPLATE, DS_CONTROL, DS_SETFONT, DeferWindowPos, DestroyWindow, EN_CHANGE,
    EN_KILLFOCUS, EN_SETFOCUS, ES_AUTOHSCROLL, ES_NUMBER, EndDeferWindowPos, GWLP_USERDATA,
    GetClientRect, GetDlgCtrlID, GetDlgItem, GetParent, GetWindowLongPtrW, IDC_HAND, IsChild,
    IsDialogMessageW, KillTimer, LoadCursorW, MSG, MapDialogRect, MoveWindow, PostMessageW,
    SB_BOTTOM, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_TOP, SW_SHOW, SWP_NOACTIVATE,
    SWP_NOCOPYBITS, SWP_NOREDRAW, SWP_NOZORDER, SendMessageW, SetCursor, SetTimer,
    SetWindowLongPtrW, SetWindowTextW, ShowWindow, WM_APP, WM_CAPTURECHANGED, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLORDLG, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DRAWITEM,
    WM_ERASEBKGND, WM_GETFONT, WM_INITDIALOG, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MEASUREITEM, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_NCPAINT, WM_PAINT,
    WM_PRINT, WM_PRINTCLIENT, WM_SETCURSOR, WM_SETFOCUS, WM_SETFONT, WM_SIZE, WM_TIMER, WM_VSCROLL,
    WS_CHILD, WS_CLIPCHILDREN, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use super::WM_MOUSELEAVE;
use super::home_clock::{
    ClockRuntime, PrivateFont, paint_clock, tick_delay, time_zones, wide_string,
};
use crate::ntp_state::{ClockTextStyle, HomeClockPrefs, HomeGradient, NewTabBackground};
use crate::platform::win32::history_view::draw_text_rect;
use crate::platform::win32::home_view::pick_home_file;
use crate::platform::win32::{color_from_u32, read_edit_text, scale_px_for_dpi, to_wide_null};
use crate::theme::colors;

pub(in crate::platform::win32) const EDITOR_RESULT: u32 = WM_APP + 0x86;
const SAVE: u16 = 1;
const CANCEL: u16 = 2;
const SHOW_CLOCK: u16 = 100;
const ZONE: u16 = 101;
const FORMAT: u16 = 102;
const SECONDS: u16 = 103;
const SHOW_GREETING: u16 = 104;
const GREETING: u16 = 105;
const SHOW_DATE: u16 = 106;
const DATE: u16 = 107;
const RESET: u16 = 108;
const FONT: u16 = 110;
const SIZE: u16 = 120;
const COLOR: u16 = 130;
const IMPORT: u16 = 140;
const STATUS: u16 = 150;
const TITLE: u16 = 151;
const SECTION_TITLE: u16 = 152;
const SUBTITLE: u16 = 153;
const CLOCK_COLOR_CHIP: u16 = 170;
const CLOCK_PALETTE_LABEL: u16 = 175;
const CLOCK_PALETTE_CHIP: u16 = 180;
const CHECKBOXES: [u16; 4] = [SHOW_CLOCK, SECONDS, SHOW_GREETING, SHOW_DATE];
const EM_SETSEL: u32 = 0x00B1;
const EM_SETLIMITTEXT: u32 = 0x00C5;
const EM_SETMARGINS: u32 = 0x00D3;
const PAGE_WIDTH: i32 = 560;
const FORM_WIDTH: i32 = 356;
const FORM_HEIGHT: i32 = 362;
const HEADER_HEIGHT: i32 = 46;
const PREVIEW_WIDTH: i32 = 180;
const PREVIEW_HEIGHT: i32 = 172;
const COMPACT_PREVIEW_HEIGHT: i32 = 138;
const PREVIEW_TIMER: usize = 1;
const AUTO_GREETING: &str = "Automatic (time of day)";
const CLOCK_LINE_NAMES: [&str; 3] = ["Time", "Greeting", "Date"];
const CLOCK_PALETTE: [u32; 8] = [
    0xF0_F0_F5, 0xC8_C8_D2, 0x7C_7C_8E, 0x8B_95_F6, 0x34_D3_99, 0x38_BD_F8, 0xFB_BF_24, 0xF4_72_B6,
];

#[cfg(target_pointer_width = "64")]
const DIALOG_USER: i32 = 16;
#[cfg(target_pointer_width = "32")]
const DIALOG_USER: i32 = 8;

const FONTS: [&str; 5] = ["Segoe UI", "Arial", "Georgia", "Consolas", "Trebuchet MS"];
const GREETINGS: [&str; 5] = [
    AUTO_GREETING,
    "Good morning",
    "Good afternoon",
    "Good evening",
    "Welcome back",
];
const DATES: [&str; 4] = [
    "{weekday}, {month} {day}",
    "{month} {day}, {year}",
    "{dd}/{mm}/{year}",
    "{year}-{mm}-{dd}",
];

// A standard DLGTEMPLATE is followed by UTF-16 menu, class, title and font fields.
#[repr(C, align(4))]
struct Template {
    header: DLGTEMPLATE,
    menu: u16,
    class: u16,
    title: u16,
    point_size: u16,
    font: [u16; 9],
}

struct FontChoice {
    family: String,
    path: String,
}

struct ClockDraft {
    prefs: HomeClockPrefs,
    visible: bool,
    fonts: Vec<FontChoice>,
    zones: Vec<String>,
}

struct Editor {
    page: EditorPage,
    controls: RefCell<Vec<Control>>,
    scroll: Cell<i32>,
    scroll_grab: Cell<Option<i32>>,
    layout: Cell<Option<PageLayout>>,
    hovered_id: Cell<u16>,
    focused_id: Cell<u16>,
    error_id: Cell<u16>,
    dpi: u32,
    title_font: windows_sys::Win32::Graphics::Gdi::HFONT,
    section_font: windows_sys::Win32::Graphics::Gdi::HFONT,
    label_font: windows_sys::Win32::Graphics::Gdi::HFONT,
    subtitle_font: windows_sys::Win32::Graphics::Gdi::HFONT,
    background: Brush,
    card: Brush,
    row_hover: Brush,
    field: Brush,
    button: Brush,
    button_hover: Brush,
    primary_btn: Brush,
    primary_btn_hover: Brush,
    selected: Brush,
    selected_card: Brush,
    danger_bg: Brush,
    border: Brush,
    accent: Brush,
    subtle_pen: HPEN,
    border_pen: HPEN,
    hover_pen: HPEN,
    accent_pen: HPEN,
    accent_thick_pen: HPEN,
    danger_pen: HPEN,
    error_pen: HPEN,
}

enum EditorPage {
    Clock(Box<ClockPage>),
    Background(Box<background::Draft>),
}

struct ClockPage {
    draft: RefCell<ClockDraft>,
    preview_prefs: RefCell<HomeClockPrefs>,
    preview_clock: RefCell<ClockRuntime>,
    preview_seconds: Cell<Option<bool>>,
    selected_line: Cell<usize>,
}

pub(super) enum EditorResult {
    Clock(std::sync::Arc<HomeClockPrefs>, bool),
    Background(NewTabBackground, HomeGradient),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ControlKind {
    Static,
    Button,
    Combo,
    Edit,
}

#[derive(Clone, Copy)]
struct Control {
    id: u16,
    hwnd: HWND,
    kind: ControlKind,
    region: Region,
    bounds: [i32; 4],
}

#[derive(Clone, Copy)]
enum Region {
    Header,
    Preview,
    PreviewReset,
    Form,
}

#[derive(Clone, Copy)]
struct PageLayout {
    header: RECT,
    preview: RECT,
    form: RECT,
    height: i32,
    compact: bool,
}

struct Brush(HBRUSH);

impl Brush {
    fn new(color: u32) -> Self {
        // SAFETY: The returned brush is owned by the editor and released with it.
        Self(unsafe { CreateSolidBrush(color_from_u32(color)) })
    }
}

impl Drop for Brush {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { DeleteObject(self.0.cast()) };
        }
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        for object in [
            self.title_font,
            self.section_font,
            self.label_font,
            self.subtitle_font,
            self.subtle_pen,
            self.border_pen,
            self.hover_pen,
            self.accent_pen,
            self.accent_thick_pen,
            self.danger_pen,
            self.error_pen,
        ] {
            if !object.is_null() {
                unsafe { DeleteObject(object) };
            }
        }
    }
}

pub(super) fn create_clock_editor(
    owner: HWND,
    prefs: HomeClockPrefs,
    visible: bool,
    dpi: u32,
) -> HWND {
    let mut zones: Vec<_> = time_zones()
        .map(|zone| wide_string(&zone.TimeZoneKeyName))
        .collect();
    if !prefs.time_zone.is_empty() && !zones.contains(&prefs.time_zone) {
        zones.push(prefs.time_zone.clone());
    }
    zones.retain(|key| !key.is_empty());
    zones.sort_unstable();
    zones.dedup();
    zones.insert(0, String::new());

    let mut fonts: Vec<_> = FONTS
        .into_iter()
        .map(|family| FontChoice {
            family: family.to_owned(),
            path: String::new(),
        })
        .collect();
    for style in prefs.styles() {
        if !fonts
            .iter()
            .any(|font| font.family == style.family && font.path == style.font_path)
        {
            fonts.push(FontChoice {
                family: style.family.clone(),
                path: style.font_path.clone(),
            });
        }
    }

    let page = EditorPage::Clock(Box::new(ClockPage {
        preview_prefs: RefCell::new(prefs.clone()),
        preview_clock: RefCell::default(),
        preview_seconds: Cell::new(None),
        selected_line: Cell::new(0),
        draft: RefCell::new(ClockDraft {
            prefs,
            visible,
            fonts,
            zones,
        }),
    }));
    create_editor(owner, page, dpi)
}

pub(super) fn create_background_editor(
    owner: HWND,
    prefs: &crate::NewTabPrefs,
    wallpaper: Option<std::sync::Arc<crate::ntp_state::WallpaperTexture>>,
    dpi: u32,
) -> HWND {
    let draft = Box::new(background::Draft::new(prefs, wallpaper));
    create_editor(owner, EditorPage::Background(draft), dpi)
}

fn create_editor(owner: HWND, page: EditorPage, dpi: u32) -> HWND {
    let font = to_wide_null("Segoe UI");
    let template = Template {
        header: DLGTEMPLATE {
            style: WS_CHILD | WS_CLIPCHILDREN | style(DS_CONTROL | DS_SETFONT),
            dwExtendedStyle: 0,
            cdit: 0,
            x: 0,
            y: 0,
            cx: i16::try_from(PAGE_WIDTH).unwrap_or(356),
            cy: i16::try_from(HEADER_HEIGHT + FORM_HEIGHT).unwrap_or(408),
        },
        menu: 0,
        class: 0,
        title: 0,
        point_size: 9,
        font: std::array::from_fn(|index| font[index]),
    };
    let scaled_font = |size| -i32::try_from(scale_px_for_dpi(size, dpi)).unwrap_or(16);
    let semibold = crate::platform::win32::create_segoe_font_with_weight;
    let editor = Rc::new(Editor {
        page,
        controls: RefCell::default(),
        scroll: Cell::new(0),
        scroll_grab: Cell::new(None),
        layout: Cell::new(None),
        hovered_id: Cell::new(0),
        focused_id: Cell::new(0),
        error_id: Cell::new(0),
        dpi: dpi.max(96),
        title_font: semibold(scaled_font(24), 600),
        section_font: semibold(scaled_font(14), 600),
        label_font: semibold(scaled_font(13), 400),
        subtitle_font: semibold(scaled_font(12), 400),
        background: Brush::new(colors::NATIVE_HOME_BG),
        card: Brush::new(colors::SURFACE_CARD),
        row_hover: Brush::new(colors::SURFACE_ROW_HOVER),
        field: Brush::new(colors::OMNIBOX_FILL),
        button: Brush::new(colors::SURFACE_ELEVATED),
        button_hover: Brush::new(colors::SURFACE_CARD_HOVER),
        primary_btn: Brush::new(colors::BTN_PRIMARY_BG),
        primary_btn_hover: Brush::new(colors::BTN_PRIMARY_HOVER),
        selected: Brush::new(colors::SURFACE_GHOST_HOVER),
        selected_card: Brush::new(0x17_1A_2D),
        danger_bg: Brush::new(colors::DANGER_GHOST_BG),
        border: Brush::new(colors::BORDER_STRONG),
        accent: Brush::new(colors::OMNIBOX_BORDER_FOCUSED),
        subtle_pen: unsafe { CreatePen(PS_SOLID, 1, color_from_u32(colors::BORDER_SUBTLE)) },
        border_pen: unsafe { CreatePen(PS_SOLID, 1, color_from_u32(colors::BORDER_DEFAULT)) },
        hover_pen: unsafe { CreatePen(PS_SOLID, 1, color_from_u32(colors::BORDER_STRONG)) },
        accent_pen: unsafe {
            CreatePen(PS_SOLID, 1, color_from_u32(colors::OMNIBOX_BORDER_FOCUSED))
        },
        accent_thick_pen: unsafe {
            CreatePen(
                PS_SOLID,
                i32::try_from(scale_px_for_dpi(2, dpi.max(96)))
                    .unwrap_or(2)
                    .max(2),
                color_from_u32(colors::OMNIBOX_BORDER_FOCUSED),
            )
        },
        danger_pen: unsafe { CreatePen(PS_SOLID, 1, color_from_u32(colors::DANGER_GHOST_BORDER)) },
        error_pen: unsafe { CreatePen(PS_SOLID, 1, color_from_u32(colors::AUDIO_MUTED)) },
    });
    // SAFETY: The aligned template and context are live during creation. The child acquires
    // its own reference in WM_INITDIALOG and releases it in WM_NCDESTROY.
    let hwnd = unsafe {
        CreateDialogIndirectParamW(
            GetModuleHandleW(ptr::null()),
            &raw const template.header,
            owner,
            Some(dialog_proc),
            Rc::as_ptr(&editor) as LPARAM,
        )
    };
    if hwnd.is_null() {
        return hwnd;
    }
    let mounted = match &editor.page {
        EditorPage::Clock(page) => {
            let draft = page.draft.borrow();
            let mounted = create_clock_controls(hwnd, &editor, &draft);
            if mounted {
                draft.load_controls(hwnd);
                page.sync_fields(hwnd);
            }
            mounted
        }
        EditorPage::Background(draft) => draft.mount(hwnd, &editor),
    };
    if !mounted {
        unsafe { DestroyWindow(hwnd) };
        return ptr::null_mut();
    }
    editor.layout(hwnd);
    hwnd
}

fn editor_ptr(hwnd: HWND) -> *const Editor {
    // SAFETY: The caller supplies a child owned by the current UI thread.
    unsafe { GetWindowLongPtrW(hwnd, DIALOG_USER) as *const Editor }
}

pub(super) fn editor_result(hwnd: HWND) -> Option<EditorResult> {
    let editor = unsafe { editor_ptr(hwnd).as_ref() }?;
    Some(match &editor.page {
        EditorPage::Clock(page) => {
            let draft = page.draft.borrow();
            EditorResult::Clock(std::sync::Arc::new(draft.prefs.clone()), draft.visible)
        }
        EditorPage::Background(draft) => draft.result(),
    })
}

pub(in crate::platform::win32) fn show_editor(hwnd: HWND) {
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        SetFocus(hwnd);
    }
    if let Some(editor) = unsafe { editor_ptr(hwnd).as_ref() } {
        if matches!(editor.page, EditorPage::Clock(_)) {
            clear_text_selections(hwnd);
        }
        editor.refresh_preview(hwnd);
    }
}

pub(in crate::platform::win32) fn dispatch_editor(hwnd: HWND, msg: &MSG) -> bool {
    if hwnd.is_null() || !(msg.hwnd == hwnd || unsafe { IsChild(hwnd, msg.hwnd) != 0 }) {
        return false;
    }
    // SAFETY: This message targets the child form. Windows handles Tab, Escape and mnemonics.
    if unsafe { IsDialogMessageW(hwnd, msg) } == 0 {
        return false;
    }
    if msg.message == WM_KEYDOWN
        && msg.wParam == usize::from(VK_TAB)
        && let Some(editor) = unsafe { editor_ptr(hwnd).as_ref() }
    {
        editor.reveal_focus(hwnd);
    }
    true
}

#[allow(clippy::too_many_lines)]
unsafe extern "system" fn dialog_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if msg == WM_INITDIALOG {
        // SAFETY: Creation passes a live Rc pointer. The form retains one strong reference.
        unsafe {
            Rc::increment_strong_count(lparam as *const Editor);
            SetWindowLongPtrW(hwnd, DIALOG_USER, lparam);
        }
        return 1;
    }
    let pointer = editor_ptr(hwnd);
    if pointer.is_null() {
        return 0;
    }
    if msg == WM_NCDESTROY {
        // SAFETY: Clear the pointer before releasing the form's strong reference.
        unsafe {
            SetWindowLongPtrW(hwnd, DIALOG_USER, 0);
            drop(Rc::from_raw(pointer));
        }
        return 0;
    }
    let editor = unsafe { &*pointer };
    match msg {
        WM_SIZE => {
            editor.layout(hwnd);
            1
        }
        WM_MOUSEWHEEL | WM_VSCROLL => {
            editor.scroll(hwnd, msg, wparam);
            1
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEMOVE | WM_CAPTURECHANGED => {
            isize::from(editor.pointer_scroll(hwnd, msg, lparam))
        }
        WM_CTLCOLORDLG => editor.background.0 as isize,
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORSTATIC => {
            editor.control_colors(wparam as HDC, lparam as HWND, msg == WM_CTLCOLORSTATIC) as isize
        }
        WM_ERASEBKGND => 1,
        WM_PRINTCLIENT => {
            editor.paint_page(hwnd, wparam as HDC);
            1
        }
        WM_PAINT => {
            let mut paint: PAINTSTRUCT = unsafe { std::mem::zeroed() };
            let dc = unsafe { BeginPaint(hwnd, &raw mut paint) };
            if !dc.is_null() {
                editor.paint_page(hwnd, dc);
            }
            unsafe { EndPaint(hwnd, &raw const paint) };
            1
        }
        WM_MEASUREITEM => {
            // SAFETY: Windows supplies a writable measurement struct for the combo row.
            let item = unsafe { &mut *(lparam as *mut MEASUREITEMSTRUCT) };
            item.itemHeight = u32::try_from(map_units(hwnd, 0, 17).1).unwrap_or(26);
            1
        }
        WM_DRAWITEM => {
            // SAFETY: Windows keeps the item and device context alive through this call.
            editor.draw_control(hwnd, unsafe { &*(lparam as *const DRAWITEMSTRUCT) });
            1
        }
        WM_COMMAND if wparam >> 16 == 0 => {
            // SAFETY: Keep the context alive if the file picker closes this form.
            unsafe { Rc::increment_strong_count(pointer) };
            let context = unsafe { Rc::from_raw(pointer) };
            context.command(hwnd, u16::try_from(wparam & 0xFFFF).unwrap_or(0));
            if ptr::eq(editor_ptr(hwnd), context.as_ref()) {
                context.refresh_preview(hwnd);
            }
            1
        }
        WM_COMMAND
            if u32::try_from(wparam >> 16).is_ok_and(|code| {
                matches!(
                    code,
                    CBN_EDITCHANGE | CBN_SELCHANGE | EN_CHANGE | EN_SETFOCUS | EN_KILLFOCUS
                )
            }) =>
        {
            let id = u16::try_from(wparam & 0xFFFF).unwrap_or(0);
            let code = u32::try_from(wparam >> 16).unwrap_or(0);
            if code == EN_CHANGE && editor.error_id.get() == id {
                editor.error_id.set(0);
                status(hwnd, "");
            }
            match &editor.page {
                EditorPage::Background(draft) => {
                    draft.field_changed(hwnd, editor, id, code);
                }
                EditorPage::Clock(page) => {
                    if (COLOR..COLOR + 3).contains(&id) && code == EN_SETFOCUS {
                        page.select_line(hwnd, usize::from(id - COLOR));
                    }
                    if matches!(code, CBN_EDITCHANGE | CBN_SELCHANGE | EN_CHANGE) {
                        editor.refresh_preview(hwnd);
                    }
                }
            }
            1
        }
        WM_TIMER if wparam == PREVIEW_TIMER => {
            if let EditorPage::Clock(page) = &editor.page {
                let seconds = page.preview_prefs.borrow().show_seconds;
                unsafe { KillTimer(hwnd, PREVIEW_TIMER) };
                page.preview_seconds.set(None);
                page.sync_preview_timer(hwnd, seconds);
                if let Some(layout) = editor.layout.get() {
                    let bounds = scrolled(layout.preview, editor.scroll.get());
                    unsafe { InvalidateRect(hwnd, &raw const bounds, 0) };
                }
            }
            1
        }
        WM_CLOSE => {
            notify_owner(hwnd, false);
            1
        }
        _ => 0,
    }
}

#[allow(clippy::too_many_lines)]
fn create_clock_controls(hwnd: HWND, editor: &Editor, draft: &ClockDraft) -> bool {
    let label = |id, text, rect| editor.child(hwnd, id, "STATIC", text, 0, rect);
    let button = |id, text, rect| {
        editor.child(
            hwnd,
            id,
            "BUTTON",
            text,
            WS_TABSTOP | style(BS_OWNERDRAW),
            rect,
        )
    };
    let combo = |id, editable, rect| {
        let mode = if editable {
            CBS_DROPDOWN | CBS_AUTOHSCROLL
        } else {
            CBS_DROPDOWNLIST
        };
        editor.child(
            hwnd,
            id,
            "COMBOBOX",
            "",
            WS_TABSTOP
                | WS_VSCROLL
                | WS_CLIPCHILDREN
                | style(mode | CBS_OWNERDRAWFIXED | CBS_HASSTRINGS),
            rect,
        )
    };
    let mut handles = vec![
        label(TITLE, "Clock && date", [0, 2, 176, 20]),
        label(
            SUBTITLE,
            "Time zone, format, greeting, and typography",
            [0, 23, 210, 13],
        ),
        button(CANCEL, "Cancel", [204, 8, 64, 23]),
        button(SAVE, "Save changes", [274, 8, 82, 23]),
        button(SHOW_CLOCK, "Show clock on Home", [14, 142, 138, 20]),
        button(RESET, "Reset defaults", [0, 180, 96, 22]),
        label(SECTION_TITLE, "Time", [14, 10, 180, 15]),
        label(0, "Time zone", [14, 35, 76, 13]),
        combo(ZONE, false, [94, 31, 248, 150]),
        label(0, "Time format", [14, 61, 76, 13]),
        combo(FORMAT, false, [94, 57, 114, 70]),
        button(SECONDS, "Show seconds", [218, 57, 124, 20]),
        label(SECTION_TITLE, "Greeting and date", [14, 102, 190, 15]),
        button(SHOW_GREETING, "Greeting", [14, 123, 76, 20]),
        combo(GREETING, true, [94, 123, 248, 104]),
        button(SHOW_DATE, "Date", [14, 148, 76, 20]),
        combo(DATE, true, [94, 148, 248, 104]),
        label(
            SUBTITLE,
            "Fields: {weekday}  {month}  {day}  {year}  {mm}  {dd}",
            [94, 171, 248, 12],
        ),
        label(SECTION_TITLE, "Appearance", [14, 204, 190, 15]),
        label(SUBTITLE, "Line", [14, 224, 46, 12]),
        label(SUBTITLE, "Font family", [64, 224, 98, 12]),
        label(SUBTITLE, "Size", [216, 224, 38, 12]),
        label(SUBTITLE, "Color", [260, 224, 82, 12]),
        label(CLOCK_PALETTE_LABEL, "Palette for Time", [14, 316, 104, 13]),
    ];
    for (row, name) in [0_u16, 1, 2].into_iter().zip(CLOCK_LINE_NAMES) {
        let y = 240 + 24 * i32::from(row);
        handles.extend([
            label(0, name, [14, y + 4, 46, 13]),
            combo(FONT + row, false, [64, y, 98, 110]),
            button(IMPORT + row, "Import", [166, y, 44, 19]),
            editor.child(
                hwnd,
                SIZE + row,
                "EDIT",
                "",
                WS_TABSTOP | style(ES_NUMBER | ES_AUTOHSCROLL),
                [216, y, 38, 19],
            ),
            button(CLOCK_COLOR_CHIP + row, name, [260, y, 22, 19]),
            editor.child(
                hwnd,
                COLOR + row,
                "EDIT",
                "",
                WS_TABSTOP | style(ES_AUTOHSCROLL),
                [286, y, 56, 19],
            ),
        ]);
    }
    for (index, rgb) in (0_u16..).zip(CLOCK_PALETTE) {
        let swatch_label = format!("Use #{rgb:06X}");
        handles.push(editor.child(
            hwnd,
            CLOCK_PALETTE_CHIP + index,
            "BUTTON",
            &swatch_label,
            WS_TABSTOP | style(BS_OWNERDRAW),
            [124 + 27 * i32::from(index), 313, 22, 20],
        ));
    }
    handles.push(label(STATUS, "", [6, 342, 344, 14]));
    if handles.into_iter().any(HWND::is_null) {
        return false;
    }
    for zone in &draft.zones {
        add_item(
            hwnd,
            ZONE,
            if zone.is_empty() {
                "System time zone"
            } else {
                zone
            },
        );
    }
    for text in ["12-hour (AM/PM)", "24-hour"] {
        add_item(hwnd, FORMAT, text);
    }
    for text in GREETINGS {
        add_item(hwnd, GREETING, text);
    }
    for text in DATES {
        add_item(hwnd, DATE, text);
    }
    for id in [GREETING, DATE] {
        send(hwnd, id, CB_LIMITTEXT, 160, 0);
    }
    for font in &draft.fonts {
        add_font_items(hwnd, font);
    }
    for row in 0..3 {
        send(hwnd, SIZE + row, EM_SETLIMITTEXT, 2, 0);
        send(hwnd, COLOR + row, EM_SETLIMITTEXT, 7, 0);
    }
    true
}

fn style(flags: i32) -> u32 {
    u32::try_from(flags).unwrap_or(0)
}

fn client_rect(hwnd: HWND) -> RECT {
    let mut rect = unsafe { std::mem::zeroed() };
    // SAFETY: The output rectangle lives through the call.
    unsafe { GetClientRect(hwnd, &raw mut rect) };
    rect
}

fn map_units(hwnd: HWND, x: i32, y: i32) -> (i32, i32) {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: x,
        bottom: y,
    };
    unsafe { MapDialogRect(hwnd, &raw mut rect) };
    (rect.right, rect.bottom)
}

impl PageLayout {
    fn compute(hwnd: HWND, form_height: i32) -> Self {
        let viewport = client_rect(hwnd);
        let (max_width, header_height) = map_units(hwnd, PAGE_WIDTH, HEADER_HEIGHT);
        let (gap, top) = map_units(hwnd, 12, 10);
        let wide_min = map_units(hwnd, 456, 0).0;
        let preview_width = map_units(hwnd, PREVIEW_WIDTH, 0).0;
        let (_, form_height) = map_units(hwnd, 0, form_height);
        let width = max_width.min((viewport.right - gap * 2).max(1));
        let left = (viewport.right - width).max(0) / 2;
        let right = left + width;
        let header = RECT {
            left,
            top,
            right,
            bottom: top + header_height,
        };
        let wide = width >= wide_min;
        let preview_height = map_units(
            hwnd,
            0,
            if wide {
                PREVIEW_HEIGHT
            } else {
                COMPACT_PREVIEW_HEIGHT
            },
        )
        .1;
        let preview = RECT {
            left,
            top: header.bottom,
            right: if wide { left + preview_width } else { right },
            bottom: header.bottom + preview_height,
        };
        let form_top = if wide {
            preview.top
        } else {
            preview.bottom + map_units(hwnd, 0, 10).1
        };
        let form = RECT {
            left: if wide { preview.right + gap } else { left },
            top: form_top,
            right,
            bottom: form_top + form_height,
        };
        Self {
            header,
            preview,
            form,
            height: form.bottom + top,
            compact: !wide,
        }
    }

    fn position(
        self,
        hwnd: HWND,
        editor: &Editor,
        id: u16,
        region: Region,
        bounds: [i32; 4],
    ) -> RECT {
        let [left, mut top, width, height] = bounds;
        if matches!(region, Region::Header) {
            let h_pad = editor.px(8);
            let save_w = map_units(hwnd, 82, 0).0.max(editor.px(108));
            let cancel_w = map_units(hwnd, 64, 0).0.max(editor.px(72));
            let btn_top = self.header.top + map_units(hwnd, 0, 7).1;
            let btn_bot = btn_top + map_units(hwnd, 0, 23).1.max(editor.px(32));
            return match id {
                SAVE => RECT {
                    left: self.header.right - save_w,
                    top: btn_top,
                    right: self.header.right,
                    bottom: btn_bot,
                },
                CANCEL => RECT {
                    left: self.header.right - save_w - h_pad - cancel_w,
                    top: btn_top,
                    right: self.header.right - save_w - h_pad,
                    bottom: btn_bot,
                },
                _ => {
                    let y = self.header.top + map_units(hwnd, 0, top).1;
                    let text_right = (self.header.right - save_w - h_pad - cancel_w - h_pad)
                        .max(self.header.left + 40);
                    RECT {
                        left: self.header.left,
                        top: y,
                        right: text_right,
                        bottom: y + map_units(hwnd, 0, height).1,
                    }
                }
            };
        }
        let (rect, basis) = match region {
            Region::Header => (self.header, FORM_WIDTH),
            Region::Preview | Region::PreviewReset => (self.preview, PREVIEW_WIDTH),
            Region::Form => (self.form, FORM_WIDTH),
        };
        let w = rect.right - rect.left;
        let (w, x) = if self.compact && matches!(region, Region::Preview | Region::PreviewReset) {
            top = 109;
            let inset = map_units(hwnd, 14, 0).0;
            let reset_w = map_units(hwnd, 92, 0).0.max(editor.px(108));
            if matches!(region, Region::PreviewReset) {
                let right = rect.right - inset;
                return RECT {
                    left: right - reset_w,
                    top: rect.top + map_units(hwnd, 0, top).1,
                    right,
                    bottom: rect.top + map_units(hwnd, 0, top + height).1,
                };
            }
            let row_width = (w - inset * 2 - reset_w - editor.px(10)).max(1);
            (row_width * basis / width.max(1), rect.left + inset)
        } else {
            (w, rect.left + w * left / basis)
        };
        let y = rect.top + map_units(hwnd, 0, top).1;
        RECT {
            left: x,
            top: y,
            right: x + (w * width / basis).max(1),
            bottom: y + map_units(hwnd, 0, height).1,
        }
    }
}

fn scrolled(mut rect: RECT, offset: i32) -> RECT {
    rect.top -= offset;
    rect.bottom -= offset;
    rect
}

fn notify_owner(hwnd: HWND, save: bool) {
    // SAFETY: Only the current child handle is accepted by the owner. Posting lets
    // this callback return before the owner destroys the form.
    unsafe {
        PostMessageW(
            GetParent(hwnd),
            EDITOR_RESULT,
            usize::from(save),
            hwnd as LPARAM,
        )
    };
}

impl Editor {
    fn px(&self, logical: u32) -> i32 {
        i32::try_from(scale_px_for_dpi(logical, self.dpi)).unwrap_or(0)
    }

    fn control_colors(&self, dc: HDC, control: HWND, label: bool) -> HBRUSH {
        // SAFETY: The dialog supplies the live child HWND and its paint DC.
        unsafe {
            let id = u16::try_from(GetDlgCtrlID(control)).unwrap_or(0);
            let disabled = IsWindowEnabled(control) == 0;
            let parent = GetParent(control);
            let is_edit = self
                .controls
                .borrow()
                .iter()
                .any(|c| c.hwnd == control && c.kind == ControlKind::Edit)
                || (!parent.is_null()
                    && self
                        .controls
                        .borrow()
                        .iter()
                        .any(|c| c.hwnd == parent && c.kind == ControlKind::Combo));
            let text = if disabled {
                colors::TEXT_MUTED
            } else if id == STATUS {
                colors::DANGER_GHOST_TEXT
            } else if id == SUBTITLE {
                colors::TEXT_MUTED
            } else {
                colors::TEXT_PRIMARY
            };
            let (fill, brush) = if !label || is_edit {
                (colors::OMNIBOX_FILL, self.field.0)
            } else if id == STATUS {
                if read_edit_text(control).trim().is_empty() {
                    (colors::NATIVE_HOME_BG, self.background.0)
                } else {
                    (colors::DANGER_GHOST_BG, self.danger_bg.0)
                }
            } else if matches!(id, TITLE) || (id == SUBTITLE && is_header_subtitle(control)) {
                (colors::NATIVE_HOME_BG, self.background.0)
            } else {
                (colors::SURFACE_CARD, self.card.0)
            };
            SetBkMode(dc, i32::try_from(OPAQUE).unwrap_or(2));
            SetTextColor(dc, color_from_u32(text));
            SetBkColor(dc, color_from_u32(fill));
            brush
        }
    }
}

fn is_header_subtitle(control: HWND) -> bool {
    let parent = unsafe { GetParent(control) };
    let Some(editor) = (unsafe { editor_ptr(parent).as_ref() }) else {
        return false;
    };
    editor
        .controls
        .borrow()
        .iter()
        .any(|c| c.hwnd == control && matches!(c.region, Region::Header))
}

impl ClockPage {
    fn sync_preview_timer(&self, hwnd: HWND, seconds: bool) {
        if self.preview_seconds.get() == Some(seconds) {
            return;
        }
        // SAFETY: The live child owns this timer on the UI thread.
        unsafe { KillTimer(hwnd, PREVIEW_TIMER) };
        self.preview_seconds.set(None);
        if unsafe { SetTimer(hwnd, PREVIEW_TIMER, tick_delay(seconds), None) } != 0 {
            self.preview_seconds.set(Some(seconds));
        }
    }

    fn select_line(&self, hwnd: HWND, line: usize) {
        if !Self::line_enabled(hwnd, line) {
            return;
        }
        self.selected_line.set(line);
        set_text(
            hwnd,
            CLOCK_PALETTE_LABEL,
            &format!("Palette for {}", CLOCK_LINE_NAMES[line]),
        );
        unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
    }

    fn line_enabled(hwnd: HWND, line: usize) -> bool {
        match line {
            0 => true,
            1 => checked(hwnd, SHOW_GREETING),
            2 => checked(hwnd, SHOW_DATE),
            _ => false,
        }
    }

    fn sync_fields(&self, hwnd: HWND) {
        let greeting_on = checked(hwnd, SHOW_GREETING);
        let date_on = checked(hwnd, SHOW_DATE);
        for id in [
            GREETING,
            FONT + 1,
            IMPORT + 1,
            SIZE + 1,
            COLOR + 1,
            CLOCK_COLOR_CHIP + 1,
        ] {
            enable(hwnd, id, greeting_on);
        }
        for id in [
            DATE,
            FONT + 2,
            IMPORT + 2,
            SIZE + 2,
            COLOR + 2,
            CLOCK_COLOR_CHIP + 2,
        ] {
            enable(hwnd, id, date_on);
        }
        if !Self::line_enabled(hwnd, self.selected_line.get()) {
            self.select_line(hwnd, 0);
        }
    }
}

impl Editor {
    fn refresh_preview(&self, hwnd: HWND) {
        let EditorPage::Clock(page) = &self.page else {
            return;
        };
        let Ok(draft) = page.draft.try_borrow() else {
            return;
        };
        let Ok(prefs) = draft.read_prefs(hwnd) else {
            return;
        };
        page.sync_preview_timer(hwnd, prefs.show_seconds);
        if *page.preview_prefs.borrow() != prefs {
            page.preview_prefs.replace(prefs);
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
        }
    }

    fn edit_frame_rect(&self, hwnd: HWND, id: u16) -> Option<RECT> {
        let layout = self.layout.get()?;
        let ctrl = self
            .controls
            .borrow()
            .iter()
            .copied()
            .find(|c| c.id == id)?;
        Some(scrolled(
            layout.position(hwnd, self, ctrl.id, ctrl.region, ctrl.bounds),
            self.scroll.get(),
        ))
    }

    #[allow(clippy::too_many_lines)]
    fn paint_page(&self, hwnd: HWND, dc: HDC) {
        let client = client_rect(hwnd);
        let w = (client.right - client.left).max(1);
        let h = (client.bottom - client.top).max(1);
        let (mem_dc, bmp, old_bmp, target_dc) = unsafe {
            let mdc = CreateCompatibleDC(dc);
            let bmp = if mdc.is_null() {
                ptr::null_mut()
            } else {
                CreateCompatibleBitmap(dc, w, h)
            };
            if !mdc.is_null() && !bmp.is_null() {
                let old = SelectObject(mdc, bmp.cast());
                (mdc, bmp, old, mdc)
            } else {
                if !bmp.is_null() {
                    DeleteObject(bmp.cast());
                }
                if !mdc.is_null() {
                    DeleteDC(mdc);
                }
                (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), dc)
            }
        };

        unsafe { FillRect(target_dc, &raw const client, self.background.0) };
        if let Some(layout) = self.layout.get() {
            let scroll = self.scroll.get();
            let corner = self.px(12);
            // Header hairline divider.
            let div_y = layout.header.bottom - self.px(4) - scroll;
            if div_y >= 0 && div_y < client.bottom {
                let div = RECT {
                    left: layout.header.left,
                    top: div_y,
                    right: layout.header.right,
                    bottom: div_y + 1,
                };
                unsafe { FillRect(target_dc, &raw const div, self.border.0) };
            }
            match &self.page {
                EditorPage::Clock(page) => {
                    self.paint_clock_page(hwnd, target_dc, page, layout, corner);
                }
                EditorPage::Background(draft) => {
                    draft.paint_page(hwnd, target_dc, self, layout, corner);
                }
            }
            // Paint rounded Obsidian frames around all EDIT controls.
            let edit_radius = self.px(8);
            for ctrl in self.controls.borrow().iter() {
                if ctrl.kind != ControlKind::Edit {
                    continue;
                }
                let frame = scrolled(
                    layout.position(hwnd, self, ctrl.id, ctrl.region, ctrl.bounds),
                    scroll,
                );
                if frame.bottom <= 0 || frame.top >= client.bottom {
                    continue;
                }
                let enabled = unsafe { IsWindowEnabled(ctrl.hwnd) != 0 };
                let pen = if self.error_id.get() == ctrl.id {
                    self.error_pen
                } else if !enabled {
                    self.subtle_pen
                } else if self.focused_id.get() == ctrl.id {
                    self.accent_pen
                } else if self.hovered_id.get() == ctrl.id {
                    self.hover_pen
                } else {
                    self.border_pen
                };
                rounded(target_dc, frame, self.field.0, pen, edit_radius);
            }
            // Paint styled error banner behind STATUS when non-empty.
            if !text(hwnd, STATUS).trim().is_empty()
                && let Some(status_ctrl) = self.controls.borrow().iter().find(|c| c.id == STATUS)
            {
                let mut srect = scrolled(
                    layout.position(
                        hwnd,
                        self,
                        status_ctrl.id,
                        status_ctrl.region,
                        status_ctrl.bounds,
                    ),
                    scroll,
                );
                srect.left -= self.px(4);
                srect.right += self.px(4);
                srect.top -= self.px(3);
                srect.bottom += self.px(3);
                rounded(
                    target_dc,
                    srect,
                    self.danger_bg.0,
                    self.danger_pen,
                    self.px(7),
                );
            }
            if let Some(bar) = self.scroll_bar(hwnd) {
                let thumb = bar.thumb(scroll);
                let brush = if self.scroll_grab.get().is_some() {
                    self.accent.0
                } else {
                    self.selected.0
                };
                rounded(target_dc, thumb, brush, self.border_pen, self.px(6));
            }
        }

        if !mem_dc.is_null() {
            unsafe {
                BitBlt(dc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
                SelectObject(mem_dc, old_bmp);
                DeleteObject(bmp.cast());
                DeleteDC(mem_dc);
            }
        }
    }

    fn paint_clock_page(
        &self,
        hwnd: HWND,
        dc: HDC,
        page: &ClockPage,
        layout: PageLayout,
        corner: i32,
    ) {
        let scroll = self.scroll.get();
        for (top, height) in [(0, 84), (92, 94), (194, 142)] {
            let card = scrolled(
                layout.position(hwnd, self, 0, Region::Form, [0, top, FORM_WIDTH, height]),
                scroll,
            );
            rounded(dc, card, self.card.0, self.border_pen, corner);
        }
        // Subtle divider above palette bar inside Appearance card.
        let pal_div = scrolled(
            layout.position(hwnd, self, 0, Region::Form, [14, 307, FORM_WIDTH - 28, 1]),
            scroll,
        );
        let pal_line = RECT {
            left: pal_div.left,
            top: pal_div.top,
            right: pal_div.right,
            bottom: pal_div.top + 1,
        };
        unsafe { FillRect(dc, &raw const pal_line, self.border.0) };

        let preview = scrolled(layout.preview, scroll);
        if preview.bottom > 0 && preview.top < client_rect(hwnd).bottom {
            self.paint_preview(hwnd, dc, page, preview, corner);
        }
    }

    fn paint_preview(&self, hwnd: HWND, dc: HDC, page: &ClockPage, rect: RECT, corner: i32) {
        let prefs = page.preview_prefs.borrow();
        let visible = checked(hwnd, SHOW_CLOCK);
        rounded(dc, rect, self.card.0, self.border_pen, corner);
        preview_gradient(dc, rect, corner);
        let hollow =
            unsafe { GetStockObject(windows_sys::Win32::Graphics::Gdi::NULL_BRUSH) }.cast();
        rounded(dc, rect, hollow, self.border_pen, corner);

        let (inset, heading_top) = map_units(hwnd, 14, 11);
        let badge_w = self.px(56);
        let old = if self.section_font.is_null() {
            ptr::null_mut()
        } else {
            unsafe { SelectObject(dc, self.section_font.cast()) }
        };
        draw_text_rect(
            dc,
            "Home preview",
            rect.left + inset,
            rect.top + heading_top,
            rect.right - inset - badge_w - self.px(6),
            rect.top + map_units(hwnd, 0, 27).1,
            color_from_u32(colors::TEXT_PRIMARY),
            0x0000_8824,
        );
        // Right-aligned live status pill ("Visible" vs "Hidden").
        let pill = RECT {
            left: rect.right - inset - badge_w,
            top: rect.top + heading_top,
            right: rect.right - inset,
            bottom: rect.top + heading_top + self.px(19),
        };
        rounded(
            dc,
            pill,
            if visible {
                self.selected_card.0
            } else {
                self.field.0
            },
            if visible {
                self.accent_pen
            } else {
                self.border_pen
            },
            self.px(9),
        );
        if !self.subtitle_font.is_null() {
            unsafe { SelectObject(dc, self.subtitle_font.cast()) };
        }
        draw_text_rect(
            dc,
            if visible { "Visible" } else { "Hidden" },
            pill.left,
            pill.top,
            pill.right,
            pill.bottom,
            color_from_u32(if visible {
                colors::TEXT_PRIMARY
            } else {
                colors::TEXT_MUTED
            }),
            0x0000_8825,
        );
        if !old.is_null() {
            unsafe { SelectObject(dc, old) };
        }

        let divider = rect.bottom - map_units(hwnd, 0, 36).1;
        let line = RECT {
            left: rect.left + inset,
            right: rect.right - inset,
            top: divider,
            bottom: divider + 1,
        };
        unsafe { FillRect(dc, &raw const line, self.border.0) };

        let top = rect.top + map_units(hwnd, 0, 32).1;
        let bottom = divider - map_units(hwnd, 0, 8).1;
        let logical_height: u32 = prefs.line_heights().into_iter().sum();
        let available = u32::try_from((bottom - top).max(1)).unwrap_or(1);
        let dpi = self
            .dpi
            .min((available * 96 / logical_height.max(1)).max(1));
        let scaled_height = prefs
            .line_heights()
            .into_iter()
            .map(|h| scale_px_for_dpi(h, dpi))
            .sum::<u32>();
        let clock = RECT {
            left: rect.left + inset,
            right: rect.right - inset,
            top: top + i32::try_from(available.saturating_sub(scaled_height) / 2).unwrap_or(0),
            bottom,
        };
        let saved = unsafe { SaveDC(dc) };
        if saved != 0 {
            unsafe { IntersectClipRect(dc, clock.left, top, clock.right, bottom) };
            paint_clock(dc, &prefs, &mut page.preview_clock.borrow_mut(), clock, dpi);
            unsafe { RestoreDC(dc, saved) };
        }
    }

    fn child(
        &self,
        hwnd: HWND,
        id: u16,
        class: &str,
        text: &str,
        flags: u32,
        bounds: [i32; 4],
    ) -> HWND {
        let wide_class = to_wide_null(class);
        let wide_text = to_wide_null(text);
        let [left, top, width, height] = bounds;
        let (x, y) = map_units(hwnd, left, top);
        let (w, h) = map_units(hwnd, width, height);
        // SAFETY: The control belongs to the form and strings are live during creation.
        let child = unsafe {
            CreateWindowExW(
                0,
                wide_class.as_ptr(),
                wide_text.as_ptr(),
                WS_CHILD | WS_VISIBLE | flags,
                x,
                y,
                w,
                h,
                hwnd,
                usize::from(id) as _,
                GetModuleHandleW(ptr::null()),
                ptr::null(),
            )
        };
        if child.is_null() {
            return child;
        }
        let kind = match class {
            "BUTTON" => ControlKind::Button,
            "COMBOBOX" => ControlKind::Combo,
            "EDIT" => ControlKind::Edit,
            _ => ControlKind::Static,
        };
        let region = match id {
            TITLE | CANCEL | SAVE => Region::Header,
            SUBTITLE if bounds[1] < 30 => Region::Header,
            SHOW_CLOCK => Region::Preview,
            RESET => Region::PreviewReset,
            _ => Region::Form,
        };
        self.controls.borrow_mut().push(Control {
            id,
            hwnd: child,
            kind,
            region,
            bounds,
        });
        let dark = to_wide_null("DarkMode_Explorer");
        unsafe {
            let font = match id {
                TITLE if !self.title_font.is_null() => self.title_font as usize,
                SECTION_TITLE if !self.section_font.is_null() => self.section_font as usize,
                SUBTITLE if !self.subtitle_font.is_null() => self.subtitle_font as usize,
                _ if !self.label_font.is_null() => self.label_font as usize,
                _ => usize::try_from(SendMessageW(hwnd, WM_GETFONT, 0, 0)).unwrap_or(0),
            };
            SendMessageW(child, WM_SETFONT, font, 0);
            SetWindowTheme(child, dark.as_ptr(), ptr::null());
            if matches!(
                kind,
                ControlKind::Button | ControlKind::Combo | ControlKind::Edit
            ) {
                SetWindowSubclass(child, Some(control_proc), 1, usize::from(id));
            }
            if kind == ControlKind::Edit {
                SendMessageW(child, EM_SETMARGINS, 3, (4 << 16) | 4);
            }
        }
        child
    }

    fn layout(&self, hwnd: HWND) {
        let rect = client_rect(hwnd);
        let height = match self.page {
            EditorPage::Clock(_) => FORM_HEIGHT,
            EditorPage::Background(_) => background::FORM_HEIGHT,
        };
        let layout = PageLayout::compute(hwnd, height);
        let scroll = self
            .scroll
            .get()
            .clamp(0, (layout.height - rect.bottom).max(0));
        self.scroll.set(scroll);
        self.layout.set(Some(layout));

        let controls = self.controls.borrow();
        let edit_pad_x = self.px(5);
        let edit_text_h = self.px(16);
        let mut defer = unsafe { BeginDeferWindowPos(i32::try_from(controls.len()).unwrap_or(16)) };
        for control in controls.iter() {
            let mut r = scrolled(
                layout.position(hwnd, self, control.id, control.region, control.bounds),
                scroll,
            );
            if control.kind == ControlKind::Edit {
                let outer_h = (r.bottom - r.top).max(edit_text_h);
                let inner_h = edit_text_h.min(outer_h);
                let dy = (outer_h - inner_h) / 2;
                r.left += edit_pad_x;
                r.right = (r.right - edit_pad_x).max(r.left + 8);
                r.top += dy;
                r.bottom = r.top + inner_h;
            }
            let cw = (r.right - r.left).max(1);
            let ch = (r.bottom - r.top).max(1);
            if !defer.is_null() {
                defer = unsafe {
                    DeferWindowPos(
                        defer,
                        control.hwnd,
                        ptr::null_mut(),
                        r.left,
                        r.top,
                        cw,
                        ch,
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS | SWP_NOREDRAW,
                    )
                };
            }
            if defer.is_null() {
                unsafe { MoveWindow(control.hwnd, r.left, r.top, cw, ch, 0) };
            }
        }
        if !defer.is_null() {
            unsafe { EndDeferWindowPos(defer) };
        }
        redraw_all(hwnd);
    }

    fn scroll(&self, hwnd: HWND, message: u32, wparam: WPARAM) {
        let page = client_rect(hwnd).bottom;
        let current = self.scroll.get();
        let request = if message == WM_MOUSEWHEEL {
            let delta = u16::try_from((wparam >> 16) & 0xFFFF).unwrap_or(0);
            current - i32::from(i16::from_ne_bytes(delta.to_ne_bytes())) / 3
        } else {
            match i32::try_from(wparam & 0xFFFF).unwrap_or(-1) {
                SB_LINEUP => current - self.px(24),
                SB_LINEDOWN => current + self.px(24),
                SB_PAGEUP => current - page,
                SB_PAGEDOWN => current + page,
                SB_TOP => 0,
                SB_BOTTOM => self.layout.get().map_or(current, |layout| layout.height),
                _ => current,
            }
        };
        self.scroll_to(hwnd, request);
    }

    fn scroll_to(&self, hwnd: HWND, desired: i32) {
        let height = self.layout.get().map_or(0, |layout| layout.height);
        let next = desired.clamp(0, (height - client_rect(hwnd).bottom).max(0));
        if self.scroll.replace(next) != next {
            self.layout(hwnd);
        }
    }

    fn scroll_bar(&self, hwnd: HWND) -> Option<Scrollbar> {
        let client = client_rect(hwnd);
        let height = self.layout.get()?.height;
        let maximum = height - client.bottom;
        let pad = self.px(8);
        let track_height = client.bottom - pad * 2;
        let min_thumb = self.px(24);
        if maximum <= 0 || track_height <= min_thumb {
            return None;
        }
        let thumb_height =
            (track_height * client.bottom / height).clamp(min_thumb, track_height - 1);
        Some(Scrollbar {
            right: client.right - self.px(7),
            width: self.px(6),
            track_top: pad,
            thumb_height,
            travel: track_height - thumb_height,
            maximum,
        })
    }

    fn pointer_scroll(&self, hwnd: HWND, message: u32, lparam: LPARAM) -> bool {
        if matches!(message, WM_LBUTTONUP | WM_CAPTURECHANGED) {
            if self.scroll_grab.take().is_none() {
                return false;
            }
            if message == WM_LBUTTONUP && unsafe { GetCapture() } == hwnd {
                unsafe { ReleaseCapture() };
            }
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
            return true;
        }
        let Some(bar) = self.scroll_bar(hwnd) else {
            return false;
        };
        let x = crate::platform::win32::unpack_signed_coord(lparam);
        let y = crate::platform::win32::unpack_signed_coord(lparam >> 16);
        if message == WM_LBUTTONDOWN {
            if x < bar.right - self.px(14) {
                return false;
            }
            let thumb = bar.thumb(self.scroll.get());
            let grab = if (thumb.top..thumb.bottom).contains(&y) {
                y - thumb.top
            } else {
                bar.thumb_height / 2
            };
            self.scroll_grab.set(Some(grab));
            // SAFETY: The form owns the pointer gesture through release or capture change.
            unsafe { SetCapture(hwnd) };
        }
        let Some(grab) = self.scroll_grab.get() else {
            return false;
        };
        let offset = (y - grab - bar.track_top).clamp(0, bar.travel);
        self.scroll_to(hwnd, offset * bar.maximum / bar.travel);
        true
    }

    fn reveal_focus(&self, hwnd: HWND) {
        let focus = unsafe { GetFocus() };
        let control =
            self.controls.borrow().iter().copied().find(|control| {
                focus == control.hwnd || unsafe { IsChild(control.hwnd, focus) != 0 }
            });
        let (Some(control), Some(layout)) = (control, self.layout.get()) else {
            return;
        };
        let rect = layout.position(hwnd, self, control.id, control.region, control.bounds);
        let bottom = rect.top + map_units(hwnd, 0, 24).1;
        let current = self.scroll.get();
        let page = client_rect(hwnd).bottom;
        if rect.top < current {
            self.scroll_to(hwnd, rect.top.saturating_sub(self.px(8)));
        } else if bottom > current + page {
            self.scroll_to(hwnd, bottom - page + self.px(8));
        }
    }

    fn command(&self, hwnd: HWND, id: u16) {
        let page = match &self.page {
            EditorPage::Background(draft) => {
                draft.command(hwnd, self, id);
                return;
            }
            EditorPage::Clock(page) => page,
        };
        match id {
            SAVE => {
                self.error_id.set(0);
                status(hwnd, "");
                let mut draft = page.draft.borrow_mut();
                match draft.save_controls(hwnd) {
                    Ok(()) => notify_owner(hwnd, true),
                    Err((control, message)) => {
                        self.error_id.set(control);
                        status(hwnd, message);
                        unsafe { SetFocus(GetDlgItem(hwnd, i32::from(control))) };
                        self.reveal_focus(hwnd);
                    }
                }
            }
            CANCEL => notify_owner(hwnd, false),
            RESET => {
                self.error_id.set(0);
                {
                    let mut draft = page.draft.borrow_mut();
                    draft.visible = checked(hwnd, SHOW_CLOCK);
                    draft.prefs = HomeClockPrefs::default();
                    draft.load_controls(hwnd);
                }
                page.sync_fields(hwnd);
                page.select_line(hwnd, 0);
                status(hwnd, "");
            }
            _ if CHECKBOXES.contains(&id) => {
                set_checked(hwnd, id, !checked(hwnd, id));
                if matches!(id, SHOW_GREETING | SHOW_DATE) {
                    page.sync_fields(hwnd);
                }
                redraw_all(hwnd);
            }
            _ if (CLOCK_COLOR_CHIP..CLOCK_COLOR_CHIP + 3).contains(&id) => {
                let line = usize::from(id - CLOCK_COLOR_CHIP);
                page.select_line(hwnd, line);
                unsafe { SetFocus(GetDlgItem(hwnd, i32::from(COLOR + (id - CLOCK_COLOR_CHIP)))) };
            }
            _ if (CLOCK_PALETTE_CHIP..CLOCK_PALETTE_CHIP + 8).contains(&id) => {
                let line = page.selected_line.get();
                if ClockPage::line_enabled(hwnd, line) {
                    let rgb = CLOCK_PALETTE[usize::from(id - CLOCK_PALETTE_CHIP)];
                    let color_id = COLOR + u16::try_from(line).unwrap_or(0);
                    set_text(hwnd, color_id, &format!("#{rgb:06X}"));
                    if self.error_id.get() == color_id {
                        self.error_id.set(0);
                        status(hwnd, "");
                    }
                }
            }
            _ if (IMPORT..IMPORT + 3).contains(&id) => {
                let Some(path) = pick_home_file(
                    unsafe { GetParent(hwnd) },
                    "Import a clock font",
                    "Font files (*.ttf;*.otf)\0*.ttf;*.otf\0\0",
                ) else {
                    return;
                };
                // The common picker runs a nested Windows loop. The form can close during it.
                if ptr::eq(editor_ptr(hwnd), self) {
                    page.draft
                        .borrow_mut()
                        .import_font(hwnd, id - IMPORT, &path);
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_lines)]
    fn draw_control(&self, hwnd: HWND, item: &DRAWITEMSTRUCT) {
        let dc = item.hDC;
        let mut rect = item.rcItem;
        let selected = item.itemState & ODS_SELECTED != 0;
        let focused = item.itemState & ODS_FOCUS != 0;
        let disabled = item.itemState & ODS_DISABLED != 0;
        let id = u16::try_from(item.CtlID).unwrap_or(0);
        let hovered = !disabled && self.hovered_id.get() == id;
        unsafe { SetBkMode(dc, i32::try_from(TRANSPARENT).unwrap_or(1)) };
        match item.CtlType {
            ODT_BUTTON => {
                if let EditorPage::Background(draft) = &self.page
                    && draft.draw_button(self, item, id, hovered)
                {
                    return;
                }
                // Clock color chips and clock palette swatches.
                if (CLOCK_COLOR_CHIP..CLOCK_COLOR_CHIP + 3).contains(&id)
                    || (CLOCK_PALETTE_CHIP..CLOCK_PALETTE_CHIP + 8).contains(&id)
                {
                    if let EditorPage::Clock(page) = &self.page {
                        self.draw_clock_chip(page, item, id, hovered, focused, disabled);
                        return;
                    }
                }
                let is_check = CHECKBOXES.contains(&id) || id == background::MIDDLE;
                let compact = self.layout.get().is_some_and(|l| l.compact);
                let surround = if matches!(id, SAVE | CANCEL) || (id == RESET && !compact) {
                    self.background.0
                } else {
                    self.card.0
                };
                if is_check {
                    unsafe { FillRect(dc, &raw const rect, self.card.0) };
                    if hovered {
                        rounded(dc, rect, self.row_hover.0, self.subtle_pen, self.px(7));
                    }
                    let box_size = self.px(15);
                    let cy = (rect.top + rect.bottom) / 2;
                    let tick = RECT {
                        left: rect.left + self.px(4),
                        right: rect.left + self.px(4) + box_size,
                        top: cy - box_size / 2,
                        bottom: cy + (box_size - box_size / 2),
                    };
                    let on = checked(hwnd, id);
                    let (fill, pen) = if disabled {
                        (self.field.0, self.subtle_pen)
                    } else if on {
                        (self.accent.0, self.accent_pen)
                    } else if focused {
                        (self.field.0, self.accent_pen)
                    } else if hovered {
                        (self.field.0, self.hover_pen)
                    } else {
                        (self.field.0, self.border_pen)
                    };
                    rounded(dc, tick, fill, pen, self.px(5));
                    if on {
                        draw_text_rect(
                            dc,
                            "✓",
                            tick.left,
                            tick.top,
                            tick.right,
                            tick.bottom,
                            color_from_u32(if disabled {
                                colors::TEXT_MUTED
                            } else {
                                colors::WHITE
                            }),
                            0x0000_8825,
                        );
                    }
                    rect.left += self.px(25);
                    let flags = 0x0000_8824;
                    draw_text_rect(
                        dc,
                        &read_edit_text(item.hwndItem),
                        rect.left,
                        rect.top,
                        rect.right,
                        rect.bottom,
                        color_from_u32(if disabled {
                            colors::TEXT_MUTED
                        } else {
                            colors::TEXT_PRIMARY
                        }),
                        flags,
                    );
                    return;
                }

                unsafe { FillRect(dc, &raw const rect, surround) };
                let radius = if matches!(id, SAVE | CANCEL | RESET) {
                    rect.bottom - rect.top
                } else {
                    self.px(9)
                };
                let brush = if id == SAVE {
                    if hovered || selected {
                        self.primary_btn_hover.0
                    } else {
                        self.primary_btn.0
                    }
                } else if selected {
                    self.selected.0
                } else if hovered {
                    self.button_hover.0
                } else {
                    self.button.0
                };
                let pen = if id == SAVE {
                    if focused {
                        self.accent_pen
                    } else {
                        self.border_pen
                    }
                } else if focused {
                    self.accent_pen
                } else if hovered {
                    self.hover_pen
                } else {
                    self.border_pen
                };
                rounded(dc, rect, brush, pen, radius);
                draw_text_rect(
                    dc,
                    &read_edit_text(item.hwndItem),
                    rect.left + self.px(4),
                    rect.top,
                    rect.right - self.px(4),
                    rect.bottom,
                    color_from_u32(if disabled {
                        colors::TEXT_MUTED
                    } else {
                        button_text_color(id)
                    }),
                    0x0000_8825,
                );
            }
            ODT_COMBOBOX => self.draw_option(hwnd, item, selected),
            _ => {}
        }
    }

    fn draw_clock_chip(
        &self,
        page: &ClockPage,
        item: &DRAWITEMSTRUCT,
        id: u16,
        hovered: bool,
        focused: bool,
        disabled: bool,
    ) {
        let mut rect = item.rcItem;
        unsafe { FillRect(item.hDC, &raw const rect, self.card.0) };
        let pad_x = self.px(2);
        let pad_y = self.px(2);
        rect.left += pad_x;
        rect.top += pad_y;
        rect.right -= pad_x;
        rect.bottom -= pad_y;

        let (color, is_selected_line) = if (CLOCK_COLOR_CHIP..CLOCK_COLOR_CHIP + 3).contains(&id) {
            let line = usize::from(id - CLOCK_COLOR_CHIP);
            let c = page.preview_prefs.borrow().styles()[line].color;
            (c, line == page.selected_line.get())
        } else {
            let idx = usize::from(id - CLOCK_PALETTE_CHIP);
            (CLOCK_PALETTE[idx], false)
        };
        let display_col = if disabled {
            crate::motion::lerp_rgb(color, colors::SURFACE_CARD, 0.65)
        } else {
            color
        };
        let pen = if is_selected_line || focused {
            self.accent_pen
        } else if hovered {
            self.hover_pen
        } else {
            self.border_pen
        };
        unsafe { SetDCBrushColor(item.hDC, color_from_u32(display_col)) };
        rounded(
            item.hDC,
            rect,
            unsafe { GetStockObject(DC_BRUSH) }.cast(),
            pen,
            self.px(8),
        );
    }

    fn draw_option(&self, hwnd: HWND, item: &DRAWITEMSTRUCT, selected: bool) {
        let rect = item.rcItem;
        let brush = if selected {
            self.selected.0
        } else {
            self.field.0
        };
        unsafe { FillRect(item.hDC, &raw const rect, brush) };
        let id = u16::try_from(item.CtlID).unwrap_or(0);
        if item.itemID != u32::MAX
            && let Some(text) = combo_text(hwnd, id, item.itemID as usize)
        {
            draw_text_rect(
                item.hDC,
                &text,
                rect.left + self.px(7),
                rect.top,
                rect.right - self.px(5),
                rect.bottom,
                color_from_u32(colors::TEXT_PRIMARY),
                0x0000_8824,
            );
        }
    }
}

struct Scrollbar {
    right: i32,
    width: i32,
    track_top: i32,
    thumb_height: i32,
    travel: i32,
    maximum: i32,
}

impl Scrollbar {
    fn thumb(&self, scroll: i32) -> RECT {
        let top = self.track_top + scroll * self.travel / self.maximum;
        RECT {
            left: self.right - self.width,
            top,
            right: self.right,
            bottom: top + self.thumb_height,
        }
    }
}

fn rounded(dc: HDC, bounds: RECT, brush: HBRUSH, pen: HPEN, diameter: i32) {
    // SAFETY: Both objects live through the draw and are restored before returning.
    unsafe {
        let old_brush = SelectObject(dc, brush.cast());
        let old_pen = SelectObject(dc, pen.cast());
        RoundRect(
            dc,
            bounds.left,
            bounds.top,
            bounds.right,
            bounds.bottom,
            diameter,
            diameter,
        );
        if !old_pen.is_null() {
            SelectObject(dc, old_pen);
        }
        if !old_brush.is_null() {
            SelectObject(dc, old_brush);
        }
    }
}

fn preview_gradient(dc: HDC, bounds: RECT, corner: i32) {
    let saved = unsafe { SaveDC(dc) };
    if saved == 0 {
        return;
    }
    // SAFETY: The region and gradient data are local to this synchronous GDI draw.
    unsafe {
        let mut pts = [
            windows_sys::Win32::Foundation::POINT {
                x: bounds.left,
                y: bounds.top,
            },
            windows_sys::Win32::Foundation::POINT {
                x: bounds.right,
                y: bounds.bottom,
            },
        ];
        LPtoDP(dc, pts.as_mut_ptr(), 2);
        let region = CreateRoundRectRgn(pts[0].x, pts[0].y, pts[1].x, pts[1].y, corner, corner);
        if !region.is_null() {
            ExtSelectClipRgn(dc, region, RGN_AND);
            let vertex = |x, y, rgb: u32| TRIVERTEX {
                x,
                y,
                Red: u16::try_from((rgb >> 8) & 0xFF00).unwrap_or(0),
                Green: u16::try_from(rgb & 0xFF00).unwrap_or(0),
                Blue: u16::try_from((rgb & 0xFF) << 8).unwrap_or(0),
                Alpha: 0,
            };
            let stops = [
                vertex(bounds.left, bounds.top, 0x1C_20_37),
                vertex(bounds.right, bounds.bottom, colors::SURFACE_CARD),
            ];
            let mesh = GRADIENT_RECT {
                UpperLeft: 0,
                LowerRight: 1,
            };
            GradientFill(
                dc,
                stops.as_ptr(),
                2,
                (&raw const mesh).cast(),
                1,
                GRADIENT_FILL_RECT_V,
            );
            DeleteObject(region.cast());
        }
        RestoreDC(dc, saved);
    }
}

fn combo_text(hwnd: HWND, id: u16, index: usize) -> Option<String> {
    let len = usize::try_from(send(hwnd, id, CB_GETLBTEXTLEN, index, 0)).ok()?;
    let mut wide = vec![0_u16; len + 1];
    send(hwnd, id, CB_GETLBTEXT, index, wide.as_mut_ptr() as LPARAM);
    Some(wide_string(&wide))
}

fn clear_text_selections(hwnd: HWND) {
    for id in [GREETING, DATE] {
        send(hwnd, id, CB_SETEDITSEL, 0, -1);
        // SAFETY: The combo owns its embedded EDIT and the output struct lives through the call.
        unsafe {
            let combo = GetDlgItem(hwnd, i32::from(id));
            let mut info: COMBOBOXINFO = std::mem::zeroed();
            info.cbSize = u32::try_from(std::mem::size_of::<COMBOBOXINFO>()).unwrap_or(0);
            if GetComboBoxInfo(combo, &raw mut info) != 0 {
                SendMessageW(info.hwndItem, EM_SETSEL, 0, 0);
                SendMessageW(info.hwndItem, EM_SETMARGINS, 3, (5 << 16) | 5);
            }
        }
    }
}

#[allow(clippy::too_many_lines)]
unsafe extern "system" fn control_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass: usize,
    item: usize,
) -> isize {
    let parent = unsafe { GetParent(hwnd) };
    let editor = unsafe { editor_ptr(parent).as_ref() };
    let id = u16::try_from(item).unwrap_or(0);
    if let Some(editor) = editor {
        let is_button = editor
            .controls
            .borrow()
            .iter()
            .any(|c| c.id == id && c.kind == ControlKind::Button);
        let is_combo = editor
            .controls
            .borrow()
            .iter()
            .any(|c| c.id == id && c.kind == ControlKind::Combo);
        let is_edit = editor
            .controls
            .borrow()
            .iter()
            .any(|c| c.id == id && c.kind == ControlKind::Edit);
        match message {
            WM_MOUSEMOVE => {
                if editor.hovered_id.replace(id) != id {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: u32::try_from(std::mem::size_of::<TRACKMOUSEEVENT>()).unwrap_or(24),
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe { TrackMouseEvent(&raw mut tme) };
                    if is_edit {
                        if let Some(mut r) = editor.edit_frame_rect(parent, id) {
                            r.left -= 2;
                            r.top -= 2;
                            r.right += 2;
                            r.bottom += 2;
                            unsafe { InvalidateRect(parent, &raw const r, 0) };
                        }
                    } else {
                        unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
                    }
                }
            }
            WM_MOUSELEAVE => {
                if editor.hovered_id.get() == id {
                    editor.hovered_id.set(0);
                    if is_edit {
                        if let Some(mut r) = editor.edit_frame_rect(parent, id) {
                            r.left -= 2;
                            r.top -= 2;
                            r.right += 2;
                            r.bottom += 2;
                            unsafe { InvalidateRect(parent, &raw const r, 0) };
                        }
                    } else {
                        unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
                    }
                }
            }
            WM_SETFOCUS if is_edit => {
                editor.focused_id.set(id);
                if let Some(mut r) = editor.edit_frame_rect(parent, id) {
                    r.left -= 2;
                    r.top -= 2;
                    r.right += 2;
                    r.bottom += 2;
                    unsafe { InvalidateRect(parent, &raw const r, 0) };
                }
            }
            WM_KILLFOCUS if is_edit => {
                if editor.focused_id.get() == id {
                    editor.focused_id.set(0);
                    if let Some(mut r) = editor.edit_frame_rect(parent, id) {
                        r.left -= 2;
                        r.top -= 2;
                        r.right += 2;
                        r.bottom += 2;
                        unsafe { InvalidateRect(parent, &raw const r, 0) };
                    }
                }
            }
            WM_SETCURSOR if !is_edit && unsafe { IsWindowEnabled(hwnd) } != 0 => {
                let cursor = unsafe { LoadCursorW(ptr::null_mut(), IDC_HAND) };
                if !cursor.is_null() {
                    unsafe { SetCursor(cursor) };
                    return 1;
                }
            }
            WM_PAINT if is_combo => {
                // SAFETY: PAINTSTRUCT and the DC are used only for this child paint.
                let mut paint: PAINTSTRUCT = unsafe { std::mem::zeroed() };
                let dc = unsafe { BeginPaint(hwnd, &raw mut paint) };
                if !dc.is_null() {
                    draw_combo(parent, hwnd, id, dc, editor, false);
                }
                unsafe { EndPaint(hwnd, &raw const paint) };
                return 0;
            }
            WM_PRINT | WM_PRINTCLIENT if is_combo => {
                draw_combo(parent, hwnd, id, wparam as HDC, editor, true);
                return 0;
            }
            WM_ERASEBKGND if is_combo || is_button => return 1,
            WM_NCPAINT if is_combo => return 0,
            _ => {}
        }
    }
    if message == WM_NCDESTROY {
        unsafe { RemoveWindowSubclass(hwnd, Some(control_proc), subclass) };
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

fn draw_combo(parent: HWND, hwnd: HWND, id: u16, dc: HDC, editor: &Editor, printing: bool) {
    let rect = client_rect(hwnd);
    let focus = unsafe { GetFocus() };
    let enabled = unsafe { IsWindowEnabled(hwnd) } != 0;
    let active = enabled && (focus == hwnd || unsafe { IsChild(hwnd, focus) != 0 });
    let hovered = enabled && editor.hovered_id.get() == id;
    let border = if active {
        editor.accent_pen
    } else if hovered {
        editor.hover_pen
    } else if enabled {
        editor.border_pen
    } else {
        editor.subtle_pen
    };
    unsafe { FillRect(dc, &raw const rect, editor.card.0) };
    rounded(dc, rect, editor.field.0, border, editor.px(8));
    let old_font = unsafe {
        let font = SendMessageW(hwnd, WM_GETFONT, 0, 0);
        if font == 0 {
            ptr::null_mut()
        } else {
            SelectObject(dc, font as _)
        }
    };
    let arrow = (rect.bottom - rect.top).min(editor.px(24));
    let editable = matches!(id, GREETING | DATE);
    let text_color = if enabled {
        colors::TEXT_PRIMARY
    } else {
        colors::TEXT_MUTED
    };
    if !editable || printing {
        let value = if editable {
            read_edit_text(hwnd)
        } else {
            combo_text(parent, id, selected(parent, id)).unwrap_or_default()
        };
        draw_text_rect(
            dc,
            &value,
            editor.px(8),
            0,
            rect.right - arrow,
            rect.bottom,
            color_from_u32(text_color),
            0x0000_8824,
        );
    }
    draw_text_rect(
        dc,
        "▾",
        rect.right - arrow,
        0,
        rect.right,
        rect.bottom,
        color_from_u32(if enabled {
            colors::TEXT_SECONDARY
        } else {
            colors::ICON_MUTED
        }),
        0x0000_8825,
    );
    if !old_font.is_null() {
        unsafe { SelectObject(dc, old_font) };
    }
}

fn button_text_color(id: u16) -> u32 {
    if id == SAVE {
        colors::NATIVE_HOME_BG
    } else {
        colors::TEXT_PRIMARY
    }
}

fn send(hwnd: HWND, id: u16, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    // SAFETY: The dialog and child control belong to the current thread.
    unsafe { SendMessageW(GetDlgItem(hwnd, i32::from(id)), msg, wparam, lparam) }
}

fn add_item(hwnd: HWND, id: u16, label: &str) {
    let wide = to_wide_null(label);
    send(hwnd, id, CB_ADDSTRING, 0, wide.as_ptr() as LPARAM);
}

fn add_font_items(hwnd: HWND, font: &FontChoice) {
    let label = if font.path.is_empty() {
        font.family.clone()
    } else {
        format!("{} (imported)", font.family)
    };
    for row in 0..3 {
        add_item(hwnd, FONT + row, &label);
    }
}

fn set_text(hwnd: HWND, id: u16, text: &str) {
    let wide = to_wide_null(text);
    // SAFETY: The NUL-terminated buffer is live throughout the synchronous call.
    unsafe { SetWindowTextW(GetDlgItem(hwnd, i32::from(id)), wide.as_ptr()) };
}

fn text(hwnd: HWND, id: u16) -> String {
    read_edit_text(unsafe { GetDlgItem(hwnd, i32::from(id)) })
}

fn enable(hwnd: HWND, id: u16, enabled: bool) {
    unsafe {
        let item = GetDlgItem(hwnd, i32::from(id));
        windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow(item, i32::from(enabled));
        InvalidateRect(item, ptr::null(), 0);
    };
}

fn set_checked(hwnd: HWND, id: u16, checked: bool) {
    unsafe {
        let control = GetDlgItem(hwnd, i32::from(id));
        SetWindowLongPtrW(control, GWLP_USERDATA, isize::from(checked));
        InvalidateRect(control, ptr::null(), 0);
    }
}

fn checked(hwnd: HWND, id: u16) -> bool {
    unsafe { GetWindowLongPtrW(GetDlgItem(hwnd, i32::from(id)), GWLP_USERDATA) != 0 }
}

fn selected(hwnd: HWND, id: u16) -> usize {
    usize::try_from(send(hwnd, id, CB_GETCURSEL, 0, 0)).unwrap_or(0)
}

fn redraw_all(hwnd: HWND) {
    // Repaint the dialog surface and every child control cleanly without stale copy-bits.
    unsafe {
        RedrawWindow(
            hwnd,
            ptr::null(),
            ptr::null_mut(),
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
        );
    }
}

fn status(hwnd: HWND, message: &str) {
    set_text(hwnd, STATUS, message);
    redraw_all(hwnd);
}

impl ClockDraft {
    fn load_controls(&self, hwnd: HWND) {
        let zone = self
            .zones
            .iter()
            .position(|zone| *zone == self.prefs.time_zone)
            .unwrap_or(0);
        send(hwnd, ZONE, CB_SETCURSEL, zone, 0);
        send(
            hwnd,
            FORMAT,
            CB_SETCURSEL,
            usize::from(self.prefs.hour_24),
            0,
        );
        set_checked(hwnd, SHOW_CLOCK, self.visible);
        set_checked(hwnd, SECONDS, self.prefs.show_seconds);
        set_checked(hwnd, SHOW_GREETING, self.prefs.show_greeting);
        set_checked(hwnd, SHOW_DATE, self.prefs.show_date);
        set_text(
            hwnd,
            GREETING,
            if self.prefs.greeting_text.is_empty() {
                AUTO_GREETING
            } else {
                &self.prefs.greeting_text
            },
        );
        set_text(hwnd, DATE, &self.prefs.date_text);
        clear_text_selections(hwnd);
        for (row, style) in (0..3).zip(self.prefs.styles()) {
            let index = self
                .fonts
                .iter()
                .position(|font| font.family == style.family && font.path == style.font_path)
                .unwrap_or(0);
            send(hwnd, FONT + row, CB_SETCURSEL, index, 0);
            set_text(hwnd, SIZE + row, &style.size.to_string());
            set_text(hwnd, COLOR + row, &format!("#{:06X}", style.color));
        }
    }

    fn save_controls(&mut self, hwnd: HWND) -> Result<(), (u16, &'static str)> {
        let prefs = self.read_prefs(hwnd)?;
        self.visible = checked(hwnd, SHOW_CLOCK);
        self.prefs = prefs;
        Ok(())
    }

    fn read_prefs(&self, hwnd: HWND) -> Result<HomeClockPrefs, (u16, &'static str)> {
        let show_greeting = checked(hwnd, SHOW_GREETING);
        let show_date = checked(hwnd, SHOW_DATE);
        let time = self.read_style(hwnd, 0)?;
        let greeting = if show_greeting {
            self.read_style(hwnd, 1)?
        } else {
            self.read_style(hwnd, 1)
                .unwrap_or_else(|_| self.prefs.greeting.clone())
        };
        let date = if show_date {
            self.read_style(hwnd, 2)?
        } else {
            self.read_style(hwnd, 2)
                .unwrap_or_else(|_| self.prefs.date.clone())
        };
        let greeting_text = text(hwnd, GREETING);
        let date_text = text(hwnd, DATE);
        Ok(HomeClockPrefs {
            time,
            greeting,
            date,
            time_zone: self.zones[selected(hwnd, ZONE)].clone(),
            hour_24: selected(hwnd, FORMAT) == 1,
            show_seconds: checked(hwnd, SECONDS),
            show_greeting,
            greeting_text: if greeting_text == AUTO_GREETING {
                String::new()
            } else {
                greeting_text
            },
            show_date,
            date_text: if date_text.trim().is_empty() {
                DATES[0].into()
            } else {
                date_text
            },
        })
    }

    fn read_style(&self, hwnd: HWND, row: u16) -> Result<ClockTextStyle, (u16, &'static str)> {
        let size = text(hwnd, SIZE + row)
            .parse::<u8>()
            .ok()
            .filter(|size| (ClockTextStyle::MIN_SIZE..=ClockTextStyle::MAX_SIZE).contains(size))
            .ok_or((SIZE + row, "Enter a text size between 8 and 72 pixels."))?;
        let raw = text(hwnd, COLOR + row);
        let rgb = raw.strip_prefix('#').unwrap_or(&raw);
        let color = u32::from_str_radix(rgb, 16)
            .ok()
            .filter(|_| rgb.len() == 6)
            .ok_or((COLOR + row, "Enter a six-digit hex color such as #F0F0F5."))?;
        let font = &self.fonts[selected(hwnd, FONT + row)];
        Ok(ClockTextStyle {
            family: font.family.clone(),
            font_path: font.path.clone(),
            size,
            color,
        })
    }

    fn import_font(&mut self, hwnd: HWND, row: u16, path: &std::path::Path) {
        let Some(path) = path.to_str() else {
            status(hwnd, "Petal could not read the font file path.");
            return;
        };
        if let Some(index) = self.fonts.iter().position(|font| font.path == path) {
            send(hwnd, FONT + row, CB_SETCURSEL, index, 0);
            return;
        }
        let Some(family) = font_family(path) else {
            status(
                hwnd,
                "Petal could not load this font. Choose a valid TrueType or OpenType file.",
            );
            return;
        };
        let index = self.fonts.len();
        let font = FontChoice {
            family,
            path: path.to_owned(),
        };
        add_font_items(hwnd, &font);
        self.fonts.push(font);
        send(hwnd, FONT + row, CB_SETCURSEL, index, 0);
        status(hwnd, "");
    }
}

fn font_family(path: &str) -> Option<String> {
    let wide = to_wide_null(path);
    let _registration = PrivateFont::load(path)?;
    // SAFETY: DirectWrite reads the selected file and returns reference-counted interfaces.
    unsafe {
        let factory: IDWriteFactory3 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_ISOLATED).ok()?;
        let reference = factory
            .CreateFontFaceReference2(PCWSTR(wide.as_ptr()), None, 0, DWRITE_FONT_SIMULATIONS_NONE)
            .ok()?;
        let face = reference.CreateFontFace().ok()?;
        let gdi = factory.GetGdiInterop().ok()?;
        let mut logfont = LOGFONTW::default();
        gdi.ConvertFontFaceToLOGFONT(&face, &raw mut logfont).ok()?;
        let family = wide_string(&logfont.lfFaceName);
        (!family.is_empty()).then_some(family)
    }
}
