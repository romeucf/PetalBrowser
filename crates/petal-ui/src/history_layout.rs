//! Pure-Rust responsive layout, date grouping, and hit-testing for the native zero-renderer
//! Browsing History surface (`petal://history`, `Ctrl+H`).

#![forbid(unsafe_code)]

use crate::native_home::HistoryViewItem;
use crate::theme::{RectPx, RgbHex};

/// Maximum logical width of the centered History content column.
pub const HISTORY_MAX_CONTENT_WIDTH_PX: u32 = 880;
/// Minimum logical width of the centered History content column.
pub const HISTORY_MIN_CONTENT_WIDTH_PX: u32 = 280;
/// Logical height of each browsing history entry row inside a date card.
pub const HISTORY_ROW_HEIGHT_PX: u32 = 58;
/// Logical height of the pill-shaped search input container.
pub const HISTORY_SEARCH_HEIGHT_PX: u32 = 38;

pub(crate) const HEADER_TOP_PAD_PX: u32 = 24;
pub(crate) const HEADER_TITLE_H_PX: u32 = 32;
const HEADER_SEARCH_GAP_PX: u32 = 14;
const HEADER_BOTTOM_PAD_PX: u32 = 16;
const TIMELINE_TOP_GAP_PX: u32 = 14;
pub(crate) const SECTION_HEADING_H_PX: u32 = 26;
pub(crate) const SECTION_GAP_PX: u32 = 22;
const CLEAR_BTN_W_PX: u32 = 114;
const CLEAR_BTN_H_PX: u32 = 32;
pub(crate) const AVATAR_SIZE_PX: u32 = 30;
const DELETE_BTN_SIZE_PX: u32 = 28;
const TIME_COL_W_PX: u32 = 68;
const FOOTER_TOP_GAP_PX: u32 = 20;
const FOOTER_H_PX: u32 = 24;
const FOOTER_BOTTOM_PAD_PX: u32 = 28;
pub(crate) const EMPTY_CARD_H_PX: u32 = 192;

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Interactive hit target inside the native History view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryPageHit {
    /// Destructive `"Clear History"` button in the sticky header.
    ClearHistory,
    /// Rounded search bar container.
    SearchBox,
    /// Clear (`×`) button inside the search bar when a query is active.
    ClearSearch,
    /// `"Clear search"` ghost CTA inside the no-matches empty state card.
    EmptyClearSearch,
    /// Primary clickable body of a history entry row (opens URL).
    Entry(usize),
    /// Trailing delete (`×`) button of a history entry row.
    DeleteEntry(usize),
}

/// Computed logical coordinates for a single row inside a grouped date card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRowLayout {
    /// Index into the source `history: &[HistoryViewItem]` slice.
    pub entry_index: usize,
    /// Row bounding box in document-space logical pixels.
    pub row_rect: RectPx,
    /// `30x30` rounded favicon / domain-initial badge rectangle.
    pub avatar_rect: RectPx,
    /// Left X bound for title and display URL text.
    pub text_x1: u32,
    /// Right X bound for title and display URL text.
    pub text_x2: u32,
    /// Right-aligned local timestamp column rectangle.
    pub time_rect: RectPx,
    /// Trailing `28x28` delete (`×`) button rectangle.
    pub delete_btn: RectPx,
    /// Formatted local visit time (e.g., `"5:14 PM"`).
    pub time_label: String,
}

/// Grouped chronological date section card (`Today`, `Yesterday`, or formatted date).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryDateSection {
    /// Section heading text (`"Today"`, `"Yesterday"`, `"Mon, Nov 30"`, etc.).
    pub label: String,
    /// Number of entries in this date group.
    pub count: usize,
    /// Document-space Y coordinate of the section heading.
    pub heading_y: u32,
    /// Document-space bounding box of the rounded surface card containing `rows`.
    pub card_rect: RectPx,
    /// Positioned entry rows inside this date card.
    pub rows: Vec<HistoryRowLayout>,
}

