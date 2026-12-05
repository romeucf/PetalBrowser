//! Native GDI Downloads page. Layout, painting, scrolling, and hit-testing use the same rows.

use super::history_view::{
    current_unix_secs, draw_text_rect, paint_rect_rounded, stroke_rect_rounded,
};
use super::{
    DEFAULT_DPI, SharedWindowState, chrome_logical_px, color_from_u32, create_segoe_font,
    create_segoe_font_variant, create_segoe_font_with_weight, scale_px_for_dpi, to_i32,
};
use crate::canvas::PixelCanvas;
use crate::history_layout::{
    AVATAR_SIZE_PX, EMPTY_CARD_H_PX, HEADER_TITLE_H_PX, HEADER_TOP_PAD_PX, SECTION_GAP_PX,
    SECTION_HEADING_H_PX, container_bounds, format_date_section_label, format_local_time_hhmm,
};
use crate::icons;
use crate::motion::lerp_rgb;
use crate::theme::{self, AVATAR_RADIUS_PX, CARD_RADIUS_PX, RectPx, RgbHex, colors};
use crate::{
    DownloadAction, DownloadClearScope, DownloadViewItem, DownloadViewStatus, DownloadsFeedback,
    UiCommand,
};
use std::{
    ffi::c_void,
    mem::{size_of, zeroed},
    ptr,
    sync::Arc,
    time::Instant,
};
use windows_sys::Win32::Foundation::{FILETIME, HWND, RECT, SYSTEMTIME};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, FW_SEMIBOLD, GdiFlush, GetTextMetricsW, HDC, HFONT, InvalidateRect,
    RestoreDC, SRCCOPY, SaveDC, SelectObject, SetViewportOrgEx, TEXTMETRICW,
};
use windows_sys::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

pub(super) const PROGRESS_TIMER: usize = 0x5048;
const BAND_HEIGHT: i32 = 64;
pub(super) const FEEDBACK_TIMER: usize = 0x5049;
pub(super) const SCROLL_TIMER: usize = 0x5052;
const HEADER_BOTTOM: u32 = 174;
const LIST_TOP: u32 = 186;
const ROW_HEIGHT: u32 = 88;
const TRANSFER_HEIGHT: u32 = 111;
const ROW_PAD: u32 = 16;
const STATUS_WIDTH: u32 = 116;
const STATUS_HEIGHT: u32 = 24;
const SECONDS_PER_DAY: i64 = 86_400;
const WINDOWS_EPOCH_SECS: i64 = 11_644_473_600;
const FILETIME_TICKS_PER_SEC: u64 = 10_000_000;

#[derive(Default)]
pub(super) struct DownloadsPage {
    catalog: Vec<(usize, bool, i64)>,
    sections: Vec<Section>,
    content_height: u32,
    scroll: u32,
    pub(super) scroll_grab: Option<u32>,
    pub(super) hovered: Option<usize>,
    focused: Option<u64>,
    dpi: u32,
    fonts: [HFONT; 4],
    animation: Option<Instant>,
    today: i64,
    query: String,
    filter: Filter,
    pub(super) search_focused: bool,
    pub(super) feedback: Option<DownloadsFeedback>,
    keyboard_scroll: Option<(u32, u32, Instant)>,
}

struct Section {
    day: Option<i64>,
    top: u32,
    bottom: u32,
    rows: Vec<Row>,
}

struct Row {
    index: usize,
    top: u32,
    height: u32,
    local_secs: i64,
}

struct ScrollThumb {
    rect: RectPx,
    travel: u32,
    max_scroll: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    Active,
    Images,
    Documents,
    Archives,
    Other,
}

impl Filter {
    const ALL: [Self; 6] = [
        Self::All,
        Self::Active,
        Self::Images,
        Self::Documents,
        Self::Archives,
        Self::Other,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Active => "In Progress",
            Self::Images => "Images",
            Self::Documents => "Documents",
            Self::Archives => "Archives",
            Self::Other => "Other",
        }
    }

    fn matches(self, item: &DownloadViewItem) -> bool {
        match self {
            Self::All => true,
            Self::Active => item.status.is_active(),
            filter => match FileKind::from_name(&item.filename) {
                FileKind::Image => filter == Self::Images,
                FileKind::Document => filter == Self::Documents,
                FileKind::Archive => filter == Self::Archives,
                _ => filter == Self::Other,
            },
        }
    }
}

struct Toolbar {
    search: RectPx,
    folder: RectPx,
    clear: RectPx,
}

impl Toolbar {
    fn new(left: u32, right: u32) -> Self {
        Self {
            search: RectPx::new(left, 66, right, 103),
            folder: RectPx::new(left, 110, (left + 110).min(right), 137),
            clear: RectPx::new(right.saturating_sub(78).max(left), 110, right, 137),
        }
    }

    fn filters(&self) -> impl Iterator<Item = (Filter, RectPx)> + '_ {
        let wide = self.search.width() >= 510;
        let widths = [47, 95, 66, 95, 76, 56];
        let mut x = self.search.x1;
        Filter::ALL
            .into_iter()
            .zip(widths)
            .map(move |(filter, preferred)| {
                let width = if wide {
                    preferred
                } else {
                    self.search.width().saturating_sub(20) * preferred / 435
                };
                let rect = RectPx::new(x, 143, (x + width).min(self.search.x2), 169);
                x = rect.x2 + if wide { 8 } else { 4 };
                (filter, rect)
            })
    }
}

pub(super) enum PageAction {
    None,
    Search,
    RowMenu(usize),
    ClearMenu,
    Command(UiCommand),
}

pub(super) fn row_menu(
    hwnd: HWND,
    point: windows_sys::Win32::Foundation::POINT,
    item: &DownloadViewItem,
) -> Option<UiCommand> {
    use DownloadAction as A;
    super::main_menu::track_download_actions(
        hwnd,
        point,
        [
            ("Open file", A::Open, item.can_open()),
            ("Show in folder", A::Reveal, item.can_open()),
            ("Copy download link", A::CopyLink, !item.url.is_empty()),
            (
                "Copy local file path",
                A::CopyPath,
                !item.target_path.is_empty(),
            ),
            ("Redownload / Retry", A::Retry, item.can_retry()),
            ("Remove from list", A::Remove, !item.status.is_active()),
            ("Delete file from disk…", A::DeleteFile, item.can_open()),
        ]
        .map(|(title, action, enabled)| {
            (title, UiCommand::DownloadAction(item.id, action), enabled)
        }),
    )
}

pub(super) fn clear_menu(
    hwnd: HWND,
    point: windows_sys::Win32::Foundation::POINT,
    downloads: &[Arc<DownloadViewItem>],
) -> Option<UiCommand> {
    use DownloadClearScope as Scope;
    use DownloadViewStatus as Status;
    super::main_menu::track_download_actions(
        hwnd,
        point,
        [
            ("Remove entries from the list only", Scope::All, false),
            ("Files and active downloads stay", Scope::All, false),
            (
                "Clear completed",
                Scope::Completed,
                downloads
                    .iter()
                    .any(|row| matches!(row.status, Status::Completed | Status::Missing)),
            ),
            (
                "Clear failed or canceled",
                Scope::Failed,
                downloads
                    .iter()
                    .any(|row| matches!(row.status, Status::Failed | Status::Canceled)),
            ),
            (
                "Clear all inactive downloads",
                Scope::All,
                downloads.iter().any(|row| !row.status.is_active()),
            ),
        ]
        .map(|(title, scope, enabled)| (title, UiCommand::ClearDownloads(scope), enabled)),
    )
}

fn action_buttons(
    row: &Row,
    left: u32,
    right: u32,
    item: &DownloadViewItem,
    quick: bool,
) -> impl Iterator<Item = (RectPx, &'static str, Option<DownloadAction>)> + use<> {
    use DownloadAction as A;
    let choices: [Option<(&str, u32, A)>; 3] = match item.status {
        DownloadViewStatus::InProgress => [
            item.operation_id.map(|_| ("Pause", 56, A::Pause)),
            Some(("Cancel", 60, A::Cancel)),
            None,
        ],
        DownloadViewStatus::Paused => [
            item.can_resume.then_some(("Resume", 72, A::Resume)),
            Some(("Cancel", 60, A::Cancel)),
            None,
        ],
        DownloadViewStatus::Failed | DownloadViewStatus::Canceled => [
            item.can_retry().then_some(("Retry", 52, A::Retry)),
            Some(("Remove", 70, A::Remove)),
            None,
        ],
        DownloadViewStatus::Completed if quick => [
            Some(("Show in folder", 105, A::Reveal)),
            (!item.url.is_empty()).then_some(("Copy link", 76, A::CopyLink)),
            Some(("×", 27, A::Remove)),
        ],
        _ => [None, None, None],
    };
    let start = left + ROW_PAD;
    let end = right.saturating_sub(ROW_PAD);
    let mut x = start;
    let top = row.bottom() - 29;
    choices
        .into_iter()
        .flatten()
        .filter_map(move |(label, width, action)| {
            if x + width + 34 > end {
                return None;
            }
            let rect = RectPx::new(x, top, x + width, top + 23);
            x = rect.x2 + 5;
            Some((rect, label, Some(action)))
        })
        .chain(std::iter::once((
            RectPx::new(end.saturating_sub(28), top, end, top + 23),
            "⋯",
            None,
        )))
}

