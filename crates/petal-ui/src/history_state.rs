//! Pure-Rust state model and reducer for the native History manager (`petal://history`).
//!
//! Everything here is toolkit-free so it can be exercised by deterministic unit tests: the Win32
//! layer only translates pointer / keyboard messages into [`HistoryAction`]s, executes the
//! returned [`HistoryEffect`]s against browser APIs, and paints [`HistoryRows`].

#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashSet};

use crate::history_layout::{
    HISTORY_ROW_HEIGHT_PX, SECTION_GAP_PX, SECTION_HEADING_H_PX, SITE_GAP_PX, SITE_HEADER_H_PX,
    format_date_section_label,
};
use crate::native_home::{ClosedTabViewItem, HistoryViewItem};

/// Maximum number of history rows kept in the in-memory snapshot (newest first).
pub const MAX_HISTORY_SNAPSHOT: usize = 20_000;
/// How long the undo toast stays on screen.
pub const TOAST_MS: u64 = 6_000;
const SECS_PER_DAY: i64 = 86_400;

/// Wall-clock inputs for date grouping, filters and range deletion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeCtx {
    /// Current Unix time in seconds.
    pub now_secs: i64,
    /// Monotonic-ish millisecond clock used only for toast expiry.
    pub now_ms: u64,
    /// Local offset from UTC in seconds.
    pub utc_offset_secs: i64,
}

impl TimeCtx {
    /// Local calendar day number (days since the Unix epoch) of `now`.
    pub const fn today_day(&self) -> i64 {
        self.day_of(self.now_secs)
    }

    /// Local calendar day number of the given UTC timestamp.
    pub const fn day_of(&self, secs: i64) -> i64 {
        secs.saturating_add(self.utc_offset_secs)
            .div_euclid(SECS_PER_DAY)
    }

    /// UTC timestamp of the most recent local midnight.
    pub const fn local_midnight_utc(&self) -> i64 {
        self.today_day()
            .saturating_mul(SECS_PER_DAY)
            .saturating_sub(self.utc_offset_secs)
    }
}

/// Top-level pane switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pane {
    /// Full browsing history.
    #[default]
    AllHistory,
    /// Recently closed tabs of the current window.
    RecentlyClosed,
}

/// Grouping mode of the All History pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewMode {
    /// Chronological timeline grouped by local day.
    #[default]
    ByDate,
    /// Expandable per-domain sections.
    BySite,
}

/// Date-range filter chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DateFilter {
    /// No date restriction.
    #[default]
    All,
    /// Visited today.
    Today,
    /// Visited yesterday.
    Yesterday,
    /// Visited within the last seven local days (including today).
    Last7Days,
    /// Visited before the last seven local days.
    Older,
}

impl DateFilter {
    /// Next value when cycling the filter chip.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::All => Self::Today,
            Self::Today => Self::Yesterday,
            Self::Yesterday => Self::Last7Days,
            Self::Last7Days => Self::Older,
            Self::Older => Self::All,
        }
    }

    /// Chip label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Today => "Today",
            Self::Yesterday => "Yesterday",
            Self::Last7Days => "Last 7 days",
            Self::Older => "Older",
        }
    }

    fn matches(self, day: i64, today: i64) -> bool {
        match self {
            Self::All => true,
            Self::Today => day >= today,
            Self::Yesterday => day == today - 1,
            Self::Last7Days => day >= today - 6,
            Self::Older => day < today - 6,
        }
    }
}

/// Sort order chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortOrder {
    /// Newest visits first.
    #[default]
    MostRecent,
    /// Highest visit count first.
    MostVisited,
}

impl SortOrder {
    /// Next value when cycling the sort chip.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::MostRecent => Self::MostVisited,
            Self::MostVisited => Self::MostRecent,
        }
    }

    /// Chip label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::MostRecent => "Most recent",
            Self::MostVisited => "Most visited",
        }
    }
}

/// Time ranges offered by the Clear History dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearRange {
    /// Past 60 minutes.
    LastHour,
    /// Since local midnight.
    Today,
    /// Past 7 days.
    Last7Days,
    /// Past 30 days.
    Last30Days,
    /// Everything.
    AllTime,
}

impl ClearRange {
    /// All options in dialog order.
    pub const ALL: [Self; 5] = [
        Self::LastHour,
        Self::Today,
        Self::Last7Days,
        Self::Last30Days,
        Self::AllTime,
    ];

    /// Dialog row label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::LastHour => "Last hour",
            Self::Today => "Today",
            Self::Last7Days => "Last 7 days",
            Self::Last30Days => "Last 30 days",
            Self::AllTime => "All time",
        }
    }

    /// Inclusive start timestamp, or `None` for all time.
    pub const fn start_secs(self, ctx: &TimeCtx) -> Option<i64> {
        match self {
            Self::LastHour => Some(ctx.now_secs.saturating_sub(3_600)),
            Self::Today => Some(ctx.local_midnight_utc()),
            Self::Last7Days => Some(ctx.now_secs.saturating_sub(7 * SECS_PER_DAY)),
            Self::Last30Days => Some(ctx.now_secs.saturating_sub(30 * SECS_PER_DAY)),
            Self::AllTime => None,
        }
    }

    fn matches(self, ctx: &TimeCtx, visited_at_secs: i64) -> bool {
        self.start_secs(ctx).is_none_or(|s| visited_at_secs >= s)
    }

    /// Number of entries in `items` this range would remove.
    pub fn count(self, items: &[HistoryViewItem], ctx: &TimeCtx) -> usize {
        items
            .iter()
            .filter(|i| self.matches(ctx, i.visited_at_secs))
            .count()
    }
}

/// Where a navigation effect should open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    /// Replace the active tab.
    CurrentTab,
    /// Open in a new background tab.
    BackgroundTab,
    /// Open in a new incognito tab.
    Incognito,
}

/// What a deletion removes from the persistent store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteSpec {
    /// Exact URLs.
    Urls(Vec<String>),
    /// Everything visited at or after `start_secs`.
    Since {
        /// Inclusive start timestamp.
        start_secs: i64,
    },
    /// Every entry of one site (host without `www.` / port).
    Host(String),
    /// The entire history.
    All,
}

impl DeleteSpec {
    /// Whether `item` is removed by this spec.
    pub fn matches(&self, item: &HistoryViewItem) -> bool {
        match self {
            Self::Urls(urls) => urls.contains(&item.url),
            Self::Since { start_secs } => item.visited_at_secs >= *start_secs,
            Self::Host(host) => site_of(&item.url) == *host,
            Self::All => true,
        }
    }
}

/// Snapshot of a removed entry, used for undo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedEntry {
    /// URL.
    pub url: String,
    /// Title.
    pub title: String,
    /// Aggregate visit count.
    pub visit_count: u32,
    /// Last visit timestamp.
    pub visited_at_secs: i64,
}

impl From<&HistoryViewItem> for DeletedEntry {
    fn from(item: &HistoryViewItem) -> Self {
        Self {
            url: item.url.clone(),
            title: item.title.clone(),
            visit_count: item.visit_count,
            visited_at_secs: item.visited_at_secs,
        }
    }
}

/// Side effects the host must perform after a reducer step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryEffect {
    /// Open a URL.
    Navigate {
        /// Target URL.
        url: String,
        /// Where to open it.
        disposition: Disposition,
    },
    /// Open several URLs in background tabs.
    OpenMany(Vec<String>),
    /// Remove entries from storage and the in-memory snapshot.
    Delete {
        /// What to delete.
        spec: DeleteSpec,
        /// Snapshot of what was removed (for undo).
        removed: Vec<DeletedEntry>,
    },
    /// Re-insert previously deleted entries.
    Restore(Vec<DeletedEntry>),
    /// Copy text to the system clipboard.
    CopyUrl(String),
    /// Add a bookmark.
    Bookmark {
        /// Page URL.
        url: String,
        /// Page title.
        title: String,
    },
    /// Reopen the closed tab at this `TabManager` stack index.
    RestoreClosedTab(usize),
    /// Replace the search box text.
    SetSearchText(String),
    /// Move keyboard focus into the search box.
    FocusSearch,
}