/// Computed logical geometry for the native History surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryPageLayout {
    /// Centered container left coordinate.
    pub left: u32,
    /// Centered container right coordinate.
    pub right: u32,
    /// Centered container width.
    pub content_w: u32,
    /// Top Y coordinate of the sticky header row.
    pub header_top_y: u32,
    /// `"History"` title rectangle.
    pub title_rect: RectPx,
    /// Count pill badge rectangle beside the heading.
    pub count_pill_rect: RectPx,
    /// Low-contrast `"0 Blink Renderers"` pill badge (omitted on very narrow viewports).
    pub status_pill_rect: Option<RectPx>,
    /// Destructive `"Clear History"` pill button (present when history is non-empty).
    pub clear_btn: Option<RectPx>,
    /// Outer rounded search input pill rectangle.
    pub search_rect: RectPx,
    /// Center X coordinate of the leading search magnifying glass icon.
    pub search_icon_cx: u32,
    /// Inner bounds for the native Win32 child `EDIT` control.
    pub search_edit_rect: RectPx,
    /// Trailing search clear (`×`) button (present when search query is non-empty).
    pub search_clear_btn: Option<RectPx>,
    /// Bottom Y coordinate of the sticky header band (scroll viewport clips below this Y).
    pub header_bottom_y: u32,
    /// Starting document-space Y coordinate of the scrollable timeline.
    pub timeline_top_y: u32,
    /// Chronological date sections when `history` is non-empty.
    pub sections: Vec<HistoryDateSection>,
    /// Empty-state card rectangle when `history` is empty.
    pub empty_card_rect: Option<RectPx>,
    /// `"Clear search"` ghost CTA inside the empty card when a search query yielded 0 matches.
    pub empty_clear_search_btn: Option<RectPx>,
    /// Document-space Y coordinate of the muted local-storage footer caption.
    pub footer_y: u32,
    /// Total scrollable logical height of the timeline content below `header_bottom_y`.
    pub total_timeline_height: u32,
}

pub(crate) fn container_bounds(chrome_width: u32) -> (u32, u32, u32) {
    let content_w = chrome_width
        .saturating_sub(64)
        .clamp(HISTORY_MIN_CONTENT_WIDTH_PX, HISTORY_MAX_CONTENT_WIDTH_PX);
    let left = chrome_width.saturating_sub(content_w) / 2;
    let right = left.saturating_add(content_w);
    (left, right, content_w)
}

/// Computes the sticky search bar outer pill, child `EDIT` rect, and optional clear button
/// without allocating timeline section cards.
pub fn history_search_bounds(
    chrome_width: u32,
    chrome_top: u32,
    has_query: bool,
) -> (RectPx, RectPx, Option<RectPx>) {
    let (left, right, _) = container_bounds(chrome_width);
    let search_y1 = chrome_top
        .saturating_add(HEADER_TOP_PAD_PX)
        .saturating_add(HEADER_TITLE_H_PX)
        .saturating_add(HEADER_SEARCH_GAP_PX);
    let search_y2 = search_y1.saturating_add(HISTORY_SEARCH_HEIGHT_PX);
    let search_rect = RectPx::new(left, search_y1, right, search_y2);

    let clear_size = 24_u32;
    let clear_btn = if has_query {
        let cy1 = search_y1.saturating_add((HISTORY_SEARCH_HEIGHT_PX - clear_size) / 2);
        Some(RectPx::new(
            right.saturating_sub(clear_size + 7),
            cy1,
            right.saturating_sub(7),
            cy1.saturating_add(clear_size),
        ))
    } else {
        None
    };

    let edit_left = left.saturating_add(38);
    let edit_right = clear_btn
        .map_or_else(|| right.saturating_sub(14), |c| c.x1.saturating_sub(6))
        .max(edit_left.saturating_add(40));
    let edit_h = 20_u32;
    let edit_top = search_y1.saturating_add((HISTORY_SEARCH_HEIGHT_PX - edit_h) / 2);
    let search_edit_rect = RectPx::new(
        edit_left,
        edit_top,
        edit_right,
        edit_top.saturating_add(edit_h),
    );

    (search_rect, search_edit_rect, clear_btn)
}