fn paint_button(canvas: &mut PixelCanvas<'_>, rect: RectPx, danger: bool, selected: bool) {
    let (fill, border) = if danger {
        (colors::DANGER_GHOST_BG, colors::DANGER_GHOST_BORDER)
    } else if selected {
        (colors::SURFACE_GHOST_HOVER, colors::ACCENT_INDIGO)
    } else {
        (colors::SURFACE_ELEVATED, colors::BORDER_SUBTLE)
    };
    paint_rect_rounded(canvas, rect, 8.0, fill, 255);
    stroke_rect_rounded(canvas, rect, 8.0, 1.0, border, 255);
}

impl Row {
    fn bottom(&self) -> u32 {
        self.top + self.height
    }

    fn progress(&self, left: u32, right: u32) -> RectPx {
        RectPx::new(
            left + 60,
            self.top + 67,
            right.saturating_sub(ROW_PAD),
            self.top + 73,
        )
    }
}

impl DownloadsPage {
    pub(super) fn release_layout(&mut self) {
        self.keyboard_scroll = None;
        self.catalog = Vec::new();
        self.sections = Vec::new();
        self.content_height = 0;
        self.scroll = 0;
        self.hovered = None;
        self.focused = None;
        self.feedback = None;
        self.animation = None;
        self.release_fonts();
        self.dpi = 0;
    }

    pub(super) fn at_dpi(&self, dpi: u32) -> bool {
        self.dpi == dpi
    }

    fn rows(&self) -> impl DoubleEndedIterator<Item = &Row> {
        self.sections.iter().flat_map(|section| &section.rows)
    }

    pub(super) fn rebuild(&mut self, downloads: &[Arc<DownloadViewItem>]) {
        self.today = local_seconds(current_unix_secs()).div_euclid(SECONDS_PER_DAY);
        self.catalog.clear();
        self.catalog.extend(
            downloads
                .iter()
                .enumerate()
                .map(|(index, item)| (index, transfer(item), local_seconds(item.timestamp_secs))),
        );
        self.catalog.sort_by_key(|&(_, transferring, secs)| {
            (std::cmp::Reverse(transferring), std::cmp::Reverse(secs))
        });
        self.relayout(downloads);
    }

    fn relayout(&mut self, downloads: &[Arc<DownloadViewItem>]) {
        self.hovered = None;
        let old_focus = self.focused;
        self.sections.clear();
        let needle = self.query.trim().to_lowercase();
        for &(index, transferring, local_secs) in &self.catalog {
            let item = &downloads[index];
            if !self.filter.matches(item)
                || !(needle.is_empty()
                    || item.filename.to_lowercase().contains(&needle)
                    || item.url.to_lowercase().contains(&needle))
            {
                continue;
            }
            let day = (!transferring).then_some(local_secs.div_euclid(SECONDS_PER_DAY));
            if self
                .sections
                .last()
                .is_none_or(|section| section.day != day)
            {
                let top = self
                    .sections
                    .last()
                    .map_or(LIST_TOP, |s| s.bottom + SECTION_GAP_PX);
                self.sections.push(Section {
                    day,
                    top,
                    bottom: top + SECTION_HEADING_H_PX,
                    rows: Vec::new(),
                });
            }
            if let Some(section) = self.sections.last_mut() {
                let height = if transferring {
                    TRANSFER_HEIGHT
                } else {
                    ROW_HEIGHT
                };
                section.rows.push(Row {
                    index,
                    top: section.bottom,
                    height,
                    local_secs,
                });
                section.bottom += height;
            }
        }
        self.content_height = self
            .sections
            .last()
            .map_or(LIST_TOP + EMPTY_CARD_H_PX, |s| s.bottom)
            + 28;
        self.focused = old_focus.filter(|id| self.rows().any(|row| downloads[row.index].id == *id));
    }

    pub(super) fn set_dpi(&mut self, dpi: u32) {
        if self.dpi == dpi {
            return;
        }
        self.release_fonts();
        self.dpi = dpi;
        let scaled = |size| -self.px(size);
        self.fonts = [
            create_segoe_font_with_weight(scaled(theme::PAGE_TITLE_FONT_PX), FW_SEMIBOLD),
            create_segoe_font_with_weight(scaled(theme::PAGE_ROW_FONT_PX), FW_SEMIBOLD),
            create_segoe_font(scaled(theme::PAGE_METADATA_FONT_PX)),
            create_segoe_font_variant(scaled(theme::PAGE_ROW_FONT_PX), FW_SEMIBOLD, true),
        ];
    }

    fn release_fonts(&mut self) {
        for font in std::mem::take(&mut self.fonts) {
            if !font.is_null() {
                // SAFETY: Painting restores the selected font before releasing the DC.
                unsafe { DeleteObject(font.cast()) };
            }
        }
    }

    fn px(&self, n: u32) -> i32 {
        to_i32(scale_px_for_dpi(n, self.dpi.max(1))).unwrap_or(i32::MAX)
    }

    fn logical(&self, n: u32) -> u32 {
        chrome_logical_px(n, self.dpi.max(1))
    }

    fn bounds(&self, width: u32) -> (u32, u32) {
        let (left, right, _) = container_bounds(self.logical(width));
        (left, right.min(self.logical(width)))
    }

    pub(super) fn clamp_scroll(&mut self, body_height: u32) {
        self.scroll = self.scroll.min(
            self.content_height
                .saturating_sub(self.logical(body_height)),
        );
    }

    pub(super) fn scroll(&mut self, delta: i32, body_height: u32) -> bool {
        self.keyboard_scroll = None;
        let before = self.scroll;
        self.scroll = self.scroll.saturating_add_signed(delta);
        self.clamp_scroll(body_height);
        if before != self.scroll {
            self.hovered = None;
        }
        before != self.scroll
    }

    fn scrollbar(&self, right: u32, view_height: u32) -> Option<ScrollThumb> {
        let max_scroll = self.content_height.saturating_sub(view_height);
        let track = view_height.saturating_sub(HEADER_BOTTOM + 12);
        if max_scroll == 0 || track <= 16 {
            return None;
        }
        let height =
            (track * (view_height - HEADER_BOTTOM) / (self.content_height - HEADER_BOTTOM)).max(16);
        let travel = track - height;
        let x = right + 9;
        let top = HEADER_BOTTOM + 6 + travel * self.scroll / max_scroll;
        Some(ScrollThumb {
            rect: RectPx::new(x, top, x + 4, top + height),
            travel,
            max_scroll,
        })
    }

    pub(super) fn grab_scrollbar(&mut self, x: u32, y: u32, width: u32, height: u32) -> bool {
        let (_, right) = self.bounds(width);
        let (x, y, height) = (self.logical(x), self.logical(y), self.logical(height));
        let Some(thumb) = self.scrollbar(right, height) else {
            return false;
        };
        if x < thumb.rect.x1 - 4 || x >= thumb.rect.x2 + 4 || y < HEADER_BOTTOM || y >= height {
            return false;
        }
        self.keyboard_scroll = None;
        self.scroll_grab = Some(if y >= thumb.rect.y1 && y < thumb.rect.y2 {
            y - thumb.rect.y1
        } else {
            thumb.rect.height() / 2
        });
        self.move_thumb(y, &thumb);
        true
    }

    pub(super) fn drag_scrollbar(&mut self, y: u32, width: u32, height: u32) {
        let (_, right) = self.bounds(width);
        if let Some(thumb) = self.scrollbar(right, self.logical(height)) {
            self.move_thumb(self.logical(y), &thumb);
        }
    }

