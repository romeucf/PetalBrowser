//! Native GDI Downloads page. Layout, painting, scrolling, and hit-testing use the same rows.

use super::history_view::{current_unix_secs, draw_text_rect, paint_rect_rounded, stroke_rect_rounded};
use super::*;
use crate::history_layout::{
    AVATAR_SIZE_PX, EMPTY_CARD_H_PX, HEADER_TITLE_H_PX, HEADER_TOP_PAD_PX, SECTION_GAP_PX,
    SECTION_HEADING_H_PX, container_bounds, format_date_section_label, format_local_time_hhmm,
};
use crate::theme::{AVATAR_RADIUS_PX, CARD_RADIUS_PX, RectPx};
use crate::{DownloadViewItem, DownloadViewStatus};
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::Graphics::Gdi::{
    DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, GetTextMetricsW,
    TEXTMETRICW,
};
use windows_sys::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx,
};

pub(super) const PROGRESS_TIMER: usize = 0x5048;
const BAND_HEIGHT: i32 = 64;
const LIST_TOP: u32 = 108;
const ROW_HEIGHT: u32 = 64;
const TRANSFER_HEIGHT: u32 = 82;
const ROW_PAD: u32 = 16;
const STATUS_WIDTH: u32 = 100;
const STATUS_HEIGHT: u32 = 24;
const SECONDS_PER_DAY: i64 = 86_400;
const WINDOWS_EPOCH_SECS: i64 = 11_644_473_600;
const FILETIME_TICKS_PER_SEC: u64 = 10_000_000;

#[derive(Default)]
pub(super) struct DownloadsPage {
    sections: Vec<Section>,
    content_height: u32,
    scroll: u32,
    pub(super) hovered: Option<usize>,
    focused: Option<usize>,
    dpi: u32,
    fonts: [HFONT; 4],
    animation: Option<Instant>,
    today: i64,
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

impl Row {
    fn bottom(&self) -> u32 {
        self.top + self.height
    }

    fn progress(&self, left: u32, right: u32) -> RectPx {
        RectPx::new(left + 60, self.top + 62, right.saturating_sub(ROW_PAD), self.top + 68)
    }
}

impl DownloadsPage {
    fn rows(&self) -> impl DoubleEndedIterator<Item = &Row> {
        self.sections.iter().flat_map(|section| &section.rows)
    }

    pub(super) fn rebuild(&mut self, downloads: &[DownloadViewItem]) {
        self.today = local_seconds(current_unix_secs()).div_euclid(SECONDS_PER_DAY);
        self.hovered = None;
        self.focused = None;
        self.sections.clear();
        let mut order: Vec<_> = downloads
            .iter()
            .enumerate()
            .map(|(index, item)| (index, transfer(item), local_seconds(item.timestamp_secs)))
            .collect();
        order.sort_by_key(|&(_, transferring, secs)| {
            (std::cmp::Reverse(transferring), std::cmp::Reverse(secs))
        });
        for (index, transferring, local_secs) in order {
            let day = (!transferring).then_some(local_secs.div_euclid(SECONDS_PER_DAY));
            if self.sections.last().is_none_or(|section| section.day != day) {
                let top = self.sections.last().map_or(LIST_TOP, |s| s.bottom + SECTION_GAP_PX);
                self.sections.push(Section {
                    day,
                    top,
                    bottom: top + SECTION_HEADING_H_PX,
                    rows: Vec::new(),
                });
            }
            if let Some(section) = self.sections.last_mut() {
                let height = if transferring { TRANSFER_HEIGHT } else { ROW_HEIGHT };
                section.rows.push(Row { index, top: section.bottom, height, local_secs });
                section.bottom += height;
            }
        }
        self.content_height = self.sections.last().map_or(LIST_TOP + EMPTY_CARD_H_PX, |s| s.bottom) + 28;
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
        self.scroll = self.scroll.min(self.content_height.saturating_sub(self.logical(body_height)));
    }