/// Formats a URL for secondary single-line display while preserving query strings and `&`.
pub fn format_display_url(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let without_www = without_scheme
        .strip_prefix("www.")
        .unwrap_or(without_scheme);
    if let Some((host, rest)) = without_www.split_once('/') {
        if rest.is_empty() {
            return host.to_owned();
        }
    }
    without_www.to_owned()
}

/// Extracts a deterministic uppercase domain initial and Password Manager accent hue.
///
/// Returns `None` for non-host schemes (`about:`, `file:///`, etc.) so the renderer can fall
/// back to a crisp globe icon.
pub fn domain_fallback_badge(url: &str) -> Option<(char, RgbHex)> {
    let trimmed = url.trim();
    if !trimmed.contains("://") || trimmed.starts_with("file://") {
        return None;
    }
    let host = petal_core::extract_host_from_url(trimmed);
    let clean_host = host.strip_prefix("www.").unwrap_or(&host);
    let initial = clean_host
        .chars()
        .find(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())?;
    let mut hash: u32 = 0;
    for byte in clean_host.as_bytes() {
        hash = hash
            .wrapping_shl(5)
            .wrapping_sub(hash)
            .wrapping_add(u32::from(byte.to_ascii_lowercase()));
    }
    let palette = crate::theme::colors::SITE_AVATAR_HUES;
    let hue = palette[(hash as usize) % palette.len()];
    Some((initial, hue))
}

fn civil_from_days(days_since_epoch: i64) -> (i32, u8, u8) {
    let z = days_since_epoch.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (
        i32::try_from(year).unwrap_or(1970),
        u8::try_from(m).unwrap_or(1),
        u8::try_from(d).unwrap_or(1),
    )
}

/// Formats a local calendar day number (days since Unix epoch) relative to `today_day`.
pub fn format_date_section_label(entry_day: i64, today_day: i64) -> String {
    if entry_day >= today_day {
        return "Today".to_owned();
    }
    if entry_day == today_day - 1 {
        return "Yesterday".to_owned();
    }
    let (entry_year, entry_month, entry_dom) = civil_from_days(entry_day);
    let (today_year, _, _) = civil_from_days(today_day);
    let weekday_idx = usize::try_from((entry_day + 4).rem_euclid(7)).unwrap_or(0);
    let month_idx = usize::from(entry_month.saturating_sub(1)).min(11);
    let wd = WEEKDAYS[weekday_idx];
    let mon = MONTHS[month_idx];
    if entry_year == today_year {
        format!("{wd}, {mon} {entry_dom}")
    } else {
        format!("{wd}, {mon} {entry_dom}, {entry_year}")
    }
}

/// Formats a local Unix timestamp into concise 12-hour `H:MM AM/PM` time.
pub fn format_local_time_hhmm(local_secs: i64) -> String {
    let sec_of_day = local_secs.rem_euclid(86_400);
    let hour24 = sec_of_day / 3_600;
    let minute = (sec_of_day % 3_600) / 60;
    let (hour12, suffix) = match hour24 {
        0 => (12, "AM"),
        1..=11 => (hour24, "AM"),
        12 => (12, "PM"),
        _ => (hour24 - 12, "PM"),
    };
    format!("{hour12}:{minute:02} {suffix}")
}