    fn move_thumb(&mut self, y: u32, thumb: &ScrollThumb) {
        if let Some(grab) = self.scroll_grab
            && thumb.travel > 0
        {
            let offset = y.saturating_sub(grab + HEADER_BOTTOM + 6).min(thumb.travel);
            self.scroll = (offset * thumb.max_scroll + thumb.travel / 2) / thumb.travel;
            self.hovered = None;
        }
    }

    pub(super) fn hit(&self, x: u32, y: u32, width: u32) -> Option<usize> {
        let (left, right) = self.bounds(width);
        let (x, y) = (self.logical(x), self.logical(y));
        if y < HEADER_BOTTOM {
            return None;
        }
        let y = y.saturating_add(self.scroll);
        if x < left + 5 || x >= right.saturating_sub(5) {
            return None;
        }
        self.row_at(y).map(|row| row.index)
    }

    pub(super) fn points_at_action(
        &self,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        downloads: &[Arc<DownloadViewItem>],
    ) -> bool {
        let (left, right) = self.bounds(width);
        let toolbar = Toolbar::new(left, right);
        let index = self.hit(x, y, width);
        let (x, y) = (self.logical(x), self.logical(y));
        if toolbar.folder.contains(x, y)
            || toolbar.clear.contains(x, y)
            || toolbar.filters().any(|(_, rect)| rect.contains(x, y))
        {
            return true;
        }
        let doc_y = y + self.scroll;
        if self
            .toast_rect(left, right, self.logical(height))
            .is_some_and(|rect| rect.contains(x, doc_y))
        {
            return self.feedback.as_ref().is_some_and(|feedback| feedback.undo);
        }
        let Some((index, row)) = index.zip(self.row_at(doc_y)) else {
            return false;
        };
        let Some(item) = downloads.get(index) else {
            return false;
        };
        let quick = self.hovered == Some(index) || self.focused == Some(item.id);
        item.can_open()
            || action_buttons(row, left, right, item, quick)
                .any(|(rect, _, _)| rect.contains(x, doc_y))
    }

    fn row_at(&self, y: u32) -> Option<&Row> {
        let section = self
            .sections
            .get(self.sections.partition_point(|section| section.bottom <= y))?;
        let row = section
            .rows
            .get(section.rows.partition_point(|row| row.bottom() <= y))?;
        (y >= row.top).then_some(row)
    }

    pub(super) fn search_bounds(&self, width: u32) -> RECT {
        let (left, right) = self.bounds(width);
        let search = Toolbar::new(left, right).search;
        RECT {
            left: self.px(search.x1 + 13),
            right: self.px(search.x2.saturating_sub(13)),
            top: self.px(search.y1 + 9),
            bottom: self.px(search.y2 - 7),
        }
    }

    pub(super) fn set_query(&mut self, query: String, downloads: &[Arc<DownloadViewItem>]) -> bool {
        if self.query == query {
            return false;
        }
        self.query = query;
        self.keyboard_scroll = None;
        self.scroll = 0;
        self.relayout(downloads);
        true
    }

    pub(super) fn click(
        &mut self,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        downloads: &[Arc<DownloadViewItem>],
    ) -> PageAction {
        let (left, right) = self.bounds(width);
        let index = self.hit(x, y, width);
        let (x, y) = (self.logical(x), self.logical(y));
        let toolbar = Toolbar::new(left, right);
        if toolbar.search.contains(x, y) {
            return PageAction::Search;
        }
        if toolbar.folder.contains(x, y) {
            return PageAction::Command(UiCommand::OpenDownloadsFolder);
        }
        if toolbar.clear.contains(x, y) {
            return PageAction::ClearMenu;
        }
        if let Some((filter, _)) = toolbar.filters().find(|(_, rect)| rect.contains(x, y)) {
            self.filter = filter;
            self.keyboard_scroll = None;
            self.scroll = 0;
            self.relayout(downloads);
            return PageAction::None;
        }
        let doc_y = y + self.scroll;
        if self
            .toast_rect(left, right, self.logical(height))
            .is_some_and(|rect| rect.contains(x, doc_y))
        {
            return if self.feedback.as_ref().is_some_and(|feedback| feedback.undo) {
                PageAction::Command(UiCommand::UndoDownloads)
            } else {
                PageAction::None
            };
        }
        if let Some(index) = index
            && let Some(row) = self.row_at(doc_y)
        {
            let item = &downloads[index];
            let quick = self.hovered == Some(index) || self.focused == Some(item.id);
            let buttons = action_buttons(row, left, right, item, quick);
            self.focused = Some(item.id);
            for (rect, _, action) in buttons {
                if rect.contains(x, doc_y) {
                    return action.map_or(PageAction::RowMenu(index), |action| {
                        PageAction::Command(UiCommand::DownloadAction(item.id, action))
                    });
                }
            }
            if item.can_open() {
                return PageAction::Command(UiCommand::DownloadAction(
                    item.id,
                    DownloadAction::Open,
                ));
            }
        }
        PageAction::None
    }

    fn viewport_rows(&self, height: u32) -> impl Iterator<Item = &Row> {
        let first_y = self.scroll + HEADER_BOTTOM;
        let last_y = self.scroll + self.logical(height);
        let first_section = self
            .sections
            .partition_point(|section| section.bottom <= first_y);
        self.sections[first_section..]
            .iter()
            .take_while(move |section| section.top < last_y)
            .flat_map(move |section| {
                let first = section.rows.partition_point(|row| row.bottom() <= first_y);
                section.rows[first..]
                    .iter()
                    .take_while(move |row| row.top < last_y)
            })
    }

    fn toast_rect(&self, left: u32, right: u32, view: u32) -> Option<RectPx> {
        self.feedback
            .as_ref()
            .filter(|feedback| Instant::now() < feedback.expires_at)?;
        let width = (right - left).min(560);
        let x = left + (right - left - width) / 2;
        let bottom = self.scroll + view.saturating_sub(14);
        Some(RectPx::new(x, bottom.saturating_sub(36), x + width, bottom))
    }

    pub(super) fn focus_step(
        &mut self,
        downloads: &[Arc<DownloadViewItem>],
        reverse: bool,
        body_height: u32,
    ) -> bool {
        let mut after_focus = self.focused.is_none();
        let qualifies = |row: &&Row| {
            if after_focus {
                return true;
            }
            after_focus |= self.focused == Some(downloads[row.index].id);
            false
        };
        let next = if reverse {
            self.rows().rev().find(qualifies)
        } else {
            self.rows().find(qualifies)
        }
        .map(|row| (row.index, row.top, row.bottom()));
        self.focused = next.map(|(index, _, _)| downloads[index].id);
        if let Some((_, top, bottom)) = next {
            let view_height = self.logical(body_height);
            if top < self.scroll + HEADER_BOTTOM {
                self.scroll = top.saturating_sub(HEADER_BOTTOM);
            } else if bottom > self.scroll + view_height {
                self.scroll = bottom
                    .saturating_sub(view_height)
                    .min(top.saturating_sub(HEADER_BOTTOM));
            }
        }
        next.is_some()
    }

    pub(super) fn focused(&self) -> Option<u64> {
        self.focused
    }

    pub(super) fn clear_focus(&mut self) {
        self.focused = None;
    }

    pub(super) fn scroll_offset(&self) -> u32 {
        self.scroll
    }

    pub(super) fn animate_focus_scroll(&mut self, hwnd: HWND, from: u32) {
        if from != self.scroll {
            // SAFETY: The timer belongs to the parent UI window.
            if unsafe { SetTimer(hwnd, SCROLL_TIMER, 16, None) } != 0 {
                self.keyboard_scroll = Some((from, self.scroll, Instant::now()));
                self.scroll = from;
            }
        }
    }

    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub(super) fn tick_focus_scroll(&mut self, hwnd: HWND, height: u32, enabled: bool) {
        if let Some((start, target, since)) = self.keyboard_scroll {
            let progress = since.elapsed().as_secs_f32() / 0.14;
            if enabled && progress < 1.0 {
                let eased = crate::motion::EaseCurve::Standard.sample(progress);
                self.scroll =
                    (start as f32 + (target as f32 - start as f32) * eased).round() as u32;
            } else {
                self.scroll = target;
                self.keyboard_scroll = None;
            }
            self.clamp_scroll(height);
            // SAFETY: Requests a repaint on the live parent window during a short animation.
            unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
        }
        if self.keyboard_scroll.is_none() {
            // SAFETY: The timer is owned by this window.
            unsafe { KillTimer(hwnd, SCROLL_TIMER) };
        }
    }
}

impl Drop for DownloadsPage {
    fn drop(&mut self) {
        self.release_fonts();
    }
}

