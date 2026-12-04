//! Pure-Rust responsive layout, date grouping, and hit-testing for the native zero-renderer
//! Browsing History surface (`petal://history`, `Ctrl+H`).

#![forbid(unsafe_code)]

use crate::history_state::{
    ClearRange, HistoryRows, HistoryState, MenuItem, Pane, TimeCtx, ViewMode, site_of,
};
use crate::native_home::{ClosedTabViewItem, HistoryViewItem};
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
/// Height of a date card's section label.
pub const SECTION_HEADING_H_PX: u32 = 26;
/// Vertical gap between date cards.
pub const SECTION_GAP_PX: u32 = 22;
/// Vertical gap between two site cards in By Site mode.
pub const SITE_GAP_PX: u32 = 12;
/// Height of the in-card header row of a site section.
pub const SITE_HEADER_H_PX: u32 = 46;
const CLEAR_BTN_W_PX: u32 = 114;
const CTRL_H_PX: u32 = 30;
const CTRL_GAP_PX: u32 = 8;
const CTRL_TOP_GAP_PX: u32 = 12;
const MENU_W_PX: u32 = 224;
const MENU_ITEM_H_PX: u32 = 32;
const DIALOG_W_PX: u32 = 400;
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
    /// `"Clear filters"` ghost CTA inside the no-matches empty state card.
    EmptyClearSearch,
    /// Primary clickable body of a history entry row (opens URL).
    Entry(usize),
    /// Avatar / checkbox well of a history entry row (toggles selection).
    Checkbox(usize),
    /// Trailing `⋯` button of a history entry row (opens the context menu).
    MenuBtn(usize),
    /// Trailing delete (`×`) button of a history entry row.
    DeleteEntry(usize),
    /// `+N` pill that expands / collapses a folded run of same-site visits.
    RunToggle(usize),
    /// Body of a site header (expand / collapse); payload is the group index.
    SiteHeader(usize),
    /// Site-level `Clear` button; payload is the group index.
    SiteClear(usize),
    /// Segmented pane switch (`All history` / `Recently closed`).
    PaneTab(Pane),
    /// Segmented view switch (`By date` / `By site`).
    ViewToggle(ViewMode),
    /// Date filter chip (cycles).
    DateChip,
    /// Sort chip (cycles).
    SortChip,
    /// `Group visits` toggle chip.
    CollapseToggle,
    /// Active site filter chip (removes the filter).
    SiteFilterClear,
    /// Bulk bar: open selected.
    BulkOpen,
    /// Bulk bar: delete selected.
    BulkDelete,
    /// Bulk bar: cancel selection.
    BulkCancel,
    /// Row of the Recently closed pane; payload indexes the `closed` slice.
    ClosedEntry(usize),
    /// Clear dialog range option.
    DialogOption(ClearRange),
    /// Clear dialog confirm button.
    DialogConfirm,
    /// Clear dialog cancel button.
    DialogCancel,
    /// Click on the dimmed area behind the dialog.
    DialogBackdrop,
    /// Context menu row; payload is the index into [`MenuItem::ALL`].
    MenuItem(usize),
    /// Click outside the open context menu.
    MenuBackdrop,
    /// `Undo` link inside the toast.
    ToastUndo,
    /// Non-interactive surface of an overlay (swallows the click).
    Inert,
}

/// Visual style of a header control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlStyle {
    /// Left half of a segmented pair.
    SegLeft,
    /// Right half of a segmented pair.
    SegRight,
    /// Rounded filter chip.
    Chip,
    /// Rounded filter chip with a trailing `×`.
    ChipClose,
    /// Neutral pill button.
    Button,
    /// Destructive ghost pill button.
    DangerButton,
    /// Plain caption (not interactive).
    Caption,
}

/// A laid-out header control (segmented tab, chip, bulk-bar button, caption).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryControl {
    /// Bounding box in logical window coordinates.
    pub rect: RectPx,
    /// Hit target produced by this control.
    pub hit: HistoryPageHit,
    /// Text label.
    pub label: String,
    /// Visual style.
    pub style: ControlStyle,
    /// Whether the control is in its selected / on state.
    pub active: bool,
}

/// Computed logical coordinates for a single row inside a grouped card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRowLayout {
    /// Index into the source `history: &[HistoryViewItem]` slice.
    pub entry_index: usize,
    /// Row bounding box in document-space logical pixels.
    pub row_rect: RectPx,
    /// `30x30` rounded favicon / checkbox well rectangle.
    pub avatar_rect: RectPx,
    /// Left X bound for title and display URL text.
    pub text_x1: u32,
    /// Right X bound for title and display URL text.
    pub text_x2: u32,
    /// Right-aligned local timestamp column rectangle.
    pub time_rect: RectPx,
    /// Trailing `28x28` context-menu (`⋯`) button rectangle.
    pub menu_btn: RectPx,
    /// Trailing `28x28` delete (`×`) button rectangle.
    pub delete_btn: RectPx,
    /// Formatted local visit time (e.g., `"5:14 PM"`).
    pub time_label: String,
    /// Optional `+N` run pill rectangle.
    pub run_pill: Option<RectPx>,
    /// Folded same-site visits represented by this row.
    pub run_extra: u32,
    /// Whether the folded run is expanded.
    pub run_expanded: bool,
}

/// Header row of a site section (By Site mode).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteHeaderLayout {
    /// Header bounding box.
    pub rect: RectPx,
    /// Center of the expand chevron.
    pub chevron_cx: u32,
    /// Center Y of the expand chevron.
    pub chevron_cy: u32,
    /// Whether the section is expanded.
    pub expanded: bool,
    /// Site avatar rectangle.
    pub avatar_rect: RectPx,
    /// Left text bound.
    pub text_x1: u32,
    /// Right text bound.
    pub text_x2: u32,
    /// Site-level `Clear` button.
    pub clear_btn: RectPx,
    /// `"N pages · M visits"` caption.
    pub subtitle: String,
    /// Representative item index (favicon / badge source).
    pub rep_item: usize,
}