impl HistoryPageLayout {
    /// Computes deterministic logical coordinates for the History header and timeline.
    #[allow(clippy::too_many_lines)]
    pub fn compute(
        chrome_width: u32,
        chrome_top: u32,
        history: &[HistoryViewItem],
        search_query: &str,
        now_unix_secs: i64,
        local_utc_offset_secs: i64,
    ) -> Self {
        let (left, right, content_w) = container_bounds(chrome_width);
        let header_top_y = chrome_top.saturating_add(HEADER_TOP_PAD_PX);

        let title_w = 88_u32;
        let title_rect = RectPx::new(
            left,
            header_top_y,
            left.saturating_add(title_w),
            header_top_y.saturating_add(HEADER_TITLE_H_PX),
        );

        let count_digits = u32::try_from(history.len().to_string().len()).unwrap_or(1);
        let count_pill_w = count_digits.saturating_mul(8).saturating_add(18).max(28);
        let count_pill_h = 22_u32;
        let count_top = header_top_y.saturating_add((HEADER_TITLE_H_PX - count_pill_h) / 2 + 1);
        let count_left = title_rect.x2.saturating_add(8);
        let count_pill_rect = RectPx::new(
            count_left,
            count_top,
            count_left.saturating_add(count_pill_w),
            count_top.saturating_add(count_pill_h),
        );

        let clear_btn = if history.is_empty() {
            None
        } else {
            Some(RectPx::new(
                right.saturating_sub(CLEAR_BTN_W_PX),
                header_top_y,
                right,
                header_top_y.saturating_add(CLEAR_BTN_H_PX),
            ))
        };

        let status_pill_w = 128_u32;
        let status_x1 = count_pill_rect.x2.saturating_add(10);
        let max_status_right = clear_btn.map_or(right, |btn| btn.x1.saturating_sub(12));
        let status_pill_rect =
            if content_w >= 520 && status_x1.saturating_add(status_pill_w) <= max_status_right {
                Some(RectPx::new(
                    status_x1,
                    count_top,
                    status_x1.saturating_add(status_pill_w),
                    count_top.saturating_add(count_pill_h),
                ))
            } else {
                None
            };

        let has_query = !search_query.is_empty();
        let (search_rect, search_edit_rect, search_clear_btn) =
            history_search_bounds(chrome_width, chrome_top, has_query);
        let search_icon_cx = search_rect.x1.saturating_add(20);
        let header_bottom_y = search_rect.y2.saturating_add(HEADER_BOTTOM_PAD_PX);
        let timeline_top_y = header_bottom_y.saturating_add(TIMELINE_TOP_GAP_PX);

        let today_day = now_unix_secs
            .saturating_add(local_utc_offset_secs)
            .div_euclid(86_400);

        let mut y = timeline_top_y;
        let mut sections = Vec::new();
        let mut empty_card_rect = None;
        let mut empty_clear_search_btn = None;

        if history.is_empty() {
            let card = RectPx::new(left, y, right, y.saturating_add(EMPTY_CARD_H_PX));
            if !search_query.trim().is_empty() {
                let btn_w = 124_u32;
                let btn_h = 32_u32;
                let bx1 = card.center_x().saturating_sub(btn_w / 2);
                let by1 = card.y2.saturating_sub(btn_h + 24);
                empty_clear_search_btn = Some(RectPx::new(
                    bx1,
                    by1,
                    bx1.saturating_add(btn_w),
                    by1.saturating_add(btn_h),
                ));
            }
            y = card.y2;
            empty_card_rect = Some(card);
        } else {
            let mut grouped: Vec<(i64, Vec<usize>)> = Vec::new();
            for (idx, item) in history.iter().enumerate() {
                let entry_day = item
                    .visited_at_secs
                    .saturating_add(local_utc_offset_secs)
                    .div_euclid(86_400);
                if let Some(last) = grouped.last_mut()
                    && last.0 == entry_day
                {
                    last.1.push(idx);
                } else {
                    grouped.push((entry_day, vec![idx]));
                }
            }

            let show_time_col = content_w >= 400;
            for (section_idx, (entry_day, indices)) in grouped.into_iter().enumerate() {
                if section_idx > 0 {
                    y = y.saturating_add(SECTION_GAP_PX);
                }
                let heading_y = y;
                y = y.saturating_add(SECTION_HEADING_H_PX);
                let card_y1 = y;
                let mut rows = Vec::with_capacity(indices.len());

                for entry_index in indices {
                    let row_y1 = y;
                    let row_y2 = row_y1.saturating_add(HISTORY_ROW_HEIGHT_PX);
                    let row_rect = RectPx::new(left, row_y1, right, row_y2);

                    let avatar_left = left.saturating_add(16);
                    let avatar_top =
                        row_y1.saturating_add((HISTORY_ROW_HEIGHT_PX - AVATAR_SIZE_PX) / 2);
                    let avatar_rect = RectPx::new(
                        avatar_left,
                        avatar_top,
                        avatar_left.saturating_add(AVATAR_SIZE_PX),
                        avatar_top.saturating_add(AVATAR_SIZE_PX),
                    );

                    let delete_right = right.saturating_sub(14);
                    let delete_left = delete_right.saturating_sub(DELETE_BTN_SIZE_PX);
                    let delete_top =
                        row_y1.saturating_add((HISTORY_ROW_HEIGHT_PX - DELETE_BTN_SIZE_PX) / 2);
                    let delete_btn = RectPx::new(
                        delete_left,
                        delete_top,
                        delete_right,
                        delete_top.saturating_add(DELETE_BTN_SIZE_PX),
                    );

                    let time_rect = if show_time_col {
                        let time_right = delete_left.saturating_sub(10);
                        let time_left = time_right.saturating_sub(TIME_COL_W_PX);
                        RectPx::new(time_left, row_y1, time_right, row_y2)
                    } else {
                        RectPx::new(delete_left, row_y1, delete_left, row_y2)
                    };

                    let text_x1 = avatar_rect.x2.saturating_add(14);
                    let text_x2 = if show_time_col {
                        time_rect.x1.saturating_sub(12)
                    } else {
                        delete_left.saturating_sub(10)
                    }
                    .max(text_x1);

                    let local_secs = history[entry_index]
                        .visited_at_secs
                        .saturating_add(local_utc_offset_secs);
                    let time_label = format_local_time_hhmm(local_secs);

                    rows.push(HistoryRowLayout {
                        entry_index,
                        row_rect,
                        avatar_rect,
                        text_x1,
                        text_x2,
                        time_rect,
                        delete_btn,
                        time_label,
                    });
                    y = row_y2;
                }

                let card_rect = RectPx::new(left, card_y1, right, y);
                let count = rows.len();
                sections.push(HistoryDateSection {
                    label: format_date_section_label(entry_day, today_day),
                    count,
                    heading_y,
                    card_rect,
                    rows,
                });
            }
        }

        let footer_y = y.saturating_add(FOOTER_TOP_GAP_PX);
        let content_end_y = footer_y
            .saturating_add(FOOTER_H_PX)
            .saturating_add(FOOTER_BOTTOM_PAD_PX);
        let total_timeline_height = content_end_y.saturating_sub(header_bottom_y);

        Self {
            left,
            right,
            content_w,
            header_top_y,
            title_rect,
            count_pill_rect,
            status_pill_rect,
            clear_btn,
            search_rect,
            search_icon_cx,
            search_edit_rect,
            search_clear_btn,
            header_bottom_y,
            timeline_top_y,
            sections,
            empty_card_rect,
            empty_clear_search_btn,
            footer_y,
            total_timeline_height,
        }
    }