fn local_seconds(unix_secs: i64) -> i64 {
    let Some(ticks) = unix_secs
        .checked_add(WINDOWS_EPOCH_SECS)
        .and_then(|secs| u64::try_from(secs).ok())
        .and_then(|secs| secs.checked_mul(FILETIME_TICKS_PER_SEC))
    else {
        return unix_secs;
    };
    let filetime = FILETIME {
        dwLowDateTime: u32::try_from(ticks & u64::from(u32::MAX)).unwrap_or(0),
        dwHighDateTime: u32::try_from(ticks >> 32).unwrap_or(0),
    };
    // SAFETY: The Win32 time conversions read and write only these valid stack values.
    unsafe {
        let mut utc: SYSTEMTIME = zeroed();
        let mut local: SYSTEMTIME = zeroed();
        let mut adjusted: FILETIME = zeroed();
        if FileTimeToSystemTime(&raw const filetime, &raw mut utc) == 0
            || SystemTimeToTzSpecificLocalTimeEx(ptr::null(), &raw const utc, &raw mut local) == 0
            || SystemTimeToFileTime(&raw const local, &raw mut adjusted) == 0
        {
            return unix_secs;
        }
        let adjusted_ticks =
            (u64::from(adjusted.dwHighDateTime) << 32) | u64::from(adjusted.dwLowDateTime);
        i64::try_from(adjusted_ticks / FILETIME_TICKS_PER_SEC).unwrap_or(0) - WINDOWS_EPOCH_SECS
    }
}

fn transfer(item: &DownloadViewItem) -> bool {
    matches!(
        item.status,
        DownloadViewStatus::InProgress | DownloadViewStatus::Paused
    )
}

fn known_total(item: &DownloadViewItem) -> Option<u64> {
    item.total_bytes.filter(|&total| total > 0)
}

fn indeterminate(item: &DownloadViewItem) -> bool {
    item.status == DownloadViewStatus::InProgress && known_total(item).is_none()
}

pub(super) fn same_layout(a: &[Arc<DownloadViewItem>], b: &[Arc<DownloadViewItem>]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            Arc::ptr_eq(a, b)
                || (a.id == b.id
                    && a.target_path == b.target_path
                    && a.filename == b.filename
                    && a.url == b.url
                    && a.timestamp_secs == b.timestamp_secs
                    && a.status == b.status
                    && a.can_resume == b.can_resume
                    && a.operation_id == b.operation_id)
        })
}

pub(super) fn update_progress(
    hwnd: HWND,
    state: &mut SharedWindowState,
    downloads: Vec<Arc<DownloadViewItem>>,
) {
    let height = state.client_height_px.saturating_sub(body_top(state));
    for row in state.downloads_page.viewport_rows(height) {
        if state.downloads[row.index] != downloads[row.index] {
            invalidate_row(hwnd, state, row, false);
        }
    }
    state.downloads = downloads;
    sync_timer(hwnd, state);
}

pub(super) fn sync_timer(hwnd: HWND, state: &mut SharedWindowState) {
    // SAFETY: Both timer IDs are owned by the live window on this thread.
    unsafe {
        if let Some(feedback) = state.downloads_page.feedback.as_ref()
            && let Some(delay) = feedback.expires_at.checked_duration_since(Instant::now())
            && state.native_home_show_downloads
        {
            SetTimer(
                hwnd,
                FEEDBACK_TIMER,
                u32::try_from(delay.as_millis())
                    .unwrap_or(7_000)
                    .saturating_add(1),
                None,
            );
        } else {
            KillTimer(hwnd, FEEDBACK_TIMER);
        }
    }
    let animate = state.showing_native_home
        && state.native_home_show_downloads
        && state.chrome_motion.enabled
        && state.downloads.iter().any(|item| indeterminate(item));
    match (animate, state.downloads_page.animation) {
        (true, None) => {
            // SAFETY: The parent window is live on this UI thread.
            if unsafe { SetTimer(hwnd, PROGRESS_TIMER, 40, None) } != 0 {
                state.downloads_page.animation = Some(Instant::now());
            }
        }
        (false, Some(_)) => {
            // SAFETY: This timer belongs to the parent window.
            unsafe { KillTimer(hwnd, PROGRESS_TIMER) };
            state.downloads_page.animation = None;
        }
        _ => {}
    }
}

pub(super) fn tick(hwnd: HWND, state: &SharedWindowState) {
    if state.downloads_page.animation.is_some() {
        let height = state.client_height_px.saturating_sub(body_top(state));
        for row in state.downloads_page.viewport_rows(height) {
            if indeterminate(&state.downloads[row.index]) {
                invalidate_row(hwnd, state, row, true);
            }
        }
    }
}

fn invalidate_row(hwnd: HWND, state: &SharedWindowState, row: &Row, progress_only: bool) {
    let page = &state.downloads_page;
    let (left, right) = page.bounds(state.client_width_px);
    let rect = if progress_only {
        row.progress(left, right)
    } else {
        RectPx::new(left, row.top, right, row.bottom())
    };
    let body_top = to_i32(body_top(state)).unwrap_or(0);
    let visible_top = body_top + page.px(HEADER_BOTTOM);
    let offset = body_top - page.px(page.scroll);
    let rect = RECT {
        left: page.px(rect.x1),
        right: page.px(rect.x2),
        top: (page.px(rect.y1) + offset).max(visible_top),
        bottom: (page.px(rect.y2) + offset).min(to_i32(state.client_height_px).unwrap_or(0)),
    };
    if rect.bottom > rect.top && rect.right > rect.left {
        // SAFETY: Invalidation queues paint of only the visible damage on the parent.
        unsafe { InvalidateRect(hwnd, &raw const rect, 0) };
    }
}

pub(super) fn body_top(state: &SharedWindowState) -> u32 {
    if state.is_fullscreen {
        0
    } else {
        state.chrome_height()
    }
}

pub(super) fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    #[allow(clippy::cast_precision_loss)]
    let mut value = bytes as f64 / 1024.0;
    for unit in UNITS {
        if value < 1024.0 || unit == "TB" {
            return format!("{value:.1} {unit}");
        }
        value /= 1024.0;
    }
    unreachable!("TB terminates the unit loop")
}

fn format_transfer(item: &DownloadViewItem) -> String {
    let received = format_bytes(item.bytes_received);
    let total = known_total(item);
    let mut detail = total.map_or(received.clone(), |total| {
        let percent = u128::from(item.bytes_received.min(total)) * 100 / u128::from(total);
        format!("{received} of {} ({percent}%)", format_bytes(total))
    });
    if let Some(rate) = item.bytes_per_second.filter(|&rate| rate > 0) {
        use std::fmt::Write as _;
        let _ = write!(detail, "  ·  {}/s", format_bytes(rate));
        if let Some(total) = total.filter(|&total| total > item.bytes_received) {
            let seconds = (total - item.bytes_received).div_ceil(rate);
            if seconds < 60 {
                let _ = write!(detail, "  ·  {seconds}s left");
            } else if seconds < 3600 {
                let _ = write!(detail, "  ·  {}m left", seconds.div_ceil(60));
            } else {
                let _ = write!(
                    detail,
                    "  ·  {}h {}m left",
                    seconds / 3600,
                    seconds % 3600 / 60
                );
            }
        }
    }
    detail
}

fn source_domain(url: &str) -> String {
    let mut url = url.trim();
    if let Some((scheme, rest)) = url.split_once(':')
        && scheme.eq_ignore_ascii_case("blob")
    {
        url = rest;
    }
    let Some((scheme, _)) = url.split_once("://") else {
        return "Local file".to_owned();
    };
    if !matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "ftp"
    ) {
        return "Local file".to_owned();
    }
    let host = petal_core::extract_host_from_url(url);
    if host.is_empty() {
        "Local file".to_owned()
    } else {
        host
    }
}

#[derive(Clone, Copy)]
enum FileKind {
    Image,
    Archive,
    Installer,
    Document,
    Audio,
    Video,
    Generic,
}