/// Rows of the context menu, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItem {
    /// Open in new background tab.
    OpenNewTab,
    /// Open in an incognito tab.
    OpenIncognito,
    /// Copy URL.
    CopyUrl,
    /// Bookmark page.
    Bookmark,
    /// Filter by this site.
    FilterBySite,
    /// Delete this entry.
    DeleteEntry,
    /// Forget this site.
    ForgetSite,
}

impl MenuItem {
    /// All items in order.
    pub const ALL: [Self; 7] = [
        Self::OpenNewTab,
        Self::OpenIncognito,
        Self::CopyUrl,
        Self::Bookmark,
        Self::FilterBySite,
        Self::DeleteEntry,
        Self::ForgetSite,
    ];

    /// Menu label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::OpenNewTab => "Open in new tab",
            Self::OpenIncognito => "Open in incognito",
            Self::CopyUrl => "Copy URL",
            Self::Bookmark => "Bookmark page",
            Self::FilterBySite => "Filter by this site",
            Self::DeleteEntry => "Delete entry",
            Self::ForgetSite => "Forget this site",
        }
    }

    /// Whether the row is destructive (painted in the danger color).
    pub const fn is_danger(self) -> bool {
        matches!(self, Self::DeleteEntry | Self::ForgetSite)
    }
}

/// Open context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuState {
    /// Anchor X in logical window coordinates.
    pub x: u32,
    /// Anchor Y in logical window coordinates.
    pub y: u32,
    /// Target entry URL.
    pub url: String,
    /// Hovered / keyboard-highlighted item index.
    pub hover: Option<usize>,
}

/// Open Clear History dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClearDialog {
    /// Selected range.
    pub range: ClearRange,
}

/// Bottom toast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    /// Message text (`Deleted N item(s)`).
    pub text: String,
    /// Expiry on the [`TimeCtx::now_ms`] clock.
    pub expires_ms: u64,
}

/// Keyboard commands routed to the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryKey {
    /// Move focus up.
    Up,
    /// Move focus down.
    Down,
    /// Jump to the first row.
    Home,
    /// Jump to the last row.
    End,
    /// Move focus up by a page.
    PageUp,
    /// Move focus down by a page.
    PageDown,
    /// Activate.
    Enter,
    /// Delete.
    Delete,
    /// Toggle selection.
    Space,
}

/// Everything the user can do on the History page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryAction {
    /// Search text changed.
    SetQuery(String),
    /// Primary click on a row body.
    ClickEntry {
        /// Entry URL.
        url: String,
        /// Ctrl held.
        ctrl: bool,
        /// Shift held.
        shift: bool,
    },
    /// Middle click on a row.
    MiddleClickEntry(String),
    /// Click on a row checkbox.
    ToggleCheckbox {
        /// Entry URL.
        url: String,
        /// Shift held (range select).
        shift: bool,
    },
    /// Open the context menu for a row.
    OpenMenu {
        /// Entry URL.
        url: String,
        /// Anchor X.
        x: u32,
        /// Anchor Y.
        y: u32,
    },
    /// Hover a menu row.
    MenuHover(Option<usize>),
    /// Activate a menu row.
    MenuActivate(usize),
    /// Close the menu.
    CloseMenu,
    /// Delete one entry.
    DeleteEntry(String),
    /// Delete the current selection.
    DeleteSelected,
    /// Open the current selection in background tabs.
    OpenSelected,
    /// Clear the selection.
    CancelSelection,
    /// Select every visible entry.
    SelectAll,
    /// Forget a site.
    ForgetSite(String),
    /// Restrict the list to one site.
    FilterBySite(String),
    /// Remove the site restriction.
    ClearSiteFilter,
    /// Open the Clear History dialog.
    OpenClearDialog,
    /// Choose a dialog range.
    DialogSelect(ClearRange),
    /// Confirm the dialog.
    DialogConfirm,
    /// Dismiss the dialog.
    DialogCancel,
    /// Undo the last deletion.
    Undo,
    /// Clock tick (expires the toast).
    Tick,
    /// Switch pane.
    SetPane(Pane),
    /// Switch view mode.
    SetView(ViewMode),
    /// Cycle the date filter chip.
    CycleDateFilter,
    /// Cycle the sort chip.
    CycleSort,
    /// Toggle collapsing of consecutive same-site visits.
    ToggleCollapseRuns,
    /// Expand / collapse a site section.
    ToggleSite(String),
    /// Expand / collapse a collapsed run.
    ToggleRun(String),
    /// Keyboard command.
    Key(HistoryKey),
    /// Escape pressed.
    Escape,
    /// Ctrl+F pressed.
    FocusSearch,
    /// Restore a recently closed tab.
    RestoreClosed(usize),
}

/// Canonical site key of a URL (empty for non-host URLs).
pub fn site_of(url: &str) -> String {
    petal_core::site_key_from_url(url)
}

fn contains_ci(hay: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if needle_lower.is_ascii() {
        let n = needle_lower.as_bytes();
        return hay
            .as_bytes()
            .windows(n.len())
            .any(|w| w.eq_ignore_ascii_case(n));
    }
    hay.to_lowercase().contains(needle_lower)
}

/// Whether `title` / `url` match every whitespace-separated term of `query`.
pub fn matches_query(title: &str, url: &str, query: &str) -> bool {
    query.split_whitespace().all(|term| {
        let term = if term.is_ascii() {
            term.to_ascii_lowercase()
        } else {
            term.to_lowercase()
        };
        contains_ci(title, &term) || contains_ci(url, &term)
    })
}

/// One displayed entry row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryRow {
    /// Index into the source items slice.
    pub item: usize,
    /// Number of hidden consecutive same-site visits folded into this row.
    pub run_extra: u32,
    /// Whether the run is currently expanded.
    pub run_expanded: bool,
}

/// Kind of display group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupKind {
    /// Chronological section with an outside heading.
    Date,
    /// Domain section with an in-card header.
    Site {
        /// Site key (empty for local pages).
        site: String,
        /// Sum of visit counts.
        visits: u64,
        /// Whether entries are shown.
        expanded: bool,
    },
}

/// A date or site section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// Section kind.
    pub kind: GroupKind,
    /// Heading / site label.
    pub label: String,
    /// Number of matching entries in the section (even when collapsed).
    pub count: usize,
    /// Representative item index (for site favicon / fallback badge even when collapsed).
    pub rep_item: usize,
    /// Displayed entries (empty when a site section is collapsed).
    pub entries: Vec<EntryRow>,
    /// Document-space offset from the timeline top.
    pub top: u32,
    /// Total height including heading.
    pub height: u32,
}

/// Fully derived display model for the All History pane.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryRows {
    /// Sections in display order.
    pub groups: Vec<Group>,
    /// Displayed entry items in display order (keyboard / range navigation order).
    pub nav: Vec<usize>,
    /// Number of entries matching every filter.
    pub matched: usize,
    /// Total document height of all groups.
    pub total_height: u32,
}

impl HistoryRows {
    /// Index of the first group whose bottom edge is below `y` (binary search).
    pub fn first_group_at(&self, y: u32) -> usize {
        self.groups
            .partition_point(|g| g.top.saturating_add(g.height) <= y)
    }
}