    pub(super) fn scroll(&mut self, delta: i32, body_height: u32) -> bool {
        let before = self.scroll;
        self.scroll = self.scroll.saturating_add_signed(delta);
        self.clamp_scroll(body_height);
        if before != self.scroll {
            self.hovered = None;
        }
        before != self.scroll
    }

    pub(super) fn hit(&self, x: u32, y: u32, width: u32) -> Option<usize> {
        let (left, right) = self.bounds(width);
        let (x, y) = (self.logical(x), self.logical(y).saturating_add(self.scroll));
        if x < left + 5 || x >= right.saturating_sub(5) {
            return None;
        }
        self.rows().find(|row| y >= row.top && y < row.bottom()).map(|row| row.index)
    }

    pub(super) fn focus_step(
        &mut self, downloads: &[DownloadViewItem], reverse: bool, body_height: u32,
    ) -> bool {
        let mut after_focus = self.focused.is_none();
        let rows = self.rows();
        let mut rows = if reverse { EitherRows::Reverse(rows.rev()) } else { EitherRows::Forward(rows) };
        let next = rows.find(|row| {
            if after_focus && downloads[row.index].can_open() {
                return true;
            }
            after_focus |= self.focused == Some(row.index);
            false
        }).map(|row| (row.index, row.top, row.bottom()));
        self.focused = next.map(|(index, _, _)| index);
        if let Some((_, top, bottom)) = next {
            let view_height = self.logical(body_height);
            if top < self.scroll {
                self.scroll = top;
            } else if bottom > self.scroll + view_height {
                self.scroll = bottom.saturating_sub(view_height).min(top);
            }
        }
        next.is_some()
    }

    pub(super) fn focused(&self) -> Option<usize> {
        self.focused
    }

    pub(super) fn clear_focus(&mut self) {
        self.focused = None;
    }
}

impl Drop for DownloadsPage {
    fn drop(&mut self) {
        self.release_fonts();
    }
}

// Both directions use the same visual row order as the painter.
enum EitherRows<I, R> {
    Forward(I),
    Reverse(R),
}

impl<T, I: Iterator<Item = T>, R: Iterator<Item = T>> Iterator for EitherRows<I, R> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        match self {
            Self::Forward(rows) => rows.next(),
            Self::Reverse(rows) => rows.next(),
        }
    }
}

fn local_seconds(unix_secs: i64) -> i64 {
    let Some(ticks) = unix_secs.checked_add(WINDOWS_EPOCH_SECS)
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
        let adjusted_ticks = (u64::from(adjusted.dwHighDateTime) << 32) | u64::from(adjusted.dwLowDateTime);
        i64::try_from(adjusted_ticks / FILETIME_TICKS_PER_SEC).unwrap_or(0) - WINDOWS_EPOCH_SECS
    }
}

fn transfer(item: &DownloadViewItem) -> bool {
    matches!(item.status, DownloadViewStatus::InProgress | DownloadViewStatus::Paused)
}

fn known_total(item: &DownloadViewItem) -> Option<u64> {
    item.total_bytes.filter(|&total| total > 0)
}

fn indeterminate(item: &DownloadViewItem) -> bool {
    item.status == DownloadViewStatus::InProgress && known_total(item).is_none()
}

pub(super) fn same_layout(a: &[DownloadViewItem], b: &[DownloadViewItem]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| {
        a.target_path == b.target_path && a.filename == b.filename && a.url == b.url
            && a.timestamp_secs == b.timestamp_secs && a.status == b.status
    })
}

pub(super) fn update_progress(
    hwnd: HWND, state: &mut SharedWindowState, downloads: Vec<DownloadViewItem>,
) {
    for row in state.downloads_page.rows() {
        if state.downloads[row.index] != downloads[row.index] {
            invalidate_row(hwnd, state, row, false);
        }
    }
    state.downloads = downloads;
    sync_timer(hwnd, state);
}