impl FileKind {
    fn from_name(name: &str) -> Self {
        match name
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase())
            .as_deref()
        {
            Some(
                "webp" | "png" | "jpg" | "jpeg" | "gif" | "bmp" | "svg" | "avif" | "heic" | "tiff"
                | "ico",
            ) => Self::Image,
            Some("zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz") => Self::Archive,
            Some("exe" | "msi" | "msix" | "appx" | "msixbundle") => Self::Installer,
            Some(
                "pdf" | "doc" | "docx" | "txt" | "rtf" | "odt" | "epub" | "xls" | "xlsx" | "csv"
                | "ppt" | "pptx",
            ) => Self::Document,
            Some("mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus") => Self::Audio,
            Some("mp4" | "webm" | "mov" | "avi" | "mkv" | "m4v") => Self::Video,
            _ => Self::Generic,
        }
    }

    fn ink(self, missing: bool) -> RgbHex {
        if missing {
            return colors::TEXT_MUTED;
        }
        let palette = colors::SITE_AVATAR_HUES;
        match self {
            Self::Image => palette[4],
            Self::Archive => palette[2],
            Self::Installer => palette[0],
            Self::Document => palette[5],
            Self::Audio => palette[3],
            Self::Video => palette[1],
            Self::Generic => colors::TEXT_SECONDARY,
        }
    }
}

fn status_colors(status: DownloadViewStatus) -> (RgbHex, RgbHex, RgbHex) {
    let (surface, border, ink) = match status {
        DownloadViewStatus::InProgress => (
            colors::SURFACE_ELEVATED,
            colors::ACCENT_INDIGO,
            colors::SITE_AVATAR_HUES[5],
        ),
        DownloadViewStatus::Paused => (
            colors::SURFACE_ELEVATED,
            colors::BORDER_STRONG,
            colors::SITE_AVATAR_HUES[2],
        ),
        DownloadViewStatus::Completed => (
            colors::SURFACE_ELEVATED,
            colors::BORDER_SUBTLE,
            colors::SITE_AVATAR_HUES[1],
        ),
        DownloadViewStatus::Failed => (
            colors::DANGER_GHOST_BG,
            colors::DANGER_GHOST_BORDER,
            colors::DANGER_GHOST_TEXT,
        ),
        DownloadViewStatus::Canceled | DownloadViewStatus::Missing => (
            colors::SURFACE_CARD,
            colors::BORDER_SUBTLE,
            colors::TEXT_MUTED,
        ),
    };
    (surface, border, ink)
}

struct RowGeometry {
    row: RectPx,
    icon: RectPx,
    name: RectPx,
    detail: RectPx,
    source: RectPx,
    time: RectPx,
    status: RectPx,
}

impl RowGeometry {
    fn new(row: &Row, left: u32, right: u32) -> Self {
        let text_left = left + 60;
        let text_right = right.saturating_sub(ROW_PAD);
        let wide = right.saturating_sub(left) >= 390;
        let status = if wide {
            let top = row.top + 10;
            RectPx::new(
                text_right - STATUS_WIDTH,
                top,
                text_right,
                top + STATUS_HEIGHT,
            )
        } else {
            RectPx::default()
        };
        let detail_right = if wide { status.x1 - 14 } else { text_right };
        let has_date_column = wide && row.height == ROW_HEIGHT;
        let source_right = if has_date_column {
            detail_right - 114
        } else {
            detail_right
        };
        let time = if has_date_column {
            RectPx::new(source_right + 12, row.top + 32, detail_right, row.top + 54)
        } else {
            RectPx::default()
        };
        let avatar_left = left + ROW_PAD;
        let avatar_top = row.top + 16;
        Self {
            row: RectPx::new(left, row.top, right, row.bottom()),
            icon: RectPx::new(
                avatar_left,
                avatar_top,
                avatar_left + AVATAR_SIZE_PX,
                avatar_top + AVATAR_SIZE_PX,
            ),
            name: RectPx::new(text_left, row.top + 8, detail_right, row.top + 32),
            detail: RectPx::new(text_left, row.top + 28, detail_right, row.top + 48),
            source: if row.height == TRANSFER_HEIGHT {
                RectPx::new(text_left, row.top + 46, detail_right, row.top + 66)
            } else {
                RectPx::new(text_left, row.top + 31, source_right, row.top + 53)
            },
            time,
            status,
        }
    }
}

fn disk_size(item: &DownloadViewItem) -> String {
    format_bytes(
        if item.bytes_received == 0
            && matches!(
                item.status,
                DownloadViewStatus::Completed | DownloadViewStatus::Missing
            )
        {
            known_total(item).unwrap_or(0)
        } else {
            item.bytes_received
        },
    )
}