/// Grouped section card (a date group or a site group).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryDateSection {
    /// Index into [`HistoryRows::groups`].
    pub group_index: usize,
    /// Section heading text (`"Today"`, `"Yesterday"`, `"Mon, Nov 30"`, site domain).
    pub label: String,
    /// Number of entries in this group.
    pub count: usize,
    /// Whether an outside heading is drawn above the card (date groups).
    pub has_heading: bool,
    /// Document-space Y coordinate of the section heading (or card top for sites).
    pub heading_y: u32,
    /// Document-space bounding box of the rounded surface card.
    pub card_rect: RectPx,
    /// Site header (By Site mode).
    pub site_header: Option<SiteHeaderLayout>,
    /// Positioned entry rows that intersect the viewport (virtualized).
    pub rows: Vec<HistoryRowLayout>,
}

/// Row of the Recently closed pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedRowLayout {
    /// Index into the `closed` slice.
    pub closed_index: usize,
    /// Row bounding box.
    pub row_rect: RectPx,
    /// Favicon / badge rectangle.
    pub avatar_rect: RectPx,
    /// Left text bound.
    pub text_x1: u32,
    /// Right text bound.
    pub text_x2: u32,
    /// Right-aligned `"5 min ago"` column.
    pub time_rect: RectPx,
    /// Relative closed-time label.
    pub time_label: String,
}

/// Why the empty card is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyKind {
    /// No history has been recorded.
    NoHistory,
    /// Filters / query matched nothing.
    NoMatches,
    /// No tabs were closed recently.
    NoClosedTabs,
}

/// Laid-out context-menu row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuItemLayout {
    /// Row rectangle.
    pub rect: RectPx,
    /// Menu item.
    pub item: MenuItem,
    /// Whether the row can be activated.
    pub enabled: bool,
}

/// Laid-out context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuLayout {
    /// Menu card.
    pub rect: RectPx,
    /// Rows.
    pub items: Vec<MenuItemLayout>,
}

/// Laid-out Clear History dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogLayout {
    /// Dimmed backdrop (whole page body).
    pub backdrop: RectPx,
    /// Dialog card.
    pub card: RectPx,
    /// Title rectangle.
    pub title_rect: RectPx,
    /// Range option rows in [`ClearRange::ALL`] order.
    pub options: Vec<(RectPx, ClearRange, usize)>,
    /// `Clear` button.
    pub confirm: RectPx,
    /// `Cancel` button.
    pub cancel: RectPx,
    /// Entries removed by the selected range.
    pub selected_count: usize,
}

/// Laid-out undo toast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastLayout {
    /// Toast pill.
    pub rect: RectPx,
    /// Message rectangle.
    pub text_rect: RectPx,
    /// `Undo` link rectangle.
    pub undo_rect: RectPx,
}

/// Inputs to [`HistoryPageLayout::compute`].
pub struct HistoryLayoutInput<'a> {
    /// Logical window width.
    pub chrome_width: u32,
    /// Logical Y where the page body starts (below the browser chrome).
    pub chrome_top: u32,
    /// Logical Y of the bottom of the page body in window coordinates.
    pub viewport_bottom_y: u32,
    /// Current timeline scroll offset.
    pub scroll_y: u32,
    /// Full history snapshot.
    pub items: &'a [HistoryViewItem],
    /// Derived grouped rows for the current state (cached by the caller).
    pub rows: &'a HistoryRows,
    /// Recently closed tabs.
    pub closed: &'a [ClosedTabViewItem],
    /// Indices into `closed` passing the search filter.
    pub closed_visible: &'a [usize],
    /// Page state.
    pub state: &'a HistoryState,
    /// Clock inputs.
    pub time: TimeCtx,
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
    /// Count pill text.
    pub count_label: String,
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
    /// Segmented tabs, chips and the bulk-action bar.
    pub controls: Vec<HistoryControl>,
    /// Bottom Y coordinate of the sticky header band (scroll viewport clips below this Y).
    pub header_bottom_y: u32,
    /// Starting document-space Y coordinate of the scrollable timeline.
    pub timeline_top_y: u32,
    /// Visible (virtualized) grouped sections of the All History pane.
    pub sections: Vec<HistoryDateSection>,
    /// Card behind the Recently closed rows.
    pub closed_card: Option<RectPx>,
    /// Visible (virtualized) Recently closed rows.
    pub closed_rows: Vec<ClosedRowLayout>,
    /// Empty-state card rectangle.
    pub empty_card_rect: Option<RectPx>,
    /// Reason for the empty card.
    pub empty_kind: Option<EmptyKind>,
    /// `"Clear filters"` ghost CTA inside the empty card when filters are active.
    pub empty_clear_search_btn: Option<RectPx>,
    /// Document-space Y coordinate of the muted local-storage footer caption.
    pub footer_y: u32,
    /// Total scrollable logical height of the timeline content below `header_bottom_y`.
    pub total_timeline_height: u32,
    /// Context menu overlay.
    pub menu: Option<MenuLayout>,
    /// Clear dialog overlay.
    pub dialog: Option<DialogLayout>,
    /// Toast overlay.
    pub toast: Option<ToastLayout>,
}

struct Flow {
    left: u32,
    right: u32,
    x: u32,
    y: u32,
}

impl Flow {
    const fn new(left: u32, right: u32, y: u32) -> Self {
        Self {
            left,
            right,
            x: left,
            y,
        }
    }

    /// Places adjacent controls (zero gap, e.g. a segmented pair) as one wrapped unit.
    fn place(&mut self, widths: &[u32]) -> Vec<RectPx> {
        let avail = self.right.saturating_sub(self.left);
        let total: u32 = widths.iter().sum::<u32>().min(avail);
        if self.x > self.left && self.x.saturating_add(total) > self.right {
            self.x = self.left;
            self.y = self.y.saturating_add(CTRL_H_PX + CTRL_GAP_PX);
        }
        let mut rects = Vec::with_capacity(widths.len());
        let mut x = self.x;
        let mut remaining = avail;
        for &w in widths {
            let w = w.min(remaining);
            rects.push(RectPx::new(x, self.y, x + w, self.y + CTRL_H_PX));
            x += w;
            remaining = remaining.saturating_sub(w);
        }
        self.x = x.saturating_add(CTRL_GAP_PX);
        rects
    }