/// Complete History page state.
#[derive(Debug, Clone)]
pub struct HistoryState {
    /// Active pane.
    pub pane: Pane,
    /// Grouping mode.
    pub view: ViewMode,
    /// Date filter.
    pub date_filter: DateFilter,
    /// Sort order.
    pub sort: SortOrder,
    /// Collapse consecutive same-site visits in By Date.
    pub collapse_runs: bool,
    /// Search text.
    pub query: String,
    /// Active "filter by site" restriction.
    pub site_filter: Option<String>,
    /// Selected entry URLs.
    pub selected: BTreeSet<String>,
    /// Range-selection anchor.
    pub anchor: Option<String>,
    /// Keyboard focus row.
    pub focus: Option<String>,
    /// Sites whose default expansion is flipped.
    pub toggled_sites: HashSet<String>,
    /// Runs (by first URL) that are expanded.
    pub expanded_runs: HashSet<String>,
    /// Open context menu.
    pub menu: Option<MenuState>,
    /// Open clear dialog.
    pub dialog: Option<ClearDialog>,
    /// Visible toast.
    pub toast: Option<Toast>,
    /// Entries removed by the last deletion.
    pub undo: Option<Vec<DeletedEntry>>,
    /// Bumped on any change affecting derived rows (cache key).
    pub revision: u64,
}

impl Default for HistoryState {
    fn default() -> Self {
        Self {
            pane: Pane::default(),
            view: ViewMode::default(),
            date_filter: DateFilter::default(),
            sort: SortOrder::default(),
            collapse_runs: true,
            query: String::new(),
            site_filter: None,
            selected: BTreeSet::new(),
            anchor: None,
            focus: None,
            toggled_sites: HashSet::new(),
            expanded_runs: HashSet::new(),
            menu: None,
            dialog: None,
            toast: None,
            undo: None,
            revision: 0,
        }
    }
}

impl HistoryState {
    /// Whether any entry is checked (checkboxes stay visible).
    pub fn multi_select(&self) -> bool {
        !self.selected.is_empty()
    }

    /// Whether a site section is expanded.
    pub fn is_site_expanded(&self, site: &str) -> bool {
        let default = !self.query.trim().is_empty() || self.site_filter.is_some();
        default ^ self.toggled_sites.contains(site)
    }