    /// Hit-tests `(x, y)` in logical window coordinates against sticky header controls and
    /// scrolled timeline elements below `header_bottom_y`.
    pub fn hit_test(
        &self,
        x: u32,
        y: u32,
        chrome_top: u32,
        scroll_y: u32,
    ) -> Option<HistoryPageHit> {
        if y < chrome_top {
            return None;
        }
        // Sticky header controls are unshifted by scroll_y and sit above the timeline clip boundary.
        if let Some(clear_rect) = self.clear_btn
            && clear_rect.contains(x, y)
        {
            return Some(HistoryPageHit::ClearHistory);
        }
        if let Some(search_clear) = self.search_clear_btn
            && search_clear.contains(x, y)
        {
            return Some(HistoryPageHit::ClearSearch);
        }
        if self.search_rect.contains(x, y) {
            return Some(HistoryPageHit::SearchBox);
        }
        if y < self.header_bottom_y {
            return None;
        }

        // Scrollable timeline region below the sticky header band.
        let doc_y = y.saturating_add(scroll_y);
        if let Some(reset_btn) = self.empty_clear_search_btn
            && reset_btn.contains(x, doc_y)
        {
            return Some(HistoryPageHit::EmptyClearSearch);
        }
        for section in &self.sections {
            if doc_y < section.card_rect.y1 || doc_y >= section.card_rect.y2 {
                continue;
            }
            for row in &section.rows {
                if row.delete_btn.contains(x, doc_y) {
                    return Some(HistoryPageHit::DeleteEntry(row.entry_index));
                }
                if row.row_rect.contains(x, doc_y) {
                    return Some(HistoryPageHit::Entry(row.entry_index));
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(title: &str, url: &str, visited_at_secs: i64) -> HistoryViewItem {
        HistoryViewItem {
            title: title.to_owned(),
            url: url.to_owned(),
            visited_at_secs,
            favicon_rgba_16x16: None,
        }
    }

    #[test]
    fn centers_content_within_ergonomic_max_width_and_groups_by_local_date() {
        // 2026-12-02 18:00:00 UTC (local offset -3h => 2026-12-02 15:00:00 local).
        let now_utc = 1_796_234_400_i64;
        let offset = -3 * 3_600_i64;
        let items = vec![
            entry(
                "Rust & Cargo Docs",
                "https://doc.rust-lang.org/cargo/?a=1&b=2",
                now_utc - 600,
            ),
            entry(
                "GitHub",
                "https://github.com/rust-lang/rust",
                now_utc - 3_600,
            ),
            entry(
                "Yesterday News",
                "https://news.ycombinator.com/",
                now_utc - 86_400,
            ),
            entry(
                "Older Article",
                "https://example.com/archive",
                now_utc - 4 * 86_400,
            ),
        ];

        let wide = HistoryPageLayout::compute(1920, 72, &items, "", now_utc, offset);
        assert_eq!(wide.content_w, HISTORY_MAX_CONTENT_WIDTH_PX);
        assert_eq!(wide.left, (1920 - HISTORY_MAX_CONTENT_WIDTH_PX) / 2);
        assert_eq!(wide.right, wide.left + wide.content_w);
        assert!(wide.clear_btn.is_some());
        assert!(wide.search_clear_btn.is_none());
        assert!(wide.status_pill_rect.is_some());
        assert_eq!(wide.sections.len(), 3);
        assert_eq!(wide.sections[0].label, "Today");
        assert_eq!(wide.sections[0].rows.len(), 2);
        assert_eq!(wide.sections[1].label, "Yesterday");
        assert_eq!(wide.sections[1].rows.len(), 1);
        assert_eq!(wide.sections[2].label, "Sat, Nov 28");
        assert_eq!(wide.sections[2].rows.len(), 1);

        // Narrow viewport clamps cleanly without overflowing or overlapping.
        let narrow = HistoryPageLayout::compute(360, 72, &items, "rust", now_utc, offset);
        assert_eq!(narrow.content_w, 296);
        assert!(narrow.search_clear_btn.is_some());
        assert!(narrow.status_pill_rect.is_none());
    }

    #[test]
    fn hit_tests_sticky_header_scrolled_rows_delete_buttons_and_empty_states() {
        let now_utc = 1_796_234_400_i64;
        let items = vec![
            entry("First", "https://first.example/a", now_utc - 60),
            entry("Second", "https://second.example/b", now_utc - 120),
            entry("Yesterday", "https://yesterday.example/c", now_utc - 86_400),
        ];

        let layout = HistoryPageLayout::compute(1080, 72, &items, "example", now_utc, 0);
        let clear_btn = layout.clear_btn.expect("clear history visible");
        let search_clear = layout.search_clear_btn.expect("search clear visible");
        let row0 = &layout.sections[0].rows[0];
        let row2 = &layout.sections[1].rows[0];

        assert_eq!(
            layout.hit_test(clear_btn.center_x(), clear_btn.center_y(), 72, 120),
            Some(HistoryPageHit::ClearHistory)
        );
        assert_eq!(
            layout.hit_test(search_clear.center_x(), search_clear.center_y(), 72, 120),
            Some(HistoryPageHit::ClearSearch)
        );
        assert_eq!(
            layout.hit_test(
                layout.search_rect.x1 + 20,
                layout.search_rect.center_y(),
                72,
                0
            ),
            Some(HistoryPageHit::SearchBox)
        );
        assert_eq!(
            layout.hit_test(row0.row_rect.x1 + 80, row0.row_rect.center_y(), 72, 0),
            Some(HistoryPageHit::Entry(0))
        );
        assert_eq!(
            layout.hit_test(
                row0.delete_btn.center_x(),
                row0.delete_btn.center_y(),
                72,
                0
            ),
            Some(HistoryPageHit::DeleteEntry(0))
        );

        // Scrolled hit-testing shifts timeline rows by scroll_y while clipping behind sticky header.
        let scroll_y = 64_u32;
        assert_eq!(
            layout.hit_test(
                row2.delete_btn.center_x(),
                row2.delete_btn.center_y() - scroll_y,
                72,
                scroll_y
            ),
            Some(HistoryPageHit::DeleteEntry(2))
        );
        // Click inside chrome strip is always ignored.
        assert_eq!(layout.hit_test(clear_btn.center_x(), 40, 72, 0), None);
        // Click inside sticky header region never leaks through to scrolled rows underneath.
        assert_eq!(
            layout.hit_test(
                row0.row_rect.x1 + 80,
                layout.header_bottom_y - 4,
                72,
                row0.row_rect
                    .center_y()
                    .saturating_sub(layout.header_bottom_y - 4),
            ),
            None
        );

        // Empty search matches exposes Clear Search CTA; empty history without query does not.
        let no_matches = HistoryPageLayout::compute(1080, 72, &[], "zzz", now_utc, 0);
        let reset_btn = no_matches
            .empty_clear_search_btn
            .expect("empty search should expose Clear search CTA");
        assert_eq!(
            no_matches.hit_test(reset_btn.center_x(), reset_btn.center_y(), 72, 0),
            Some(HistoryPageHit::EmptyClearSearch)
        );

        let no_history = HistoryPageLayout::compute(1080, 72, &[], "", now_utc, 0);
        assert!(no_history.empty_card_rect.is_some());
        assert!(no_history.empty_clear_search_btn.is_none());
        assert!(no_history.clear_btn.is_none());
    }

    #[test]
    fn formats_display_urls_preserving_ampersands_and_derives_domain_badges() {
        assert_eq!(
            format_display_url("https://www.rust-lang.org/"),
            "rust-lang.org"
        );
        assert_eq!(
            format_display_url("https://example.com/search?q=a&b=2&c=3"),
            "example.com/search?q=a&b=2&c=3"
        );
        assert_eq!(
            format_display_url("http://localhost:8080/api"),
            "localhost:8080/api"
        );

        let (ch, hue) = domain_fallback_badge("https://www.github.com/rust-lang")
            .expect("github should yield monogram badge");
        assert_eq!(ch, 'G');
        assert!(crate::theme::colors::SITE_AVATAR_HUES.contains(&hue));
        assert_eq!(
            domain_fallback_badge("https://github.com/other"),
            Some((ch, hue)),
            "same host must map deterministically to the same hue"
        );
        assert_eq!(domain_fallback_badge("file:///C:/Users/test.html"), None);
        assert_eq!(domain_fallback_badge("about:blank"), None);

        // Prior year includes year suffix; 12-hour time handles midnight/noon/PM.
        assert_eq!(
            format_date_section_label(20_453, 20_789),
            "Wed, Dec 31, 2025"
        );
        assert_eq!(format_local_time_hhmm(0), "12:00 AM");
        assert_eq!(format_local_time_hhmm(9 * 3_600 + 5 * 60), "9:05 AM");
        assert_eq!(format_local_time_hhmm(12 * 3_600), "12:00 PM");
        assert_eq!(format_local_time_hhmm(17 * 3_600 + 14 * 60), "5:14 PM");
    }
}