#[allow(clippy::cast_precision_loss)]
fn file_icon(canvas: &mut PixelCanvas<'_>, well: RectPx, kind: FileKind, missing: bool) {
    let ink = kind.ink(missing);
    paint_rect_rounded(
        canvas,
        well,
        AVATAR_RADIUS_PX,
        lerp_rgb(colors::SURFACE_ELEVATED, ink, 0.12),
        255,
    );
    stroke_rect_rounded(
        canvas,
        well,
        AVATAR_RADIUS_PX,
        1.0,
        lerp_rgb(colors::BORDER_SUBTLE, ink, 0.26),
        255,
    );
    let (x, y) = (well.center_x() as f32, well.center_y() as f32);
    let mut line =
        |x1, y1, x2, y2| canvas.draw_line_aa(x + x1, y + y1, x + x2, y + y2, 1.25, ink, 255);
    line(-5.5, -8.0, 1.0, -8.0);
    line(1.0, -8.0, 5.5, -3.5);
    line(5.5, -3.5, 5.5, 8.0);
    line(5.5, 8.0, -5.5, 8.0);
    line(-5.5, 8.0, -5.5, -8.0);
    line(1.0, -8.0, 1.0, -3.5);
    line(1.0, -3.5, 5.5, -3.5);
    match kind {
        FileKind::Image => {
            line(-3.0, 4.0, -0.5, 0.0);
            line(-0.5, 0.0, 2.8, 4.0);
        }
        FileKind::Archive => {
            line(-1.5, -4.0, -1.5, 2.0);
            line(-1.5, 2.0, 1.0, 2.0);
            line(1.0, 2.0, 1.0, 5.0);
            line(1.0, 5.0, -1.5, 5.0);
        }
        FileKind::Installer => {
            line(0.0, -0.5, 0.0, 5.0);
            line(-2.5, 2.5, 0.0, 5.0);
            line(0.0, 5.0, 2.5, 2.5);
        }
        FileKind::Document => {
            line(-3.0, 0.0, 3.0, 0.0);
            line(-3.0, 3.5, 2.0, 3.5);
        }
        FileKind::Audio => {
            line(1.0, 0.0, 1.0, 4.0);
            line(1.0, 0.0, 3.0, 1.0);
            canvas.fill_circle(x - 0.5, y + 4.0, 1.65, ink, 255);
        }
        FileKind::Video => {
            canvas.fill_polygon_aa(
                &[(x - 2.0, y - 0.5), (x + 3.2, y + 2.5), (x - 2.0, y + 5.5)],
                ink,
            );
        }
        FileKind::Generic => {
            line(-2.3, 2.5, 2.3, 2.5);
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn paint_progress(canvas: &mut PixelCanvas<'_>, rect: RectPx, item: &DownloadViewItem, phase: f32) {
    if rect.width() < 8 {
        return;
    }
    paint_rect_rounded(canvas, rect, 3.0, colors::SURFACE_GHOST_HOVER, 255);
    let ink = if item.status == DownloadViewStatus::Paused {
        colors::SITE_AVATAR_HUES[2]
    } else {
        colors::ACCENT_INDIGO
    };
    let width = rect.width() as f32;
    let (offset, length) = if let Some(total) = known_total(item) {
        (
            0.0,
            width * item.bytes_received.min(total) as f32 / total as f32,
        )
    } else if item.status == DownloadViewStatus::InProgress {
        let length = width * 0.26;
        let bounce = 1.0 - (2.0 * phase - 1.0).abs();
        ((width - length) * bounce, length)
    } else {
        (0.0, 0.0)
    };
    if length > 0.0 {
        let left = rect.x1 as f32 + offset;
        canvas.fill_rounded_rect(
            left,
            rect.y1 as f32,
            left + length,
            rect.y2 as f32,
            3.0_f32.min(length / 2.0),
            ink,
            255,
        );
    }
}

const TITLE_FONT: usize = 0;
const ROW_FONT: usize = 1;
const SMALL_FONT: usize = 2;
const STRIKE_FONT: usize = 3;
const TEXT_FLAGS: u32 = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS;

struct Band<'a> {
    page: &'a DownloadsPage,
    left: u32,
    right: u32,
    // All bounds here use unscrolled page coordinates, independent of the paint band.
    y1: i32,
    y2: i32,
    phase: f32,
    focused: bool,
    view_height: u32,
    header: bool,
}

impl Band<'_> {
    fn visible(&self, top: u32, bottom: u32) -> bool {
        self.page.px(bottom) > self.y1 && self.page.px(top) < self.y2
    }

    fn rect(&self, y1: u32, y2: u32) -> RectPx {
        RectPx::new(self.left, y1, self.right, y2)
    }

    fn status_pill(&self) -> RectPx {
        if self.right.saturating_sub(self.left) < 264 {
            RectPx::default()
        } else {
            RectPx::new(self.right - 125, 30, self.right, 52)
        }
    }

    fn text(&self, dc: HDC, label: &str, rect: RectPx, font: usize, ink: RgbHex, alignment: u32) {
        if !self.visible(rect.y1, rect.y2) || rect.width() == 0 {
            return;
        }
        // SAFETY: The font is owned by this page. The paint DC restores its stock font on teardown.
        unsafe {
            let font = self.page.fonts[font];
            if !font.is_null() {
                SelectObject(dc, font.cast());
            }
            let mut metrics: TEXTMETRICW = zeroed();
            let slot_top = self.page.px(rect.y1);
            let slot_bottom = self.page.px(rect.y2);
            let (top, bottom) = if GetTextMetricsW(dc, &raw mut metrics) != 0 {
                let glyph_height = metrics.tmAscent + metrics.tmDescent;
                let height = (slot_bottom - slot_top).max(glyph_height + 2);
                let top = (slot_top + slot_bottom - height) / 2;
                (top, top + height)
            } else {
                (slot_top, slot_bottom)
            };
            draw_text_rect(
                dc,
                label,
                self.page.px(rect.x1),
                top,
                self.page.px(rect.x2),
                bottom,
                color_from_u32(ink),
                TEXT_FLAGS | alignment,
            );
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn shapes(&self, canvas: &mut PixelCanvas<'_>, downloads: &[Arc<DownloadViewItem>]) {
        if self.header {
            self.header_shapes(canvas);
            return;
        }
        if self.page.sections.is_empty() && self.visible(LIST_TOP, LIST_TOP + EMPTY_CARD_H_PX) {
            let card = self.rect(LIST_TOP, LIST_TOP + EMPTY_CARD_H_PX);
            paint_card(canvas, card, false);
            let center = card.center_x();
            let well = RectPx::new(
                center.saturating_sub(22),
                LIST_TOP + 34,
                center + 22,
                LIST_TOP + 78,
            );
            paint_rect_rounded(canvas, well, 12.0, colors::SURFACE_ELEVATED, 255);
            stroke_rect_rounded(canvas, well, 12.0, 1.0, colors::BORDER_SUBTLE, 255);
            icons::draw_downloads(
                canvas,
                center as f32,
                well.center_y() as f32,
                colors::TEXT_MUTED,
            );
        }
        for section in self.visible_sections() {
            let card = self.rect(section.top + SECTION_HEADING_H_PX, section.bottom);
            if !self.visible(card.y1, card.y2) {
                continue;
            }
            paint_card(canvas, card, section.day.is_none());
            let first = section
                .rows
                .partition_point(|row| self.page.px(row.bottom()) <= self.y1);
            for (offset, row) in section.rows[first..]
                .iter()
                .take_while(|row| self.page.px(row.top) < self.y2)
                .enumerate()
            {
                self.row_shapes(canvas, row, &downloads[row.index], first + offset > 0);
            }
        }
        if let Some(thumb) = self.page.scrollbar(self.right, self.view_height) {
            let rect = thumb.rect;
            paint_rect_rounded(
                canvas,
                RectPx::new(
                    rect.x1,
                    rect.y1 + self.page.scroll,
                    rect.x2,
                    rect.y2 + self.page.scroll,
                ),
                2.0,
                if self.page.scroll_grab.is_some() {
                    colors::ICON_MUTED
                } else {
                    colors::BORDER_STRONG
                },
                255,
            );
        }
        if let Some(rect) = self
            .page
            .toast_rect(self.left, self.right, self.view_height)
            && self.visible(rect.y1, rect.y2)
        {
            paint_rect_rounded(canvas, rect, 12.0, colors::SURFACE_ELEVATED, 255);
            stroke_rect_rounded(canvas, rect, 12.0, 1.0, colors::BORDER_STRONG, 255);
        }
    }

    fn row_shapes(
        &self,
        canvas: &mut PixelCanvas<'_>,
        row: &Row,
        item: &DownloadViewItem,
        divider: bool,
    ) {
        let g = RowGeometry::new(row, self.left, self.right);
        if divider && self.visible(row.top, row.top + 1) {
            canvas.h_line(
                to_i32(g.row.x1 + ROW_PAD).unwrap_or(0),
                to_i32(row.top).unwrap_or(0),
                to_i32(g.row.x2.saturating_sub(ROW_PAD)).unwrap_or(0),
                colors::BORDER_SUBTLE,
            );
        }
        let focused = self.focused && self.page.focused == Some(item.id);
        if focused || self.page.hovered == Some(row.index) {
            let highlight = RectPx::new(
                self.left + 5,
                row.top + 3,
                self.right.saturating_sub(5),
                row.bottom() - 3,
            );
            paint_rect_rounded(canvas, highlight, 9.0, colors::SURFACE_ROW_HOVER, 255);
            if focused {
                stroke_rect_rounded(canvas, highlight, 9.0, 1.0, colors::BORDER_STRONG, 255);
            }
        }
        if self.visible(g.icon.y1, g.icon.y2) {
            file_icon(
                canvas,
                g.icon,
                FileKind::from_name(&item.filename),
                item.status == DownloadViewStatus::Missing,
            );
        }
        if g.status.width() > 0 && self.visible(g.status.y1, g.status.y2) {
            let (fill, border, _) = status_colors(item.status);
            paint_rect_rounded(canvas, g.status, 12.0, fill, 255);
            stroke_rect_rounded(canvas, g.status, 12.0, 1.0, border, 255);
        }
        if transfer(item) {
            let progress = row.progress(self.left, self.right);
            if self.visible(progress.y1, progress.y2) {
                paint_progress(canvas, progress, item, self.phase);
            }
        }
        if self.visible(row.bottom() - 29, row.bottom()) {
            let quick = focused || self.page.hovered == Some(row.index);
            for (rect, _, action) in action_buttons(row, self.left, self.right, item, quick) {
                paint_button(canvas, rect, action == Some(DownloadAction::Cancel), false);
            }
        }
    }

    fn texts(&self, dc: HDC, downloads: &[Arc<DownloadViewItem>]) {
        if self.header {
            self.header_texts(dc, downloads.len());
            return;
        }
        if self.page.sections.is_empty() {
            self.text(
                dc,
                if downloads.is_empty() {
                    "No downloads yet"
                } else {
                    "No matching downloads"
                },
                self.rect(LIST_TOP + 89, LIST_TOP + 117),
                ROW_FONT,
                colors::TEXT_PRIMARY,
                DT_CENTER,
            );
            self.text(
                dc,
                if downloads.is_empty() {
                    "Files you download will appear here."
                } else {
                    "Try another search or filter."
                },
                self.rect(LIST_TOP + 118, LIST_TOP + 146),
                SMALL_FONT,
                colors::TEXT_MUTED,
                DT_CENTER,
            );
        }
        for section in self.visible_sections() {
            let heading_bottom = section.top + SECTION_HEADING_H_PX;
            if self.visible(section.top, heading_bottom) {
                let label = section.day.map_or_else(
                    || "In Progress".to_owned(),
                    |day| format_date_section_label(day, self.page.today),
                );
                let ink = if section.day.is_none() {
                    colors::SITE_AVATAR_HUES[5]
                } else {
                    colors::TEXT_SECONDARY
                };
                self.text(
                    dc,
                    &label,
                    self.rect(section.top, heading_bottom),
                    ROW_FONT,
                    ink,
                    0,
                );
            }
            if self.visible(heading_bottom, section.bottom) {
                let first = section
                    .rows
                    .partition_point(|row| self.page.px(row.bottom()) <= self.y1);
                for row in section.rows[first..]
                    .iter()
                    .take_while(|row| self.page.px(row.top) < self.y2)
                {
                    self.row_texts(dc, row, &downloads[row.index]);
                }
            }
        }
        if let Some(rect) = self
            .page
            .toast_rect(self.left, self.right, self.view_height)
            && let Some(feedback) = &self.page.feedback
        {
            let text = RectPx::new(
                rect.x1 + 14,
                rect.y1,
                rect.x2.saturating_sub(if feedback.undo { 74 } else { 14 }),
                rect.y2,
            );
            self.text(
                dc,
                &feedback.message,
                text,
                SMALL_FONT,
                colors::TEXT_PRIMARY,
                0,
            );
            if feedback.undo {
                let undo = RectPx::new(
                    rect.x2.saturating_sub(69),
                    rect.y1,
                    rect.x2.saturating_sub(14),
                    rect.y2,
                );
                self.text(
                    dc,
                    "Undo",
                    undo,
                    ROW_FONT,
                    colors::SITE_AVATAR_HUES[5],
                    DT_RIGHT,
                );
            }
        }
    }

    fn header_texts(&self, dc: HDC, download_count: usize) {
        let title_top = HEADER_TOP_PAD_PX;
        let title_rect = self.rect(title_top, title_top + HEADER_TITLE_H_PX);
        self.text(
            dc,
            "Downloads",
            title_rect,
            TITLE_FONT,
            colors::TEXT_PRIMARY,
            0,
        );
        if self.visible(56, 77) {
            let count = download_count;
            let summary = if count == 1 {
                "1 download".to_owned()
            } else {
                format!("{count} downloads")
            };
            self.text(
                dc,
                &summary,
                self.rect(56, 77),
                SMALL_FONT,
                colors::TEXT_SECONDARY,
                0,
            );
        }
        self.text(
            dc,
            "0 Blink Renderers",
            self.status_pill(),
            SMALL_FONT,
            colors::TEXT_MUTED,
            DT_CENTER,
        );
        let toolbar = Toolbar::new(self.left, self.right);
        self.text(
            dc,
            "Open folder",
            toolbar.folder,
            SMALL_FONT,
            colors::TEXT_SECONDARY,
            DT_CENTER,
        );
        self.text(
            dc,
            "Clear…",
            toolbar.clear,
            SMALL_FONT,
            colors::DANGER_GHOST_TEXT,
            DT_CENTER,
        );
        for (filter, rect) in toolbar.filters() {
            let ink = if self.page.filter == filter {
                colors::TEXT_PRIMARY
            } else {
                colors::TEXT_SECONDARY
            };
            self.text(dc, filter.label(), rect, SMALL_FONT, ink, DT_CENTER);
        }
    }

    fn header_shapes(&self, canvas: &mut PixelCanvas<'_>) {
        let pill = self.status_pill();
        paint_rect_rounded(canvas, pill, 11.0, colors::SURFACE_ELEVATED, 255);
        let toolbar = Toolbar::new(self.left, self.right);
        paint_rect_rounded(canvas, toolbar.search, 13.0, colors::OMNIBOX_FILL, 255);
        stroke_rect_rounded(
            canvas,
            toolbar.search,
            13.0,
            1.0,
            if self.page.search_focused {
                colors::ACCENT_INDIGO
            } else {
                colors::BORDER_DEFAULT
            },
            255,
        );
        paint_button(canvas, toolbar.folder, false, false);
        paint_button(canvas, toolbar.clear, true, false);
        for (filter, rect) in toolbar.filters() {
            paint_button(canvas, rect, false, self.page.filter == filter);
        }
    }

    fn visible_sections(&self) -> impl Iterator<Item = &Section> {
        let first = self
            .page
            .sections
            .partition_point(|section| self.page.px(section.bottom) <= self.y1);
        self.page.sections[first..]
            .iter()
            .take_while(|section| self.page.px(section.top) < self.y2)
    }

    fn row_texts(&self, dc: HDC, row: &Row, item: &DownloadViewItem) {
        let g = RowGeometry::new(row, self.left, self.right);
        let (font, name_ink) = if item.status == DownloadViewStatus::Missing {
            (STRIKE_FONT, colors::TEXT_MUTED)
        } else {
            (ROW_FONT, colors::TEXT_PRIMARY)
        };
        self.text(dc, &item.filename, g.name, font, name_ink, 0);
        let (_, _, status_ink) = status_colors(item.status);
        let label = item.status.label();
        self.text(dc, label, g.status, SMALL_FONT, status_ink, DT_CENTER);
        if transfer(item) && self.visible(g.detail.y1, g.detail.y2) {
            let detail = format_transfer(item);
            let (detail, ink) = if g.status.width() == 0 {
                (format!("{label}  ·  {detail}"), status_ink)
            } else {
                (detail, colors::TEXT_SECONDARY)
            };
            self.text(dc, &detail, g.detail, SMALL_FONT, ink, 0);
        }
        if self.visible(g.source.y1, g.source.y2) {
            let source = source_domain(&item.url);
            let source = if transfer(item) {
                format!("{}  ·  {source}", format_local_time_hhmm(row.local_secs))
            } else if g.time.width() == 0 {
                let time = format_local_time_hhmm(row.local_secs);
                format!("{label}  ·  {}  ·  {time}  ·  {source}", disk_size(item))
            } else {
                format!("{}  ·  {source}", disk_size(item))
            };
            self.text(dc, &source, g.source, SMALL_FONT, colors::TEXT_MUTED, 0);
            if g.time.width() > 0 {
                self.text(
                    dc,
                    &format_local_time_hhmm(row.local_secs),
                    g.time,
                    SMALL_FONT,
                    colors::TEXT_MUTED,
                    DT_RIGHT,
                );
            }
        }
        if self.visible(row.bottom() - 29, row.bottom()) {
            let quick = (self.focused && self.page.focused == Some(item.id))
                || self.page.hovered == Some(row.index);
            for (rect, label, action) in action_buttons(row, self.left, self.right, item, quick) {
                let ink = if action == Some(DownloadAction::Cancel) {
                    colors::DANGER_GHOST_TEXT
                } else {
                    colors::TEXT_SECONDARY
                };
                self.text(dc, label, rect, SMALL_FONT, ink, DT_CENTER);
            }
        }
    }
}

fn paint_card(canvas: &mut PixelCanvas<'_>, rect: RectPx, active: bool) {
    paint_rect_rounded(canvas, rect, CARD_RADIUS_PX, colors::SURFACE_CARD, 255);
    let border = if active {
        lerp_rgb(colors::BORDER_DEFAULT, colors::ACCENT_INDIGO, 0.38)
    } else {
        colors::BORDER_SUBTLE
    };
    stroke_rect_rounded(canvas, rect, CARD_RADIUS_PX, 1.0, border, 255);
}

#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
pub(super) fn paint(hdc: HDC, hwnd: HWND, state: &SharedWindowState, body_top: i32, damage: &RECT) {
    let page = &state.downloads_page;
    let width = to_i32(state.client_width_px).unwrap_or(0);
    let height = to_i32(state.client_height_px).unwrap_or(0);
    let mut band_top = damage.top.max(body_top);
    let bottom = damage.bottom.min(height);
    let buffer_height = (bottom - band_top).min(BAND_HEIGHT);
    if width <= 0 || buffer_height <= 0 {
        return;
    }
    let (left, right) = page.bounds(state.client_width_px);
    let origin = body_top - page.px(page.scroll);
    let view_height = page.logical(u32::try_from(height - body_top).unwrap_or(0));
    let phase = page
        .animation
        .map_or(0.5, |start| (start.elapsed().as_secs_f32() / 2.0).fract());
    let scale = page.dpi.max(1) as f32 / DEFAULT_DPI as f32;
    // SAFETY: This bounded scratch DIB is selected into a private DC on the UI thread.
    // Flush GDI before each CPU draw. Restore the DC before deleting GDI objects.
    unsafe {
        let mem_dc = CreateCompatibleDC(hdc);
        if mem_dc.is_null() {
            return;
        }
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap_or(40);
        bmi.bmiHeader.biWidth = width;
        bmi.bmiHeader.biHeight = -buffer_height;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;
        let mut bits: *mut c_void = ptr::null_mut();
        let bitmap = CreateDIBSection(
            mem_dc,
            &raw const bmi,
            DIB_RGB_COLORS,
            &raw mut bits,
            ptr::null_mut(),
            0,
        );
        if bitmap.is_null() || bits.is_null() {
            if !bitmap.is_null() {
                DeleteObject(bitmap.cast());
            }
            DeleteDC(mem_dc);
            return;
        }
        let saved = SaveDC(mem_dc);
        SelectObject(mem_dc, bitmap.cast());
        let byte_len =
            usize::try_from(width).unwrap_or(0) * usize::try_from(buffer_height).unwrap_or(0) * 4;
        let focused = GetFocus() == hwnd;
        let header_edge = body_top + page.px(HEADER_BOTTOM);
        while band_top < bottom {
            let header = band_top < header_edge;
            let end = if header {
                bottom.min(header_edge)
            } else {
                bottom
            };
            let band_height = (end - band_top).min(buffer_height);
            let y1 = band_top - if header { body_top } else { origin };
            let band = Band {
                page,
                left,
                right,
                y1,
                y2: y1 + band_height,
                phase,
                focused,
                view_height,
                header,
            };
            GdiFlush();
            {
                let pixels = std::slice::from_raw_parts_mut(bits.cast::<u8>(), byte_len);
                let mut canvas = PixelCanvas::new(
                    pixels,
                    state.client_width_px,
                    u32::try_from(buffer_height).unwrap_or(0),
                );
                canvas.clear(colors::NATIVE_HOME_BG);
                canvas.set_transform(scale, y1);
                band.shapes(&mut canvas, &state.downloads);
            }
            SetViewportOrgEx(mem_dc, 0, -y1, ptr::null_mut());
            band.texts(mem_dc, &state.downloads);
            SetViewportOrgEx(mem_dc, 0, 0, ptr::null_mut());
            BitBlt(hdc, 0, band_top, width, band_height, mem_dc, 0, 0, SRCCOPY);
            band_top += band_height;
        }
        RestoreDC(mem_dc, saved);
        DeleteObject(bitmap.cast());
        DeleteDC(mem_dc);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Band, DownloadViewItem, DownloadViewStatus, DownloadsPage, ROW_FONT, SMALL_FONT,
        STRIKE_FONT, colors, format_transfer, known_total, local_seconds, same_layout,
        source_domain,
    };
    use crate::history_layout::format_date_section_label;
    use crate::theme::RectPx;
    use std::{ptr, sync::Arc};
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
        DeleteDC, DeleteObject, GdiFlush, SelectObject,
    };

    fn item(id: u64, status: DownloadViewStatus, timestamp_secs: i64) -> Arc<DownloadViewItem> {
        Arc::new(DownloadViewItem {
            id,
            operation_id: status.is_active().then_some(id),
            can_resume: status == DownloadViewStatus::Paused,
            private: false,
            mime_type: String::new(),
            started_at_secs: timestamp_secs,
            filename: "gypsy_jpg.webp".to_owned(),
            url: "https://user:secret@cdn.discordapp.com/photo.webp?q=signature".to_owned(),
            target_path: "gypsy_jpg.webp".to_owned(),
            status,
            timestamp_secs,
            bytes_received: 8 * 1024 * 1024,
            total_bytes: Some(32 * 1024 * 1024),
            bytes_per_second: Some(1024 * 1024),
        })
    }

    #[test]
    fn downloads_group_by_date_and_keep_progress_updates_in_place() {
        use DownloadViewStatus::{Completed, InProgress, Missing, Paused};
        let now = 1_796_234_400;
        let fixtures = [
            item(1, Completed, now - 86_400),
            item(2, Paused, now),
            item(3, Completed, now),
            item(4, InProgress, now + 1),
            item(5, Missing, now - 86_400 * 3),
        ];
        let mut page = DownloadsPage::default();
        page.set_dpi(96);
        page.rebuild(&fixtures);
        assert_eq!(
            page.rows().map(|row| row.index).collect::<Vec<_>>(),
            [3, 1, 2, 0, 4]
        );
        let today = local_seconds(now).div_euclid(86_400);
        assert_eq!(
            format_date_section_label(page.sections[1].day.unwrap(), today),
            "Today"
        );
        assert_eq!(
            format_date_section_label(page.sections[2].day.unwrap(), today),
            "Yesterday"
        );
        assert_eq!(source_domain(&fixtures[0].url), "cdn.discordapp.com");
        let mut updated = fixtures.clone();
        Arc::make_mut(&mut updated[3]).bytes_received += 1024;
        assert!(same_layout(&fixtures, &updated));
        Arc::make_mut(&mut updated[3]).status = Completed;
        assert!(!same_layout(&fixtures, &updated));
        assert_eq!(
            format_transfer(&fixtures[3]),
            "8.0 MB of 32.0 MB (25%)  ·  1.0 MB/s  ·  24s left"
        );
        assert_eq!(
            known_total(&DownloadViewItem {
                total_bytes: Some(0),
                ..(*fixtures[3]).clone()
            }),
            None
        );
        assert!(page.focus_step(&fixtures, true, 320));
        assert_eq!(page.focused(), Some(5));
        assert!(page.focus_step(&fixtures, true, 320));
        assert_eq!(page.focused(), Some(1));
        let row = page.rows().find(|row| row.index == 0).unwrap();
        let y = row.top - page.scroll + 5;
        assert_eq!(page.hit(200, y, 1000), Some(0));
        assert_eq!(page.hit(5, y, 1000), None);
        let (_, right) = page.bounds(1000);
        let thumb = page.scrollbar(right, 320).unwrap();
        assert!(page.grab_scrollbar(thumb.rect.center_x(), thumb.rect.center_y(), 1000, 320));
        page.drag_scrollbar(0, 1000, 320);
        assert_eq!(page.scroll, 0);
    }

    #[test]
    fn downloads_filter_combines_source_query_and_category() {
        let date = 1_796_234_400;
        let fixtures = [
            item(1, DownloadViewStatus::Completed, date),
            item(2, DownloadViewStatus::InProgress, date),
        ];
        let mut page = DownloadsPage::default();
        page.filter = super::Filter::Active;
        page.rebuild(&fixtures);
        assert_eq!(page.rows().map(|row| row.index).collect::<Vec<_>>(), [1]);
        assert!(page.set_query("DISCORDAPP".into(), &fixtures));
        assert_eq!(page.rows().count(), 1);
        assert!(page.set_query("ZIP".into(), &fixtures));
        assert_eq!(page.rows().count(), 0);
        page.filter = super::Filter::Images;
        assert!(page.set_query(".WEBP".into(), &fixtures));
        assert_eq!(page.rows().count(), 2);
    }

    #[test]
    fn downloads_text_keeps_descender_pixels_at_100_125_and_150_percent() {
        const WIDTH: usize = 370;
        const HEIGHT: usize = 80;
        // SAFETY: The test owns the memory DC and DIB on this thread. Flush before reading pixels.
        unsafe {
            let dc = CreateCompatibleDC(ptr::null_mut());
            assert!(!dc.is_null());
            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader.biSize = u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap();
            bmi.bmiHeader.biWidth = i32::try_from(WIDTH).unwrap();
            bmi.bmiHeader.biHeight = -i32::try_from(HEIGHT).unwrap();
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;
            let mut bits = ptr::null_mut();
            let bitmap = CreateDIBSection(
                dc,
                &raw const bmi,
                DIB_RGB_COLORS,
                &raw mut bits,
                ptr::null_mut(),
                0,
            );
            assert!(!bitmap.is_null() && !bits.is_null());
            let old_bitmap = SelectObject(dc, bitmap.cast());
            let mut page = DownloadsPage::default();
            for dpi in [96, 120, 144] {
                page.set_dpi(dpi);
                let band = Band {
                    page: &page,
                    left: 0,
                    right: 240,
                    y1: 0,
                    y2: 80,
                    phase: 0.0,
                    focused: false,
                    view_height: 80,
                    header: false,
                };
                for (font, text) in [
                    (ROW_FONT, "gypsy_jpg.webp"),
                    (STRIKE_FONT, "gypsy_jpg.webp"),
                    (SMALL_FONT, "cdn.gypsy_jpg.example  ·  9.6 MB"),
                ] {
                    let draw = |top, bottom| {
                        let pixels = bits.cast::<u8>();
                        pixels.write_bytes(0, WIDTH * HEIGHT * 4);
                        band.text(
                            dc,
                            text,
                            RectPx::new(0, top, 240, bottom),
                            font,
                            colors::WHITE,
                            0,
                        );
                        GdiFlush();
                        std::slice::from_raw_parts(pixels, WIDTH * HEIGHT * 4).to_vec()
                    };
                    let actual = draw(16, 36);
                    assert!(actual.iter().any(|&byte| byte > 0));
                    assert_eq!(actual, draw(4, 48), "clipped at {dpi} DPI for {text}");
                }
                // Select a stock font before rebuilding at the next DPI.
                let stock_font = windows_sys::Win32::Graphics::Gdi::GetStockObject(
                    windows_sys::Win32::Graphics::Gdi::DEFAULT_GUI_FONT,
                );
                SelectObject(dc, stock_font);
            }
            SelectObject(dc, old_bitmap);
            DeleteObject(bitmap.cast());
            DeleteDC(dc);
        }
    }
}