pub(super) fn sync_timer(hwnd: HWND, state: &mut SharedWindowState) {
    let animate = state.showing_native_home && state.native_home_show_downloads
        && state.chrome_motion.enabled && state.downloads.iter().any(indeterminate);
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
        for row in state.downloads_page.rows() {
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
    let offset = body_top - page.px(page.scroll);
    let rect = RECT {
        left: page.px(rect.x1),
        right: page.px(rect.x2),
        top: (page.px(rect.y1) + offset).max(body_top),
        bottom: (page.px(rect.y2) + offset).min(to_i32(state.client_height_px).unwrap_or(0)),
    };
    if rect.bottom > rect.top && rect.right > rect.left {
        // SAFETY: Invalidation queues paint of only the visible damage on the parent.
        unsafe { InvalidateRect(hwnd, &raw const rect, 0) };
    }
}

pub(super) fn body_top(state: &SharedWindowState) -> u32 {
    if state.is_fullscreen { 0 } else { state.chrome_height() }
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
                let _ = write!(detail, "  ·  {}h {}m left", seconds / 3600, seconds % 3600 / 60);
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
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https" | "ftp") {
        return "Local file".to_owned();
    }
    let host = petal_core::extract_host_from_url(url);
    if host.is_empty() { "Local file".to_owned() } else { host }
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
        match name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).as_deref() {
            Some("webp" | "png" | "jpg" | "jpeg" | "gif" | "bmp" | "svg" | "avif" | "heic" | "tiff" | "ico") => Self::Image,
            Some("zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz") => Self::Archive,
            Some("exe" | "msi" | "msix" | "appx" | "msixbundle") => Self::Installer,
            Some("pdf" | "doc" | "docx" | "txt" | "rtf" | "odt" | "epub" | "xls" | "xlsx" | "csv" | "ppt" | "pptx") => Self::Document,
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
        DownloadViewStatus::InProgress => (colors::SURFACE_ELEVATED, colors::ACCENT_INDIGO, colors::SITE_AVATAR_HUES[5]),
        DownloadViewStatus::Paused => (colors::SURFACE_ELEVATED, colors::BORDER_STRONG, colors::SITE_AVATAR_HUES[2]),
        DownloadViewStatus::Completed => (colors::SURFACE_ELEVATED, colors::BORDER_SUBTLE, colors::SITE_AVATAR_HUES[1]),
        DownloadViewStatus::Failed => (colors::DANGER_GHOST_BG, colors::DANGER_GHOST_BORDER, colors::DANGER_GHOST_TEXT),
        DownloadViewStatus::Canceled | DownloadViewStatus::Missing => (colors::SURFACE_CARD, colors::BORDER_SUBTLE, colors::TEXT_MUTED),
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
            let top = row.top + (row.height - STATUS_HEIGHT) / 2;
            RectPx::new(text_right - STATUS_WIDTH, top, text_right, top + STATUS_HEIGHT)
        } else {
            RectPx::default()
        };
        let detail_right = if wide { status.x1 - 14 } else { text_right };
        let has_date_column = wide && row.height == ROW_HEIGHT;
        let source_right = if has_date_column { detail_right - 114 } else { detail_right };
        let time = if has_date_column {
            RectPx::new(source_right + 12, row.top + 32, detail_right, row.top + 54)
        } else {
            RectPx::default()
        };
        let avatar_left = left + ROW_PAD;
        let avatar_top = row.top + 16;
        Self {
            row: RectPx::new(left, row.top, right, row.bottom()),
            icon: RectPx::new(avatar_left, avatar_top, avatar_left + AVATAR_SIZE_PX, avatar_top + AVATAR_SIZE_PX),
            name: RectPx::new(text_left, row.top + 8, detail_right, row.top + 32),
            detail: RectPx::new(text_left, row.top + 31, detail_right, row.top + 53),
            source: if row.height == TRANSFER_HEIGHT {
                RectPx::new(text_left, row.top + 45, detail_right, row.top + 63)
            } else {
                RectPx::new(text_left, row.top + 31, source_right, row.top + 53)
            },
            time,
            status,
        }
    }
}