    const fn bottom(&self) -> u32 {
        self.y + CTRL_H_PX
    }
}

fn label_w(label: &str, extra: u32) -> u32 {
    u32::try_from(label.chars().count())
        .unwrap_or(0)
        .saturating_mul(7)
        .saturating_add(extra)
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

/// Formats how long ago `then_secs` was relative to `now_secs` (`"just now"`, `"5 min ago"`, …).
pub fn format_relative_time(then_secs: i64, now_secs: i64) -> String {
    let delta = now_secs.saturating_sub(then_secs).max(0);
    if delta < 60 {
        "just now".to_owned()
    } else if delta < 3_600 {
        format!("{} min ago", delta / 60)
    } else if delta < 86_400 {
        format!("{} h ago", delta / 3_600)
    } else {
        format!("{} d ago", delta / 86_400)
    }
}

/// Number formatting with thousands separators for count pills.
fn group_digits(n: usize) -> String {
    let raw = n.to_string();
    let mut out = String::with_capacity(raw.len() + raw.len() / 3);
    for (i, ch) in raw.chars().enumerate() {
        if i > 0 && (raw.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Document-space `(top, bottom)` of the displayed row for `item`, if it is currently displayed.
pub fn entry_span(rows: &HistoryRows, timeline_top_y: u32, item: usize) -> Option<(u32, u32)> {
    for g in &rows.groups {
        if let Some(pos) = g.entries.iter().position(|e| e.item == item) {
            let abs_top = timeline_top_y.saturating_add(g.top);
            let rows_start = match g.kind {
                crate::history_state::GroupKind::Date => abs_top + SECTION_HEADING_H_PX,
                crate::history_state::GroupKind::Site { .. } => abs_top + SITE_HEADER_H_PX,
            };
            let y1 = rows_start.saturating_add(
                u32::try_from(pos)
                    .unwrap_or(0)
                    .saturating_mul(HISTORY_ROW_HEIGHT_PX),
            );
            return Some((y1, y1 + HISTORY_ROW_HEIGHT_PX));
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn entry_row_layout(
    left: u32,
    right: u32,
    y1: u32,
    show_time_col: bool,
    entry_index: usize,
    visited_at_secs: i64,
    utc_offset_secs: i64,
    run_extra: u32,
    run_expanded: bool,
) -> HistoryRowLayout {
    let row_y2 = y1.saturating_add(HISTORY_ROW_HEIGHT_PX);
    let row_rect = RectPx::new(left, y1, right, row_y2);
    let avatar_left = left.saturating_add(16);
    let avatar_top = y1.saturating_add((HISTORY_ROW_HEIGHT_PX - AVATAR_SIZE_PX) / 2);
    let avatar_rect = RectPx::new(
        avatar_left,
        avatar_top,
        avatar_left.saturating_add(AVATAR_SIZE_PX),
        avatar_top.saturating_add(AVATAR_SIZE_PX),
    );
    let btn_top = y1.saturating_add((HISTORY_ROW_HEIGHT_PX - DELETE_BTN_SIZE_PX) / 2);
    let delete_right = right.saturating_sub(14);
    let delete_left = delete_right.saturating_sub(DELETE_BTN_SIZE_PX);
    let delete_btn = RectPx::new(
        delete_left,
        btn_top,
        delete_right,
        btn_top.saturating_add(DELETE_BTN_SIZE_PX),
    );
    let menu_right = delete_left.saturating_sub(4);
    let menu_left = menu_right.saturating_sub(DELETE_BTN_SIZE_PX);
    let menu_btn = RectPx::new(
        menu_left,
        btn_top,
        menu_right,
        btn_top.saturating_add(DELETE_BTN_SIZE_PX),
    );
    let mut cursor = menu_left.saturating_sub(8);
    let time_rect = if show_time_col {
        let time_left = cursor.saturating_sub(TIME_COL_W_PX);
        let r = RectPx::new(time_left, y1, cursor, row_y2);
        cursor = time_left.saturating_sub(8);
        r
    } else {
        RectPx::new(menu_left, y1, menu_left, row_y2)
    };
    let run_pill = if run_extra > 0 {
        let w = 46_u32;
        let h = 20_u32;
        let top = y1.saturating_add((HISTORY_ROW_HEIGHT_PX - h) / 2);
        let pill = RectPx::new(cursor.saturating_sub(w), top, cursor, top + h);
        cursor = pill.x1.saturating_sub(8);
        Some(pill)
    } else {
        None
    };
    let text_x1 = avatar_rect.x2.saturating_add(14);
    let text_x2 = cursor.saturating_sub(4).max(text_x1);
    let local_secs = visited_at_secs.saturating_add(utc_offset_secs);
    HistoryRowLayout {
        entry_index,
        row_rect,
        avatar_rect,
        text_x1,
        text_x2,
        time_rect,
        menu_btn,
        delete_btn,
        time_label: format_local_time_hhmm(local_secs),
        run_pill,
        run_extra,
        run_expanded,
    }
}

impl HistoryPageLayout {
    /// Computes deterministic logical coordinates for the History header, controls, the visible
    /// slice of the timeline, and the overlays.
    #[allow(clippy::too_many_lines)]
    pub fn compute(inp: &HistoryLayoutInput<'_>) -> Self {
        let st = inp.state;
        let (left, right, content_w) = container_bounds(inp.chrome_width);
        let header_top_y = inp.chrome_top.saturating_add(HEADER_TOP_PAD_PX);
        let closed_pane = st.pane == Pane::RecentlyClosed;
        let total_items = inp.items.len();

        let title_w = 88_u32;
        let title_rect = RectPx::new(
            left,
            header_top_y,
            left.saturating_add(title_w),
            header_top_y.saturating_add(HEADER_TITLE_H_PX),
        );

        let count_label = if closed_pane {
            group_digits(inp.closed.len())
        } else if inp.rows.matched == total_items {
            group_digits(total_items)
        } else {
            format!(
                "{} of {}",
                group_digits(inp.rows.matched),
                group_digits(total_items)
            )
        };
        let count_chars = u32::try_from(count_label.chars().count()).unwrap_or(1);
        let count_pill_w = count_chars.saturating_mul(8).saturating_add(18).max(28);
        let count_pill_h = 22_u32;
        let count_top = header_top_y.saturating_add((HEADER_TITLE_H_PX - count_pill_h) / 2 + 1);
        let count_left = title_rect.x2.saturating_add(8);
        let count_pill_rect = RectPx::new(
            count_left,
            count_top,
            count_left.saturating_add(count_pill_w),
            count_top.saturating_add(count_pill_h),
        );

        let clear_btn = if total_items == 0 || closed_pane {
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

        let has_query = !st.query.is_empty();
        let (search_rect, search_edit_rect, search_clear_btn) =
            history_search_bounds(inp.chrome_width, inp.chrome_top, has_query);
        let search_icon_cx = search_rect.x1.saturating_add(20);

        // ---- controls: bulk bar replaces the filter row while entries are checked ----
        let mut flow = Flow::new(left, right, search_rect.y2.saturating_add(CTRL_TOP_GAP_PX));
        let mut controls: Vec<HistoryControl> = Vec::new();
        if !closed_pane && st.multi_select() {
            let n = st.selected.len();
            let caption = format!("{n} selected");
            let rects = flow.place(&[label_w(&caption, 8)]);
            controls.push(HistoryControl {
                rect: rects[0],
                hit: HistoryPageHit::Inert,
                label: caption,
                style: ControlStyle::Caption,
                active: false,
            });
            for (label, hit, style) in [
                (
                    "Open selected",
                    HistoryPageHit::BulkOpen,
                    ControlStyle::Button,
                ),
                (
                    "Delete selected",
                    HistoryPageHit::BulkDelete,
                    ControlStyle::DangerButton,
                ),
                ("Cancel", HistoryPageHit::BulkCancel, ControlStyle::Button),
            ] {
                let rects = flow.place(&[label_w(label, 30)]);
                controls.push(HistoryControl {
                    rect: rects[0],
                    hit,
                    label: label.to_owned(),
                    style,
                    active: false,
                });
            }
        } else {
            let rects = flow.place(&[92, 126]);
            controls.push(HistoryControl {
                rect: rects[0],
                hit: HistoryPageHit::PaneTab(Pane::AllHistory),
                label: "All history".to_owned(),
                style: ControlStyle::SegLeft,
                active: !closed_pane,
            });
            controls.push(HistoryControl {
                rect: rects[1],
                hit: HistoryPageHit::PaneTab(Pane::RecentlyClosed),
                label: "Recently closed".to_owned(),
                style: ControlStyle::SegRight,
                active: closed_pane,
            });
            if !closed_pane {
                let rects = flow.place(&[74, 74]);
                controls.push(HistoryControl {
                    rect: rects[0],
                    hit: HistoryPageHit::ViewToggle(ViewMode::ByDate),
                    label: "By date".to_owned(),
                    style: ControlStyle::SegLeft,
                    active: st.view == ViewMode::ByDate,
                });
                controls.push(HistoryControl {
                    rect: rects[1],
                    hit: HistoryPageHit::ViewToggle(ViewMode::BySite),
                    label: "By site".to_owned(),
                    style: ControlStyle::SegRight,
                    active: st.view == ViewMode::BySite,
                });
                let date_label = format!("Date: {}", st.date_filter.label());
                let rects = flow.place(&[label_w(&date_label, 28)]);
                controls.push(HistoryControl {
                    rect: rects[0],
                    hit: HistoryPageHit::DateChip,
                    label: date_label,
                    style: ControlStyle::Chip,
                    active: st.date_filter != crate::history_state::DateFilter::All,
                });
                let sort_label = format!("Sort: {}", st.sort.label());
                let rects = flow.place(&[label_w(&sort_label, 28)]);
                controls.push(HistoryControl {
                    rect: rects[0],
                    hit: HistoryPageHit::SortChip,
                    label: sort_label,
                    style: ControlStyle::Chip,
                    active: st.sort != crate::history_state::SortOrder::MostRecent,
                });
                if st.view == ViewMode::ByDate
                    && st.sort == crate::history_state::SortOrder::MostRecent
                {
                    let label = if st.collapse_runs {
                        "Group visits: On"
                    } else {
                        "Group visits: Off"
                    };
                    let rects = flow.place(&[label_w(label, 28)]);
                    controls.push(HistoryControl {
                        rect: rects[0],
                        hit: HistoryPageHit::CollapseToggle,
                        label: label.to_owned(),
                        style: ControlStyle::Chip,
                        active: st.collapse_runs,
                    });
                }
                if let Some(site) = &st.site_filter {
                    let label = format!("Site: {site}");
                    let rects = flow.place(&[label_w(&label, 38).min(280)]);
                    controls.push(HistoryControl {
                        rect: rects[0],
                        hit: HistoryPageHit::SiteFilterClear,
                        label,
                        style: ControlStyle::ChipClose,
                        active: true,
                    });
                }
            }
        }
        let header_bottom_y = flow.bottom().saturating_add(HEADER_BOTTOM_PAD_PX);
        let timeline_top_y = header_bottom_y.saturating_add(TIMELINE_TOP_GAP_PX);

        let win_top = inp.scroll_y.saturating_add(header_bottom_y);
        let win_bottom = inp.scroll_y.saturating_add(inp.viewport_bottom_y);
        let show_time_col = content_w >= 400;

        let mut sections: Vec<HistoryDateSection> = Vec::new();
        let mut closed_card = None;
        let mut closed_rows: Vec<ClosedRowLayout> = Vec::new();
        let mut empty_card_rect = None;
        let mut empty_kind = None;
        let mut empty_clear_search_btn = None;
        let content_h: u32;

        let filters_active = !st.query.trim().is_empty()
            || st.date_filter != crate::history_state::DateFilter::All
            || st.site_filter.is_some();

        if closed_pane {
            if inp.closed_visible.is_empty() {
                content_h = EMPTY_CARD_H_PX;
                let card = RectPx::new(
                    left,
                    timeline_top_y,
                    right,
                    timeline_top_y + EMPTY_CARD_H_PX,
                );
                if inp.closed.is_empty() {
                    empty_kind = Some(EmptyKind::NoClosedTabs);
                } else {
                    empty_kind = Some(EmptyKind::NoMatches);
                    empty_clear_search_btn = Some(empty_cta(card));
                }
                empty_card_rect = Some(card);
            } else {
                let n = u32::try_from(inp.closed_visible.len()).unwrap_or(u32::MAX);
                content_h = n.saturating_mul(HISTORY_ROW_HEIGHT_PX);
                closed_card = Some(RectPx::new(
                    left,
                    timeline_top_y,
                    right,
                    timeline_top_y.saturating_add(content_h),
                ));
                let first =
                    (win_top.saturating_sub(timeline_top_y) / HISTORY_ROW_HEIGHT_PX) as usize;
                let last = ((win_bottom.saturating_sub(timeline_top_y) / HISTORY_ROW_HEIGHT_PX)
                    as usize
                    + 1)
                .min(inp.closed_visible.len());
                for pos in first..last {
                    let ci = inp.closed_visible[pos];
                    let item = &inp.closed[ci];
                    let y1 = timeline_top_y
                        .saturating_add(u32::try_from(pos).unwrap_or(0) * HISTORY_ROW_HEIGHT_PX);
                    let y2 = y1 + HISTORY_ROW_HEIGHT_PX;
                    let avatar_left = left.saturating_add(16);
                    let avatar_top = y1 + (HISTORY_ROW_HEIGHT_PX - AVATAR_SIZE_PX) / 2;
                    let avatar_rect = RectPx::new(
                        avatar_left,
                        avatar_top,
                        avatar_left + AVATAR_SIZE_PX,
                        avatar_top + AVATAR_SIZE_PX,
                    );
                    let time_w = 96_u32;
                    let time_rect = if show_time_col {
                        RectPx::new(
                            right.saturating_sub(16 + time_w),
                            y1,
                            right.saturating_sub(16),
                            y2,
                        )
                    } else {
                        RectPx::new(right, y1, right, y2)
                    };
                    let text_x1 = avatar_rect.x2 + 14;
                    let text_x2 = if show_time_col {
                        time_rect.x1.saturating_sub(12)
                    } else {
                        right.saturating_sub(16)
                    }
                    .max(text_x1);
                    closed_rows.push(ClosedRowLayout {
                        closed_index: ci,
                        row_rect: RectPx::new(left, y1, right, y2),
                        avatar_rect,
                        text_x1,
                        text_x2,
                        time_rect,
                        time_label: format_relative_time(item.closed_at_secs, inp.time.now_secs),
                    });
                }
            }
        } else if inp.rows.matched == 0 {
            content_h = EMPTY_CARD_H_PX;
            let card = RectPx::new(
                left,
                timeline_top_y,
                right,
                timeline_top_y + EMPTY_CARD_H_PX,
            );
            if total_items == 0 {
                empty_kind = Some(EmptyKind::NoHistory);
            } else {
                empty_kind = Some(EmptyKind::NoMatches);
                if filters_active {
                    empty_clear_search_btn = Some(empty_cta(card));
                }
            }
            empty_card_rect = Some(card);
        } else {
            content_h = inp.rows.total_height;
            let start = inp
                .rows
                .first_group_at(win_top.saturating_sub(timeline_top_y));
            for (group_index, g) in inp.rows.groups.iter().enumerate().skip(start) {
                let abs_top = timeline_top_y.saturating_add(g.top);
                if abs_top >= win_bottom {
                    break;
                }
                let (has_heading, card_y1, rows_start) = match g.kind {
                    crate::history_state::GroupKind::Date => {
                        let c = abs_top + SECTION_HEADING_H_PX;
                        (true, c, c)
                    }
                    crate::history_state::GroupKind::Site { .. } => {
                        (false, abs_top, abs_top + SITE_HEADER_H_PX)
                    }
                };
                let card_rect = RectPx::new(left, card_y1, right, abs_top + g.height);
                let n = g.entries.len();
                let mut rows = Vec::new();
                if n > 0 && win_bottom > rows_start {
                    let first =
                        (win_top.saturating_sub(rows_start) / HISTORY_ROW_HEIGHT_PX) as usize;
                    let last = ((win_bottom - rows_start) / HISTORY_ROW_HEIGHT_PX) as usize + 1;
                    for pos in first..last.min(n) {
                        let e = &g.entries[pos];
                        let y1 =
                            rows_start + u32::try_from(pos).unwrap_or(0) * HISTORY_ROW_HEIGHT_PX;
                        rows.push(entry_row_layout(
                            left,
                            right,
                            y1,
                            show_time_col,
                            e.item,
                            inp.items[e.item].visited_at_secs,
                            inp.time.utc_offset_secs,
                            e.run_extra,
                            e.run_expanded,
                        ));
                    }
                }
                let site_header =
                    if let crate::history_state::GroupKind::Site {
                        visits, expanded, ..
                    } = &g.kind
                    {
                        let rect = RectPx::new(left, abs_top, right, abs_top + SITE_HEADER_H_PX);
                        let av_top = abs_top + (SITE_HEADER_H_PX - AVATAR_SIZE_PX) / 2;
                        let avatar_rect = RectPx::new(
                            left + 40,
                            av_top,
                            left + 40 + AVATAR_SIZE_PX,
                            av_top + AVATAR_SIZE_PX,
                        );
                        let btn_w = 64_u32;
                        let btn_h = 28_u32;
                        let btn_top = abs_top + (SITE_HEADER_H_PX - btn_h) / 2;
                        let clear_btn = RectPx::new(
                            right.saturating_sub(14 + btn_w),
                            btn_top,
                            right.saturating_sub(14),
                            btn_top + btn_h,
                        );
                        let pages = if g.count == 1 { "page" } else { "pages" };
                        let visit_word = if *visits == 1 { "visit" } else { "visits" };
                        Some(SiteHeaderLayout {
                            rect,
                            chevron_cx: left + 22,
                            chevron_cy: abs_top + SITE_HEADER_H_PX / 2,
                            expanded: *expanded,
                            avatar_rect,
                            text_x1: avatar_rect.x2 + 12,
                            text_x2: clear_btn.x1.saturating_sub(12).max(avatar_rect.x2 + 12),
                            clear_btn,
                            subtitle: format!("{} {pages} · {visits} {visit_word}", g.count),
                            rep_item: g.rep_item,
                        })
                    } else {
                        None
                    };
                sections.push(HistoryDateSection {
                    group_index,
                    label: g.label.clone(),
                    count: g.count,
                    has_heading,
                    heading_y: abs_top,
                    card_rect,
                    site_header,
                    rows,
                });
            }
        }

        let content_end = timeline_top_y.saturating_add(content_h);
        let footer_y = content_end.saturating_add(FOOTER_TOP_GAP_PX);
        let total_timeline_height = footer_y
            .saturating_add(FOOTER_H_PX)
            .saturating_add(FOOTER_BOTTOM_PAD_PX)
            .saturating_sub(header_bottom_y);

        // ---- overlays ----
        let view_w = inp.chrome_width;
        let view_bottom = inp.viewport_bottom_y;
        let menu = st.menu.as_ref().map(|m| {
            let h = 12 + MENU_ITEM_H_PX * u32::try_from(MenuItem::ALL.len()).unwrap_or(7);
            let x1 = m.x.min(view_w.saturating_sub(MENU_W_PX + 8)).max(8);
            let y1 =
                m.y.min(view_bottom.saturating_sub(h + 8))
                    .max(inp.chrome_top.saturating_add(4));
            let rect = RectPx::new(x1, y1, x1 + MENU_W_PX, y1 + h);
            let hostless = site_of(&m.url).is_empty();
            let items = MenuItem::ALL
                .iter()
                .enumerate()
                .map(|(i, item)| {
                    let iy = y1 + 6 + u32::try_from(i).unwrap_or(0) * MENU_ITEM_H_PX;
                    MenuItemLayout {
                        rect: RectPx::new(x1 + 6, iy, x1 + MENU_W_PX - 6, iy + MENU_ITEM_H_PX),
                        item: *item,
                        enabled: !(hostless
                            && matches!(item, MenuItem::FilterBySite | MenuItem::ForgetSite)),
                    }
                })
                .collect();
            MenuLayout { rect, items }
        });

        let dialog = st.dialog.map(|d| {
            let w = DIALOG_W_PX.min(view_w.saturating_sub(32)).max(240);
            let h = 352_u32;
            let x1 = view_w.saturating_sub(w) / 2;
            let body_h = view_bottom.saturating_sub(inp.chrome_top);
            let y1 = inp.chrome_top + body_h.saturating_sub(h) / 2;
            let card = RectPx::new(x1, y1, x1 + w, y1 + h);
            let options = ClearRange::ALL
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    let oy = y1 + 76 + u32::try_from(i).unwrap_or(0) * 40;
                    (
                        RectPx::new(x1 + 20, oy, x1 + w - 20, oy + 36),
                        *r,
                        r.count(inp.items, &inp.time),
                    )
                })
                .collect();
            let btn_h = 34_u32;
            let btn_y = card.y2 - 20 - btn_h;
            let confirm = RectPx::new(card.x2 - 20 - 110, btn_y, card.x2 - 20, btn_y + btn_h);
            let cancel = RectPx::new(confirm.x1 - 10 - 88, btn_y, confirm.x1 - 10, btn_y + btn_h);
            DialogLayout {
                backdrop: RectPx::new(0, inp.chrome_top, view_w, view_bottom),
                card,
                title_rect: RectPx::new(x1 + 20, y1 + 18, x1 + w - 20, y1 + 62),
                options,
                confirm,
                cancel,
                selected_count: d.range.count(inp.items, &inp.time),
            }
        });

        let toast = st.toast.as_ref().map(|_| {
            let w = 360_u32.min(view_w.saturating_sub(32));
            let h = 40_u32;
            let x1 = view_w.saturating_sub(w) / 2;
            let y1 = view_bottom.saturating_sub(24 + h);
            let rect = RectPx::new(x1, y1, x1 + w, y1 + h);
            let undo_rect = RectPx::new(rect.x2 - 14 - 56, y1 + 6, rect.x2 - 14, y1 + h - 6);
            ToastLayout {
                rect,
                text_rect: RectPx::new(x1 + 16, y1, undo_rect.x1.saturating_sub(8), y1 + h),
                undo_rect,
            }
        });

        Self {
            left,
            right,
            content_w,
            header_top_y,
            title_rect,
            count_pill_rect,
            count_label,
            status_pill_rect,
            clear_btn,
            search_rect,
            search_icon_cx,
            search_edit_rect,
            search_clear_btn,
            controls,
            header_bottom_y,
            timeline_top_y,
            sections,
            closed_card,
            closed_rows,
            empty_card_rect,
            empty_kind,
            empty_clear_search_btn,
            footer_y,
            total_timeline_height,
            menu,
            dialog,
            toast,
        }
    }

    /// Hit-tests `(x, y)` in logical window coordinates against overlays, sticky header controls
    /// and the scrolled timeline below `header_bottom_y`.
    #[allow(clippy::too_many_lines)]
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
        // Modal dialog swallows everything.
        if let Some(d) = &self.dialog {
            for (rect, range, _) in &d.options {
                if rect.contains(x, y) {
                    return Some(HistoryPageHit::DialogOption(*range));
                }
            }
            if d.confirm.contains(x, y) {
                return Some(if d.selected_count > 0 {
                    HistoryPageHit::DialogConfirm
                } else {
                    HistoryPageHit::Inert
                });
            }
            if d.cancel.contains(x, y) {
                return Some(HistoryPageHit::DialogCancel);
            }
            if d.card.contains(x, y) {
                return Some(HistoryPageHit::Inert);
            }
            return Some(HistoryPageHit::DialogBackdrop);
        }
        if let Some(m) = &self.menu {
            for (i, it) in m.items.iter().enumerate() {
                if it.rect.contains(x, y) {
                    return Some(if it.enabled {
                        HistoryPageHit::MenuItem(i)
                    } else {
                        HistoryPageHit::Inert
                    });
                }
            }
            if m.rect.contains(x, y) {
                return Some(HistoryPageHit::Inert);
            }
            return Some(HistoryPageHit::MenuBackdrop);
        }
        if let Some(t) = &self.toast {
            if t.undo_rect.contains(x, y) {
                return Some(HistoryPageHit::ToastUndo);
            }
            if t.rect.contains(x, y) {
                return Some(HistoryPageHit::Inert);
            }
        }
        // Sticky header controls are unshifted by scroll_y and sit above the timeline clip boundary.
        if let Some(clear_rect) = self.clear_btn
            && clear_rect.contains(x, y)
        {
            return Some(HistoryPageHit::ClearHistory);
        }
        for c in &self.controls {
            if c.rect.contains(x, y) {
                return if c.style == ControlStyle::Caption {
                    None
                } else {
                    Some(c.hit)
                };
            }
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
        for row in &self.closed_rows {
            if row.row_rect.contains(x, doc_y) {
                return Some(HistoryPageHit::ClosedEntry(row.closed_index));
            }
        }
        for section in &self.sections {
            if doc_y < section.card_rect.y1 || doc_y >= section.card_rect.y2 {
                continue;
            }
            if let Some(h) = &section.site_header
                && h.rect.contains(x, doc_y)
            {
                if h.clear_btn.contains(x, doc_y) {
                    return Some(HistoryPageHit::SiteClear(section.group_index));
                }
                return Some(HistoryPageHit::SiteHeader(section.group_index));
            }
            for row in &section.rows {
                if !row.row_rect.contains(x, doc_y) {
                    continue;
                }
                if row.delete_btn.contains(x, doc_y) {
                    return Some(HistoryPageHit::DeleteEntry(row.entry_index));
                }
                if row.menu_btn.contains(x, doc_y) {
                    return Some(HistoryPageHit::MenuBtn(row.entry_index));
                }
                if let Some(p) = row.run_pill
                    && p.contains(x, doc_y)
                {
                    return Some(HistoryPageHit::RunToggle(row.entry_index));
                }
                if row.avatar_rect.contains(x, doc_y) {
                    return Some(HistoryPageHit::Checkbox(row.entry_index));
                }
                return Some(HistoryPageHit::Entry(row.entry_index));
            }
        }
        None
    }
}

fn empty_cta(card: RectPx) -> RectPx {
    let btn_w = 124_u32;
    let btn_h = 32_u32;
    let bx1 = card.center_x().saturating_sub(btn_w / 2);
    let by1 = card.y2.saturating_sub(btn_h + 24);
    RectPx::new(
        bx1,
        by1,
        bx1.saturating_add(btn_w),
        by1.saturating_add(btn_h),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history_state::{HistoryAction, HistoryState, Pane, TimeCtx, ViewMode};

    fn entry(title: &str, url: &str, visited_at_secs: i64) -> HistoryViewItem {
        HistoryViewItem {
            title: title.to_owned(),
            url: url.to_owned(),
            visited_at_secs,
            visit_count: 1,
            favicon_rgba_16x16: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_for(
        width: u32,
        chrome_top: u32,
        viewport_bottom: u32,
        scroll_y: u32,
        items: &[HistoryViewItem],
        closed: &[ClosedTabViewItem],
        state: &HistoryState,
        now_utc: i64,
        offset: i64,
    ) -> HistoryPageLayout {
        let time = TimeCtx {
            now_secs: now_utc,
            now_ms: 1_000,
            utc_offset_secs: offset,
        };
        let rows = state.build_rows(items, &time);
        let closed_visible = state.closed_visible(closed);
        HistoryPageLayout::compute(&HistoryLayoutInput {
            chrome_width: width,
            chrome_top,
            viewport_bottom_y: viewport_bottom,
            scroll_y,
            items,
            rows: &rows,
            closed,
            closed_visible: &closed_visible,
            state,
            time,
        })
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

        let state = HistoryState::default();
        let wide = compute_for(1920, 72, 1080, 0, &items, &[], &state, now_utc, offset);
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
        let narrow_state = HistoryState {
            query: "rust".to_owned(),
            ..Default::default()
        };
        let narrow = compute_for(360, 72, 800, 0, &items, &[], &narrow_state, now_utc, offset);
        assert_eq!(narrow.content_w, 296);
        assert!(narrow.search_clear_btn.is_some());
        assert!(narrow.status_pill_rect.is_none());
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn hit_tests_sticky_header_scrolled_rows_checkbox_menu_delete_and_empty_states() {
        let now_utc = 1_796_234_400_i64;
        let items = vec![
            entry("First", "https://first.example/a", now_utc - 60),
            entry("Second", "https://second.example/b", now_utc - 120),
            entry("Yesterday", "https://yesterday.example/c", now_utc - 86_400),
        ];

        let state = HistoryState {
            query: "example".to_owned(),
            ..Default::default()
        };
        let layout = compute_for(1080, 72, 900, 0, &items, &[], &state, now_utc, 0);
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
            layout.hit_test(
                row0.avatar_rect.center_x(),
                row0.avatar_rect.center_y(),
                72,
                0
            ),
            Some(HistoryPageHit::Checkbox(0))
        );
        assert_eq!(
            layout.hit_test(row0.row_rect.x1 + 80, row0.row_rect.center_y(), 72, 0),
            Some(HistoryPageHit::Entry(0))
        );
        assert_eq!(
            layout.hit_test(row0.menu_btn.center_x(), row0.menu_btn.center_y(), 72, 0),
            Some(HistoryPageHit::MenuBtn(0))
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
        let scrolled = compute_for(1080, 72, 900, scroll_y, &items, &[], &state, now_utc, 0);
        assert_eq!(
            scrolled.hit_test(
                row2.delete_btn.center_x(),
                row2.delete_btn.center_y() - scroll_y,
                72,
                scroll_y
            ),
            Some(HistoryPageHit::DeleteEntry(2))
        );
        assert_eq!(layout.hit_test(clear_btn.center_x(), 40, 72, 0), None);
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

        // Empty search matches exposes Clear filters CTA; empty history without query does not.
        let no_match_state = HistoryState {
            query: "zzz".to_owned(),
            ..Default::default()
        };
        let no_matches = compute_for(1080, 72, 900, 0, &items, &[], &no_match_state, now_utc, 0);
        let reset_btn = no_matches
            .empty_clear_search_btn
            .expect("empty search should expose Clear filters CTA");
        assert_eq!(
            no_matches.hit_test(reset_btn.center_x(), reset_btn.center_y(), 72, 0),
            Some(HistoryPageHit::EmptyClearSearch)
        );

        let no_history = compute_for(
            1080,
            72,
            900,
            0,
            &[],
            &[],
            &HistoryState::default(),
            now_utc,
            0,
        );
        assert!(no_history.empty_card_rect.is_some());
        assert_eq!(no_history.empty_kind, Some(EmptyKind::NoHistory));
        assert!(no_history.empty_clear_search_btn.is_none());
        assert!(no_history.clear_btn.is_none());
    }

    #[test]
    fn virtualizes_ten_thousand_entries_to_visible_viewport_slice() {
        let now_utc = 1_796_234_400_i64;
        let items: Vec<HistoryViewItem> = (0..10_000)
            .map(|i| {
                entry(
                    &format!("Page {i}"),
                    &format!("https://s{i}.example/"),
                    now_utc - i64::from(i) * 120,
                )
            })
            .collect();
        let state = HistoryState::default();
        let top = compute_for(1280, 72, 720, 0, &items, &[], &state, now_utc, 0);
        let visible_rows: usize = top.sections.iter().map(|s| s.rows.len()).sum();
        assert!(
            (5..=25).contains(&visible_rows),
            "expected only viewport rows to be laid out, got {visible_rows}"
        );

        let mid_scroll = top.total_timeline_height / 2;
        let mid = compute_for(1280, 72, 720, mid_scroll, &items, &[], &state, now_utc, 0);
        let mid_rows: usize = mid.sections.iter().map(|s| s.rows.len()).sum();
        assert!((5..=25).contains(&mid_rows), "mid viewport rows={mid_rows}");
        let first_idx = mid.sections[0].rows[0].entry_index;
        assert!(
            first_idx > 3_000 && first_idx < 7_000,
            "unexpected mid index {first_idx}"
        );
    }

    #[test]
    fn overlays_intercept_clicks_and_by_site_and_closed_tabs_hit_test() {
        let now_utc = 1_796_234_400_i64;
        let items = vec![
            entry("Alpha", "https://alpha.example/1", now_utc - 60),
            entry("Beta", "https://beta.example/2", now_utc - 120),
        ];
        let time = TimeCtx {
            now_secs: now_utc,
            now_ms: 1_000,
            utc_offset_secs: 0,
        };

        // Clear dialog swallows backdrop and hit-tests options & confirm.
        let mut st = HistoryState::default();
        st.apply(&items, &time, HistoryAction::OpenClearDialog);
        let layout = compute_for(1080, 72, 720, 0, &items, &[], &st, now_utc, 0);
        let dlg = layout.dialog.as_ref().expect("dialog laid out");
        assert_eq!(
            layout.hit_test(
                dlg.options[0].0.center_x(),
                dlg.options[0].0.center_y(),
                72,
                0
            ),
            Some(HistoryPageHit::DialogOption(ClearRange::LastHour))
        );
        assert_eq!(
            layout.hit_test(dlg.confirm.center_x(), dlg.confirm.center_y(), 72, 0),
            Some(HistoryPageHit::DialogConfirm)
        );
        assert_eq!(
            layout.hit_test(8, 100, 72, 0),
            Some(HistoryPageHit::DialogBackdrop)
        );

        // By site headers & clear button.
        let mut site_st = HistoryState::default();
        site_st.apply(&items, &time, HistoryAction::SetView(ViewMode::BySite));
        let site_layout = compute_for(1080, 72, 720, 0, &items, &[], &site_st, now_utc, 0);
        let hdr = site_layout.sections[0]
            .site_header
            .as_ref()
            .expect("site header");
        assert_eq!(
            site_layout.hit_test(hdr.clear_btn.center_x(), hdr.clear_btn.center_y(), 72, 0),
            Some(HistoryPageHit::SiteClear(0))
        );
        assert_eq!(
            site_layout.hit_test(hdr.rect.x1 + 60, hdr.rect.center_y(), 72, 0),
            Some(HistoryPageHit::SiteHeader(0))
        );

        // Recently closed pane hit-tests rows.
        let closed = vec![ClosedTabViewItem {
            title: "Closed Tab".into(),
            url: "https://closed.example/".into(),
            closed_at_secs: now_utc - 180,
            stack_index: 0,
            favicon_rgba_16x16: None,
        }];
        let mut closed_st = HistoryState::default();
        closed_st.apply(&items, &time, HistoryAction::SetPane(Pane::RecentlyClosed));
        let cl_layout = compute_for(1080, 72, 720, 0, &items, &closed, &closed_st, now_utc, 0);
        assert_eq!(cl_layout.closed_rows.len(), 1);
        assert_eq!(cl_layout.closed_rows[0].time_label, "3 min ago");
        let cr = cl_layout.closed_rows[0].row_rect;
        assert_eq!(
            cl_layout.hit_test(cr.x1 + 80, cr.center_y(), 72, 0),
            Some(HistoryPageHit::ClosedEntry(0))
        );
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