    /// Item indices passing query / date / site filters, ordered per [`SortOrder`].
    pub fn filtered(&self, items: &[HistoryViewItem], ctx: &TimeCtx) -> Vec<usize> {
        let today = ctx.today_day();
        let query = self.query.trim();
        let mut out: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, it)| {
                self.date_filter
                    .matches(ctx.day_of(it.visited_at_secs), today)
                    && self
                        .site_filter
                        .as_deref()
                        .is_none_or(|s| site_of(&it.url) == s)
                    && (query.is_empty() || matches_query(&it.title, &it.url, query))
            })
            .map(|(i, _)| i)
            .collect();
        match self.sort {
            SortOrder::MostRecent => out.sort_by(|&a, &b| {
                items[b]
                    .visited_at_secs
                    .cmp(&items[a].visited_at_secs)
                    .then(a.cmp(&b))
            }),
            SortOrder::MostVisited => out.sort_by(|&a, &b| {
                items[b]
                    .visit_count
                    .cmp(&items[a].visit_count)
                    .then(items[b].visited_at_secs.cmp(&items[a].visited_at_secs))
                    .then(a.cmp(&b))
            }),
        }
        out
    }

    /// Builds the grouped display model.
    #[allow(clippy::too_many_lines)]
    pub fn build_rows(&self, items: &[HistoryViewItem], ctx: &TimeCtx) -> HistoryRows {
        let order = self.filtered(items, ctx);
        let matched = order.len();
        let mut groups: Vec<Group> = Vec::new();

        match self.view {
            ViewMode::ByDate => {
                let today = ctx.today_day();
                let mut buckets: Vec<(String, Vec<usize>)> = Vec::new();
                if self.sort == SortOrder::MostVisited {
                    if !order.is_empty() {
                        buckets.push(("Most visited".to_owned(), order));
                    }
                } else {
                    let mut last_day = None;
                    for idx in order {
                        let day = ctx.day_of(items[idx].visited_at_secs);
                        if last_day == Some(day) {
                            if let Some(b) = buckets.last_mut() {
                                b.1.push(idx);
                            }
                        } else {
                            last_day = Some(day);
                            buckets.push((format_date_section_label(day, today), vec![idx]));
                        }
                    }
                }
                for (label, idxs) in buckets {
                    let count = idxs.len();
                    let rep_item = idxs.first().copied().unwrap_or(0);
                    let entries = self.fold_runs(items, &idxs);
                    groups.push(Group {
                        kind: GroupKind::Date,
                        label,
                        count,
                        rep_item,
                        entries,
                        top: 0,
                        height: 0,
                    });
                }
            }
            ViewMode::BySite => {
                let mut sites: Vec<(String, Vec<usize>)> = Vec::new();
                let mut index_of: std::collections::HashMap<String, usize> =
                    std::collections::HashMap::new();
                for idx in order {
                    let site = site_of(&items[idx].url);
                    let slot = *index_of.entry(site.clone()).or_insert_with(|| {
                        sites.push((site, Vec::new()));
                        sites.len() - 1
                    });
                    sites[slot].1.push(idx);
                }
                if self.sort == SortOrder::MostVisited {
                    let visits = |g: &(String, Vec<usize>)| -> u64 {
                        g.1.iter().map(|&i| u64::from(items[i].visit_count)).sum()
                    };
                    sites.sort_by_key(|g| std::cmp::Reverse(visits(g)));
                }
                for (site, idxs) in sites {
                    let visits = idxs.iter().map(|&i| u64::from(items[i].visit_count)).sum();
                    let expanded = self.is_site_expanded(&site);
                    let label = if site.is_empty() {
                        "Local pages".to_owned()
                    } else {
                        site.clone()
                    };
                    let count = idxs.len();
                    let rep_item = idxs.first().copied().unwrap_or(0);
                    let entries = if expanded {
                        idxs.iter()
                            .map(|&item| EntryRow {
                                item,
                                run_extra: 0,
                                run_expanded: false,
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    groups.push(Group {
                        kind: GroupKind::Site {
                            site,
                            visits,
                            expanded,
                        },
                        label,
                        count,
                        rep_item,
                        entries,
                        top: 0,
                        height: 0,
                    });
                }
            }
        }

        let mut y = 0_u32;
        let mut nav = Vec::new();
        for (pos, g) in groups.iter_mut().enumerate() {
            let rows = u32::try_from(g.entries.len()).unwrap_or(u32::MAX);
            let body = rows.saturating_mul(HISTORY_ROW_HEIGHT_PX);
            match g.kind {
                GroupKind::Date => {
                    if pos > 0 {
                        y = y.saturating_add(SECTION_GAP_PX);
                    }
                    g.top = y;
                    g.height = SECTION_HEADING_H_PX.saturating_add(body);
                }
                GroupKind::Site { .. } => {
                    if pos > 0 {
                        y = y.saturating_add(SITE_GAP_PX);
                    }
                    g.top = y;
                    g.height = SITE_HEADER_H_PX.saturating_add(body);
                }
            }
            y = y.saturating_add(g.height);
            nav.extend(g.entries.iter().map(|e| e.item));
        }

        HistoryRows {
            groups,
            nav,
            matched,
            total_height: y,
        }
    }

    fn fold_runs(&self, items: &[HistoryViewItem], idxs: &[usize]) -> Vec<EntryRow> {
        let fold = self.collapse_runs && self.sort == SortOrder::MostRecent;
        let mut rows: Vec<EntryRow> = Vec::with_capacity(idxs.len());
        if !fold {
            rows.extend(idxs.iter().map(|&item| EntryRow {
                item,
                run_extra: 0,
                run_expanded: false,
            }));
            return rows;
        }
        let mut pos = 0;
        while pos < idxs.len() {
            let head = idxs[pos];
            let head_site = site_of(&items[head].url);
            let mut end = pos + 1;
            if !head_site.is_empty() {
                while end < idxs.len() && site_of(&items[idxs[end]].url) == head_site {
                    end += 1;
                }
            }
            let extra = u32::try_from(end - pos - 1).unwrap_or(u32::MAX);
            let expanded = extra > 0 && self.expanded_runs.contains(&items[head].url);
            rows.push(EntryRow {
                item: head,
                run_extra: extra,
                run_expanded: expanded,
            });
            if expanded {
                rows.extend(idxs[pos + 1..end].iter().map(|&item| EntryRow {
                    item,
                    run_extra: 0,
                    run_expanded: false,
                }));
            }
            pos = end;
        }
        rows
    }

    /// Recently closed tabs matching the search text, newest first (input is already newest first).
    pub fn closed_visible(&self, closed: &[ClosedTabViewItem]) -> Vec<usize> {
        let q = self.query.trim();
        closed
            .iter()
            .enumerate()
            .filter(|(_, c)| q.is_empty() || matches_query(&c.title, &c.url, q))
            .map(|(i, _)| i)
            .collect()
    }

    /// Drops selection / focus entries that no longer exist after the data changed.
    pub fn sync_with_items(&mut self, items: &[HistoryViewItem]) {
        let live: HashSet<&str> = items.iter().map(|i| i.url.as_str()).collect();
        self.selected.retain(|u| live.contains(u.as_str()));
        if self.anchor.as_deref().is_some_and(|u| !live.contains(u)) {
            self.anchor = None;
        }
        if self.focus.as_deref().is_some_and(|u| !live.contains(u)) {
            self.focus = None;
        }
        self.revision = self.revision.wrapping_add(1);
    }

    fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    fn range_between(items: &[HistoryViewItem], nav: &[usize], a: &str, b: &str) -> Vec<String> {
        let pos = |u: &str| nav.iter().position(|&i| items[i].url == u);
        match (pos(a), pos(b)) {
            (Some(x), Some(y)) => {
                let (lo, hi) = (x.min(y), x.max(y));
                nav[lo..=hi].iter().map(|&i| items[i].url.clone()).collect()
            }
            _ => vec![b.to_owned()],
        }
    }

    fn toggle_select(&mut self, url: &str) {
        if !self.selected.remove(url) {
            self.selected.insert(url.to_owned());
        }
        self.anchor = Some(url.to_owned());
        self.focus = Some(url.to_owned());
    }

    fn select_range_to(&mut self, items: &[HistoryViewItem], ctx: &TimeCtx, url: &str) {
        let nav = self.build_rows(items, ctx).nav;
        let anchor = self.anchor.clone().unwrap_or_else(|| url.to_owned());
        self.selected = Self::range_between(items, &nav, &anchor, url)
            .into_iter()
            .collect();
        self.anchor = Some(anchor);
        self.focus = Some(url.to_owned());
    }

    fn delete_effect(
        &mut self,
        items: &[HistoryViewItem],
        ctx: &TimeCtx,
        spec: DeleteSpec,
    ) -> Vec<HistoryEffect> {
        let removed: Vec<DeletedEntry> = items
            .iter()
            .filter(|i| spec.matches(i))
            .map(DeletedEntry::from)
            .collect();
        if removed.is_empty() {
            return Vec::new();
        }
        let gone: HashSet<&str> = removed.iter().map(|r| r.url.as_str()).collect();
        self.selected.retain(|u| !gone.contains(u.as_str()));
        if self.focus.as_deref().is_some_and(|u| gone.contains(u)) {
            self.focus = None;
        }
        if self.anchor.as_deref().is_some_and(|u| gone.contains(u)) {
            self.anchor = None;
        }
        let n = removed.len();
        self.toast = Some(Toast {
            text: format!("Deleted {n} item{}", if n == 1 { "" } else { "s" }),
            expires_ms: ctx.now_ms.saturating_add(TOAST_MS),
        });
        self.undo = Some(removed.clone());
        self.bump();
        vec![HistoryEffect::Delete { spec, removed }]
    }

    fn navigate(url: &str, disposition: Disposition) -> HistoryEffect {
        HistoryEffect::Navigate {
            url: url.to_owned(),
            disposition,
        }
    }

    /// Applies one action and returns the effects the host must execute.
    #[allow(clippy::too_many_lines)]
    pub fn apply(
        &mut self,
        items: &[HistoryViewItem],
        ctx: &TimeCtx,
        action: HistoryAction,
    ) -> Vec<HistoryEffect> {
        use HistoryAction as A;
        match action {
            A::SetQuery(q) => {
                if q != self.query {
                    self.query = q;
                    self.bump();
                }
                Vec::new()
            }
            A::ClickEntry { url, ctrl, shift } => {
                self.menu = None;
                if shift {
                    self.select_range_to(items, ctx, &url);
                    self.bump();
                    Vec::new()
                } else if ctrl {
                    vec![Self::navigate(&url, Disposition::BackgroundTab)]
                } else if self.multi_select() {
                    self.toggle_select(&url);
                    self.bump();
                    Vec::new()
                } else {
                    vec![Self::navigate(&url, Disposition::CurrentTab)]
                }
            }
            A::MiddleClickEntry(url) => {
                self.menu = None;
                vec![Self::navigate(&url, Disposition::BackgroundTab)]
            }
            A::ToggleCheckbox { url, shift } => {
                self.menu = None;
                if shift {
                    self.select_range_to(items, ctx, &url);
                } else {
                    self.toggle_select(&url);
                }
                self.bump();
                Vec::new()
            }
            A::OpenMenu { url, x, y } => {
                self.focus = Some(url.clone());
                self.menu = Some(MenuState {
                    x,
                    y,
                    url,
                    hover: None,
                });
                Vec::new()
            }
            A::MenuHover(h) => {
                if let Some(m) = &mut self.menu {
                    m.hover = h;
                }
                Vec::new()
            }
            A::CloseMenu => {
                self.menu = None;
                Vec::new()
            }
            A::MenuActivate(idx) => {
                let Some(menu) = self.menu.take() else {
                    return Vec::new();
                };
                let Some(item) = MenuItem::ALL.get(idx).copied() else {
                    return Vec::new();
                };
                let Some(entry) = items.iter().find(|i| i.url == menu.url) else {
                    return Vec::new();
                };
                let site = site_of(&entry.url);
                match item {
                    MenuItem::OpenNewTab => {
                        vec![Self::navigate(&entry.url, Disposition::BackgroundTab)]
                    }
                    MenuItem::OpenIncognito => {
                        vec![Self::navigate(&entry.url, Disposition::Incognito)]
                    }
                    MenuItem::CopyUrl => vec![HistoryEffect::CopyUrl(entry.url.clone())],
                    MenuItem::Bookmark => vec![HistoryEffect::Bookmark {
                        url: entry.url.clone(),
                        title: entry.title.clone(),
                    }],
                    MenuItem::FilterBySite => {
                        if site.is_empty() {
                            Vec::new()
                        } else {
                            self.apply(items, ctx, A::FilterBySite(site))
                        }
                    }
                    MenuItem::DeleteEntry => {
                        self.delete_effect(items, ctx, DeleteSpec::Urls(vec![entry.url.clone()]))
                    }
                    MenuItem::ForgetSite => {
                        if site.is_empty() {
                            Vec::new()
                        } else {
                            self.delete_effect(items, ctx, DeleteSpec::Host(site))
                        }
                    }
                }
            }
            A::DeleteEntry(url) => self.delete_effect(items, ctx, DeleteSpec::Urls(vec![url])),
            A::DeleteSelected => {
                let urls: Vec<String> = self.selected.iter().cloned().collect();
                self.delete_effect(items, ctx, DeleteSpec::Urls(urls))
            }
            A::OpenSelected => {
                let nav = self.build_rows(items, ctx).nav;
                let urls: Vec<String> = nav
                    .iter()
                    .filter(|&&i| self.selected.contains(&items[i].url))
                    .map(|&i| items[i].url.clone())
                    .collect();
                if urls.is_empty() {
                    Vec::new()
                } else {
                    vec![HistoryEffect::OpenMany(urls)]
                }
            }
            A::CancelSelection => {
                self.selected.clear();
                self.anchor = None;
                self.bump();
                Vec::new()
            }
            A::SelectAll => {
                let nav = self.build_rows(items, ctx).nav;
                self.selected = nav.iter().map(|&i| items[i].url.clone()).collect();
                self.bump();
                Vec::new()
            }
            A::ForgetSite(site) => {
                if site.is_empty() {
                    Vec::new()
                } else {
                    self.delete_effect(items, ctx, DeleteSpec::Host(site))
                }
            }
            A::FilterBySite(site) => {
                if !site.is_empty() {
                    self.site_filter = Some(site);
                    self.pane = Pane::AllHistory;
                    self.bump();
                }
                Vec::new()
            }
            A::ClearSiteFilter => {
                self.site_filter = None;
                self.bump();
                Vec::new()
            }
            A::OpenClearDialog => {
                self.menu = None;
                self.dialog = Some(ClearDialog {
                    range: ClearRange::Today,
                });
                Vec::new()
            }
            A::DialogSelect(range) => {
                if let Some(d) = &mut self.dialog {
                    d.range = range;
                }
                Vec::new()
            }
            A::DialogCancel => {
                self.dialog = None;
                Vec::new()
            }
            A::DialogConfirm => {
                let Some(d) = self.dialog.take() else {
                    return Vec::new();
                };
                let spec = d
                    .range
                    .start_secs(ctx)
                    .map_or(DeleteSpec::All, |start_secs| DeleteSpec::Since {
                        start_secs,
                    });
                self.delete_effect(items, ctx, spec)
            }
            A::Undo => match self.undo.take() {
                Some(entries) if !entries.is_empty() => {
                    self.toast = None;
                    self.bump();
                    vec![HistoryEffect::Restore(entries)]
                }
                _ => Vec::new(),
            },
            A::Tick => {
                if self
                    .toast
                    .as_ref()
                    .is_some_and(|t| ctx.now_ms >= t.expires_ms)
                {
                    self.toast = None;
                    self.undo = None;
                }
                Vec::new()
            }
            A::SetPane(p) => {
                if self.pane != p {
                    self.pane = p;
                    self.selected.clear();
                    self.anchor = None;
                    self.focus = None;
                    self.menu = None;
                    self.bump();
                }
                Vec::new()
            }
            A::SetView(v) => {
                if self.view != v {
                    self.view = v;
                    self.bump();
                }
                Vec::new()
            }
            A::CycleDateFilter => {
                self.date_filter = self.date_filter.next();
                self.bump();
                Vec::new()
            }
            A::CycleSort => {
                self.sort = self.sort.next();
                self.bump();
                Vec::new()
            }
            A::ToggleCollapseRuns => {
                self.collapse_runs = !self.collapse_runs;
                self.bump();
                Vec::new()
            }
            A::ToggleSite(site) => {
                if !self.toggled_sites.remove(&site) {
                    self.toggled_sites.insert(site);
                }
                self.bump();
                Vec::new()
            }
            A::ToggleRun(url) => {
                if !self.expanded_runs.remove(&url) {
                    self.expanded_runs.insert(url);
                }
                self.bump();
                Vec::new()
            }
            A::FocusSearch => vec![HistoryEffect::FocusSearch],
            A::RestoreClosed(idx) => vec![HistoryEffect::RestoreClosedTab(idx)],
            A::Escape => {
                if self.menu.take().is_some() || self.dialog.take().is_some() {
                    return Vec::new();
                }
                if self.multi_select() {
                    self.selected.clear();
                    self.anchor = None;
                    self.bump();
                } else if !self.query.is_empty() {
                    self.query.clear();
                    self.bump();
                    return vec![HistoryEffect::SetSearchText(String::new())];
                } else if self.site_filter.is_some() {
                    self.site_filter = None;
                    self.bump();
                }
                Vec::new()
            }
            A::Key(key) => self.apply_key(items, ctx, key),
        }
    }

    fn apply_key(
        &mut self,
        items: &[HistoryViewItem],
        ctx: &TimeCtx,
        key: HistoryKey,
    ) -> Vec<HistoryEffect> {
        if let Some(menu) = &mut self.menu {
            let last = MenuItem::ALL.len() - 1;
            match key {
                HistoryKey::Up => {
                    menu.hover = Some(menu.hover.map_or(last, |h| h.saturating_sub(1)));
                }
                HistoryKey::Down => {
                    menu.hover = Some(menu.hover.map_or(0, |h| (h + 1).min(last)));
                }
                HistoryKey::Enter => {
                    if let Some(h) = menu.hover {
                        return self.apply(items, ctx, HistoryAction::MenuActivate(h));
                    }
                }
                _ => {}
            }
            return Vec::new();
        }
        if let Some(dialog) = &mut self.dialog {
            let pos = ClearRange::ALL
                .iter()
                .position(|r| *r == dialog.range)
                .unwrap_or(0);
            match key {
                HistoryKey::Up => dialog.range = ClearRange::ALL[pos.saturating_sub(1)],
                HistoryKey::Down => dialog.range = ClearRange::ALL[(pos + 1).min(4)],
                HistoryKey::Enter => return self.apply(items, ctx, HistoryAction::DialogConfirm),
                _ => {}
            }
            return Vec::new();
        }
        let nav = self.build_rows(items, ctx).nav;
        let cur = self
            .focus
            .as_deref()
            .and_then(|f| nav.iter().position(|&i| items[i].url == f));
        let last = nav.len().saturating_sub(1);
        let target = match key {
            HistoryKey::Up => Some(cur.map_or(last, |c| c.saturating_sub(1))),
            HistoryKey::Down => Some(cur.map_or(0, |c| (c + 1).min(last))),
            HistoryKey::PageUp => Some(cur.map_or(0, |c| c.saturating_sub(8))),
            HistoryKey::PageDown => Some(cur.map_or(last, |c| (c + 8).min(last))),
            HistoryKey::Home => Some(0),
            HistoryKey::End => Some(last),
            _ => None,
        };
        if let Some(t) = target {
            if let Some(&item) = nav.get(t) {
                self.focus = Some(items[item].url.clone());
            }
            return Vec::new();
        }
        let Some(focus) = self
            .focus
            .clone()
            .filter(|f| nav.iter().any(|&i| items[i].url == *f))
        else {
            return Vec::new();
        };
        match key {
            HistoryKey::Enter => vec![Self::navigate(&focus, Disposition::CurrentTab)],
            HistoryKey::Delete => {
                if self.multi_select() {
                    self.apply(items, ctx, HistoryAction::DeleteSelected)
                } else {
                    self.apply(items, ctx, HistoryAction::DeleteEntry(focus))
                }
            }
            HistoryKey::Space => {
                self.toggle_select(&focus);
                self.bump();
                Vec::new()
            }
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_796_234_400; // 2026-12-02 18:00:00 UTC
    const OFFSET: i64 = -3 * 3_600;

    fn ctx() -> TimeCtx {
        TimeCtx {
            now_secs: NOW,
            now_ms: 10_000,
            utc_offset_secs: OFFSET,
        }
    }

    fn item(title: &str, url: &str, ago_secs: i64, visits: u32) -> HistoryViewItem {
        HistoryViewItem {
            title: title.to_owned(),
            url: url.to_owned(),
            visited_at_secs: NOW - ago_secs,
            visit_count: visits,
            favicon_rgba_16x16: None,
        }
    }

    fn sample() -> Vec<HistoryViewItem> {
        vec![
            item(
                "Rust & Cargo Docs",
                "https://doc.rust-lang.org/cargo/?a=1&b=2",
                60,
                3,
            ),
            item("Rust Home", "https://www.rust-lang.org/", 600, 9),
            item("GitHub", "https://github.com/rust-lang/rust", 3_600, 5),
            item("News", "https://news.ycombinator.com/", 86_400, 2),
            item("Old Article", "https://example.com/archive", 9 * 86_400, 1),
            item("Local file", "file:///C:/notes.html", 10 * 86_400, 1),
        ]
    }

    fn urls(items: &[HistoryViewItem], idxs: &[usize]) -> Vec<String> {
        idxs.iter().map(|&i| items[i].url.clone()).collect()
    }

    #[test]
    fn search_matches_title_domain_and_full_url_case_insensitively() {
        let items = sample();
        let mut st = HistoryState::default();
        st.apply(&items, &ctx(), HistoryAction::SetQuery("CARGO".into()));
        assert_eq!(st.filtered(&items, &ctx()), vec![0]);
        st.apply(
            &items,
            &ctx(),
            HistoryAction::SetQuery("ycombinator".into()),
        );
        assert_eq!(st.filtered(&items, &ctx()), vec![3]);
        st.apply(&items, &ctx(), HistoryAction::SetQuery("a=1&b=2".into()));
        assert_eq!(st.filtered(&items, &ctx()), vec![0]);
        st.apply(&items, &ctx(), HistoryAction::SetQuery("rust docs".into()));
        assert_eq!(st.filtered(&items, &ctx()), vec![0]);
        st.apply(&items, &ctx(), HistoryAction::SetQuery("zzz".into()));
        assert!(st.filtered(&items, &ctx()).is_empty());
    }

    #[test]
    fn date_filters_partition_by_local_day() {
        let items = sample();
        let mut st = HistoryState::default();
        let pick = |st: &HistoryState| st.filtered(&items, &ctx());
        st.date_filter = DateFilter::Today;
        assert_eq!(pick(&st), vec![0, 1, 2]);
        st.date_filter = DateFilter::Yesterday;
        assert_eq!(pick(&st), vec![3]);
        st.date_filter = DateFilter::Last7Days;
        assert_eq!(pick(&st), vec![0, 1, 2, 3]);
        st.date_filter = DateFilter::Older;
        assert_eq!(pick(&st), vec![4, 5]);
        st.date_filter = DateFilter::Older.next();
        assert_eq!(st.date_filter, DateFilter::All);
    }

    #[test]
    fn sort_most_visited_orders_by_visit_count() {
        let items = sample();
        let mut st = HistoryState::default();
        st.apply(&items, &ctx(), HistoryAction::CycleSort);
        assert_eq!(st.sort, SortOrder::MostVisited);
        assert_eq!(&st.filtered(&items, &ctx())[..3], &[1, 2, 0]);
        let rows = st.build_rows(&items, &ctx());
        assert_eq!(rows.groups.len(), 1);
        assert_eq!(rows.groups[0].label, "Most visited");
    }

    #[test]
    fn by_date_groups_and_folds_consecutive_same_site_visits() {
        let mut items = sample();
        items.insert(
            1,
            item("Cargo Book", "https://doc.rust-lang.org/book/", 120, 1),
        );
        items.insert(
            2,
            item("Cargo Ref", "https://doc.rust-lang.org/reference/", 180, 1),
        );
        let mut st = HistoryState::default();
        let rows = st.build_rows(&items, &ctx());
        assert_eq!(rows.groups[0].label, "Today");
        // 3 doc.rust-lang.org visits fold into one displayed row.
        assert_eq!(rows.groups[0].count, 5);
        assert_eq!(rows.groups[0].entries[0].run_extra, 2);
        assert_eq!(rows.groups[0].entries.len(), 3);
        // Expanding shows the hidden members; disabling folding shows everything.
        st.apply(
            &items,
            &ctx(),
            HistoryAction::ToggleRun(items[0].url.clone()),
        );
        let rows = st.build_rows(&items, &ctx());
        assert_eq!(rows.groups[0].entries.len(), 5);
        assert!(rows.groups[0].entries[0].run_expanded);
        st.apply(&items, &ctx(), HistoryAction::ToggleCollapseRuns);
        st.expanded_runs.clear();
        assert_eq!(st.build_rows(&items, &ctx()).groups[0].entries.len(), 5);
        assert_eq!(rows.groups[1].label, "Yesterday");
    }

    #[test]
    fn by_site_counts_visits_and_expands_on_demand() {
        let items = sample();
        let mut st = HistoryState::default();
        st.apply(&items, &ctx(), HistoryAction::SetView(ViewMode::BySite));
        let rows = st.build_rows(&items, &ctx());
        let rust = rows
            .groups
            .iter()
            .find(|g| g.label == "rust-lang.org")
            .expect("www is folded into rust-lang.org");
        assert_eq!(rust.count, 1);
        assert!(rows.groups.iter().any(|g| g.label == "Local pages"));
        assert!(rows.nav.is_empty(), "sites start collapsed");
        st.apply(
            &items,
            &ctx(),
            HistoryAction::ToggleSite("github.com".into()),
        );
        let rows = st.build_rows(&items, &ctx());
        assert_eq!(
            urls(&items, &rows.nav),
            vec!["https://github.com/rust-lang/rust"]
        );
        match &rows
            .groups
            .iter()
            .find(|g| g.label == "github.com")
            .unwrap()
            .kind
        {
            GroupKind::Site {
                visits, expanded, ..
            } => {
                assert_eq!(*visits, 5);
                assert!(*expanded);
            }
            GroupKind::Date => panic!("expected site group"),
        }
        // Searching auto-expands matching sites.
        st.apply(&items, &ctx(), HistoryAction::SetQuery("news".into()));
        assert_eq!(st.build_rows(&items, &ctx()).nav.len(), 1);
    }

    #[test]
    fn click_semantics_open_select_and_background_tab() {
        let items = sample();
        let mut st = HistoryState::default();
        let u = items[0].url.clone();
        assert_eq!(
            st.apply(
                &items,
                &ctx(),
                HistoryAction::ClickEntry {
                    url: u.clone(),
                    ctrl: false,
                    shift: false
                }
            ),
            vec![HistoryEffect::Navigate {
                url: u.clone(),
                disposition: Disposition::CurrentTab
            }]
        );
        assert_eq!(
            st.apply(
                &items,
                &ctx(),
                HistoryAction::ClickEntry {
                    url: u.clone(),
                    ctrl: true,
                    shift: false
                }
            ),
            vec![HistoryEffect::Navigate {
                url: u.clone(),
                disposition: Disposition::BackgroundTab
            }]
        );
        assert_eq!(
            st.apply(&items, &ctx(), HistoryAction::MiddleClickEntry(u.clone())),
            vec![HistoryEffect::Navigate {
                url: u.clone(),
                disposition: Disposition::BackgroundTab
            }]
        );
        // Checkbox starts multi-select; plain body click then toggles instead of navigating.
        st.apply(
            &items,
            &ctx(),
            HistoryAction::ToggleCheckbox {
                url: u.clone(),
                shift: false,
            },
        );
        assert!(st.multi_select());
        let v = items[1].url.clone();
        assert!(
            st.apply(
                &items,
                &ctx(),
                HistoryAction::ClickEntry {
                    url: v.clone(),
                    ctrl: false,
                    shift: false
                }
            )
            .is_empty()
        );
        assert_eq!(st.selected.len(), 2);
    }

    #[test]
    fn shift_click_selects_range_and_ctrl_a_selects_only_visible_results() {
        let items = sample();
        let mut st = HistoryState::default();
        st.apply(
            &items,
            &ctx(),
            HistoryAction::ToggleCheckbox {
                url: items[0].url.clone(),
                shift: false,
            },
        );
        st.apply(
            &items,
            &ctx(),
            HistoryAction::ToggleCheckbox {
                url: items[2].url.clone(),
                shift: true,
            },
        );
        assert_eq!(st.selected.len(), 3);
        assert!(st.selected.contains(&items[1].url));
        st.apply(&items, &ctx(), HistoryAction::CancelSelection);
        assert!(!st.multi_select());
        st.apply(&items, &ctx(), HistoryAction::SetQuery("rust".into()));
        st.apply(&items, &ctx(), HistoryAction::SelectAll);
        assert_eq!(st.selected.len(), 3, "only filtered rows are selected");
        assert!(!st.selected.contains(&items[3].url));
    }

    #[test]
    fn escape_unwinds_menu_dialog_selection_query_then_site_filter() {
        let items = sample();
        let mut st = HistoryState::default();
        st.apply(&items, &ctx(), HistoryAction::SetQuery("rust".into()));
        st.apply(
            &items,
            &ctx(),
            HistoryAction::FilterBySite("github.com".into()),
        );
        st.apply(&items, &ctx(), HistoryAction::SelectAll);
        st.apply(&items, &ctx(), HistoryAction::OpenClearDialog);
        st.apply(&items, &ctx(), HistoryAction::Escape);
        assert!(st.dialog.is_none() && st.multi_select());
        st.apply(&items, &ctx(), HistoryAction::Escape);
        assert!(!st.multi_select() && st.query == "rust");
        assert_eq!(
            st.apply(&items, &ctx(), HistoryAction::Escape),
            vec![HistoryEffect::SetSearchText(String::new())]
        );
        assert!(st.query.is_empty() && st.site_filter.is_some());
        st.apply(&items, &ctx(), HistoryAction::Escape);
        assert!(st.site_filter.is_none());
    }

    #[test]
    fn delete_entry_shows_toast_and_undo_restores_exact_rows() {
        let items = sample();
        let mut st = HistoryState::default();
        let fx = st.apply(
            &items,
            &ctx(),
            HistoryAction::DeleteEntry(items[1].url.clone()),
        );
        let [HistoryEffect::Delete { spec, removed }] = fx.as_slice() else {
            panic!("expected one delete effect, got {fx:?}");
        };
        assert_eq!(*spec, DeleteSpec::Urls(vec![items[1].url.clone()]));
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].visit_count, 9);
        assert_eq!(st.toast.as_ref().unwrap().text, "Deleted 1 item");
        let fx = st.apply(&items, &ctx(), HistoryAction::Undo);
        assert_eq!(fx, vec![HistoryEffect::Restore(removed.clone())]);
        assert!(st.toast.is_none() && st.undo.is_none());
        // A second undo is a no-op.
        assert!(st.apply(&items, &ctx(), HistoryAction::Undo).is_empty());
    }

    #[test]
    fn bulk_delete_plural_toast_and_open_selected_in_display_order() {
        let items = sample();
        let mut st = HistoryState::default();
        st.apply(
            &items,
            &ctx(),
            HistoryAction::ToggleCheckbox {
                url: items[2].url.clone(),
                shift: false,
            },
        );
        st.apply(
            &items,
            &ctx(),
            HistoryAction::ToggleCheckbox {
                url: items[0].url.clone(),
                shift: false,
            },
        );
        assert_eq!(
            st.apply(&items, &ctx(), HistoryAction::OpenSelected),
            vec![HistoryEffect::OpenMany(vec![
                items[0].url.clone(),
                items[2].url.clone()
            ])]
        );
        st.apply(&items, &ctx(), HistoryAction::DeleteSelected);
        assert_eq!(st.toast.as_ref().unwrap().text, "Deleted 2 items");
        assert!(!st.multi_select());
    }

    #[test]
    fn toast_expires_on_tick_and_drops_undo() {
        let items = sample();
        let mut st = HistoryState::default();
        st.apply(
            &items,
            &ctx(),
            HistoryAction::DeleteEntry(items[0].url.clone()),
        );
        let mut later = ctx();
        later.now_ms += TOAST_MS - 1;
        st.apply(&items, &later, HistoryAction::Tick);
        assert!(st.toast.is_some());
        later.now_ms += 1;
        st.apply(&items, &later, HistoryAction::Tick);
        assert!(st.toast.is_none() && st.undo.is_none());
    }

    #[test]
    fn clear_dialog_counts_each_range_and_confirm_builds_spec() {
        let items = sample();
        let c = ctx();
        assert_eq!(ClearRange::LastHour.count(&items, &c), 3);
        // Local midnight is 2026-12-02 00:00 -03:00; the first three rows are today.
        assert_eq!(ClearRange::Today.count(&items, &c), 3);
        assert_eq!(ClearRange::Last7Days.count(&items, &c), 4);
        assert_eq!(ClearRange::Last30Days.count(&items, &c), 6);
        assert_eq!(ClearRange::AllTime.count(&items, &c), 6);

        let mut st = HistoryState::default();
        st.apply(&items, &c, HistoryAction::OpenClearDialog);
        st.apply(
            &items,
            &c,
            HistoryAction::DialogSelect(ClearRange::Last7Days),
        );
        let fx = st.apply(&items, &c, HistoryAction::DialogConfirm);
        let [HistoryEffect::Delete { spec, removed }] = fx.as_slice() else {
            panic!("expected delete, got {fx:?}");
        };
        assert_eq!(
            *spec,
            DeleteSpec::Since {
                start_secs: NOW - 7 * 86_400
            }
        );
        assert_eq!(removed.len(), 4);
        assert!(st.dialog.is_none());

        st.apply(&items, &c, HistoryAction::OpenClearDialog);
        st.apply(&items, &c, HistoryAction::DialogSelect(ClearRange::AllTime));
        let fx = st.apply(&items, &c, HistoryAction::DialogConfirm);
        assert!(
            matches!(&fx[0], HistoryEffect::Delete { spec: DeleteSpec::All, removed } if removed.len() == 6)
        );
        // Cancel closes without effects.
        st.apply(&items, &c, HistoryAction::OpenClearDialog);
        assert!(st.apply(&items, &c, HistoryAction::DialogCancel).is_empty());
        assert!(st.dialog.is_none());
    }

    #[test]
    fn empty_range_confirm_closes_dialog_without_toast() {
        let items: Vec<HistoryViewItem> = vec![item("Old", "https://old.example/", 40 * 86_400, 1)];
        let mut st = HistoryState::default();
        st.apply(&items, &ctx(), HistoryAction::OpenClearDialog);
        let fx = st.apply(&items, &ctx(), HistoryAction::DialogConfirm);
        assert!(fx.is_empty() && st.dialog.is_none() && st.toast.is_none());
    }

    #[test]
    fn forget_site_targets_host_and_filter_by_site_restricts_list() {
        let items = sample();
        let mut st = HistoryState::default();
        let fx = st.apply(
            &items,
            &ctx(),
            HistoryAction::ForgetSite("rust-lang.org".into()),
        );
        let [HistoryEffect::Delete { spec, removed }] = fx.as_slice() else {
            panic!("expected delete");
        };
        assert_eq!(*spec, DeleteSpec::Host("rust-lang.org".into()));
        assert_eq!(
            removed.len(),
            1,
            "www folds into the site; doc. is a distinct subdomain"
        );
        assert!(
            st.apply(&items, &ctx(), HistoryAction::ForgetSite(String::new()))
                .is_empty()
        );

        st.apply(
            &items,
            &ctx(),
            HistoryAction::FilterBySite("github.com".into()),
        );
        assert_eq!(st.filtered(&items, &ctx()), vec![2]);
        st.apply(&items, &ctx(), HistoryAction::ClearSiteFilter);
        assert_eq!(st.filtered(&items, &ctx()).len(), 6);
    }

    #[test]
    fn context_menu_items_map_to_effects() {
        let items = sample();
        let c = ctx();
        let target = items[2].url.clone();
        let run = |idx: usize| {
            let mut st = HistoryState::default();
            st.apply(
                &items,
                &c,
                HistoryAction::OpenMenu {
                    url: target.clone(),
                    x: 10,
                    y: 10,
                },
            );
            let fx = st.apply(&items, &c, HistoryAction::MenuActivate(idx));
            (st, fx)
        };
        assert_eq!(
            run(0).1,
            vec![HistoryEffect::Navigate {
                url: target.clone(),
                disposition: Disposition::BackgroundTab
            }]
        );
        assert_eq!(
            run(1).1,
            vec![HistoryEffect::Navigate {
                url: target.clone(),
                disposition: Disposition::Incognito
            }]
        );
        assert_eq!(run(2).1, vec![HistoryEffect::CopyUrl(target.clone())]);
        assert_eq!(
            run(3).1,
            vec![HistoryEffect::Bookmark {
                url: target.clone(),
                title: "GitHub".into()
            }]
        );
        let (st, fx) = run(4);
        assert!(fx.is_empty());
        assert_eq!(st.site_filter.as_deref(), Some("github.com"));
        assert!(matches!(
            &run(5).1[0],
            HistoryEffect::Delete {
                spec: DeleteSpec::Urls(_),
                ..
            }
        ));
        assert!(
            matches!(&run(6).1[0], HistoryEffect::Delete { spec: DeleteSpec::Host(h), .. } if h == "github.com")
        );
        assert!(run(0).0.menu.is_none(), "activating closes the menu");
        // Host-less pages cannot be filtered or forgotten.
        let mut st = HistoryState::default();
        st.apply(
            &items,
            &c,
            HistoryAction::OpenMenu {
                url: items[5].url.clone(),
                x: 0,
                y: 0,
            },
        );
        assert!(
            st.apply(&items, &c, HistoryAction::MenuActivate(6))
                .is_empty()
        );
    }

    #[test]
    fn keyboard_navigation_open_delete_and_space_toggle() {
        let items = sample();
        let c = ctx();
        let mut st = HistoryState::default();
        st.apply(&items, &c, HistoryAction::Key(HistoryKey::Down));
        assert_eq!(st.focus.as_deref(), Some(items[0].url.as_str()));
        st.apply(&items, &c, HistoryAction::Key(HistoryKey::Down));
        st.apply(&items, &c, HistoryAction::Key(HistoryKey::Down));
        assert_eq!(st.focus.as_deref(), Some(items[2].url.as_str()));
        st.apply(&items, &c, HistoryAction::Key(HistoryKey::Up));
        assert_eq!(st.focus.as_deref(), Some(items[1].url.as_str()));
        st.apply(&items, &c, HistoryAction::Key(HistoryKey::End));
        assert_eq!(st.focus.as_deref(), Some(items[5].url.as_str()));
        st.apply(&items, &c, HistoryAction::Key(HistoryKey::Home));
        assert_eq!(
            st.apply(&items, &c, HistoryAction::Key(HistoryKey::Enter)),
            vec![HistoryEffect::Navigate {
                url: items[0].url.clone(),
                disposition: Disposition::CurrentTab
            }]
        );
        st.apply(&items, &c, HistoryAction::Key(HistoryKey::Space));
        assert!(st.selected.contains(&items[0].url));
        st.apply(&items, &c, HistoryAction::Key(HistoryKey::Space));
        assert!(st.selected.is_empty());
        let fx = st.apply(&items, &c, HistoryAction::Key(HistoryKey::Delete));
        assert!(
            matches!(&fx[0], HistoryEffect::Delete { spec: DeleteSpec::Urls(u), .. } if *u == vec![items[0].url.clone()])
        );
        // Up from nothing focuses the last row; empty lists are safe.
        let mut empty = HistoryState::default();
        assert!(
            empty
                .apply(&[], &c, HistoryAction::Key(HistoryKey::Down))
                .is_empty()
        );
        assert!(empty.focus.is_none());
    }

    #[test]
    fn menu_and_dialog_capture_keyboard() {
        let items = sample();
        let c = ctx();
        let mut st = HistoryState::default();
        st.apply(
            &items,
            &c,
            HistoryAction::OpenMenu {
                url: items[0].url.clone(),
                x: 0,
                y: 0,
            },
        );
        for _ in 0..3 {
            st.apply(&items, &c, HistoryAction::Key(HistoryKey::Down));
        }
        let fx = st.apply(&items, &c, HistoryAction::Key(HistoryKey::Enter));
        assert_eq!(fx, vec![HistoryEffect::CopyUrl(items[0].url.clone())]);
        st.apply(&items, &c, HistoryAction::OpenClearDialog);
        st.apply(&items, &c, HistoryAction::Key(HistoryKey::Down));
        assert_eq!(st.dialog.unwrap().range, ClearRange::Last7Days);
    }

    #[test]
    fn recently_closed_filters_by_query_and_click_restores_stack_index() {
        let closed = vec![
            ClosedTabViewItem {
                title: "Docs".into(),
                url: "https://docs.rs/".into(),
                closed_at_secs: NOW - 5,
                stack_index: 2,
                favicon_rgba_16x16: None,
            },
            ClosedTabViewItem {
                title: "Mail".into(),
                url: "https://mail.example/".into(),
                closed_at_secs: NOW - 50,
                stack_index: 1,
                favicon_rgba_16x16: None,
            },
        ];
        let mut st = HistoryState::default();
        st.apply(&[], &ctx(), HistoryAction::SetQuery("mail".into()));
        assert_eq!(st.closed_visible(&closed), vec![1]);
        assert_eq!(
            st.apply(
                &[],
                &ctx(),
                HistoryAction::RestoreClosed(closed[1].stack_index)
            ),
            vec![HistoryEffect::RestoreClosedTab(1)]
        );
    }

    #[test]
    fn sync_with_items_prunes_stale_selection() {
        let items = sample();
        let mut st = HistoryState::default();
        st.apply(&items, &ctx(), HistoryAction::SelectAll);
        assert_eq!(st.selected.len(), 6);
        st.sync_with_items(&items[..2]);
        assert_eq!(st.selected.len(), 2);
    }

    #[test]
    fn row_geometry_is_prefix_summed_for_binary_search() {
        let items: Vec<HistoryViewItem> = (0..5_000)
            .map(|i| {
                item(
                    "T",
                    &format!("https://s{i}.example/"),
                    i64::from(i) * 3_600,
                    1,
                )
            })
            .collect();
        let rows = HistoryState::default().build_rows(&items, &ctx());
        assert_eq!(rows.matched, 5_000);
        assert!(rows.total_height > 5_000 * HISTORY_ROW_HEIGHT_PX);
        let mid = rows.total_height / 2;
        let g = rows.first_group_at(mid);
        assert!(rows.groups[g].top + rows.groups[g].height > mid);
        assert!(g == 0 || rows.groups[g - 1].top + rows.groups[g - 1].height <= mid);
    }
}
