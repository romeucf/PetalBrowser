//! Pure-Rust New Tab state, Speed Dial CRUD, URL normalization, Most Visited derivation,
//! customization preferences, and offline JSON persistence codecs.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::Arc;

use petal_core::{BookmarkRecord, extract_host_from_url, site_key_from_url};

use crate::model::FAVICON_RGBA_BYTES;
use crate::theme::RgbHex;

/// Maximum number of pinned Speed Dial tiles on the native New Tab grid.
pub const MAX_SPEED_DIAL_TILES: usize = 12;

/// Maximum number of suggested Most Visited tiles shown when enabled.
pub const MAX_MOST_VISITED_TILES: usize = 6;

/// Minimum allowed dark overlay scrim opacity percentage for custom local wallpapers.
pub const MIN_WALLPAPER_SCRIM_PCT: u8 = 20;

/// Default dark overlay scrim opacity percentage for custom local wallpapers.
pub const DEFAULT_WALLPAPER_SCRIM_PCT: u8 = 55;

/// Maximum allowed dark overlay scrim opacity percentage for custom local wallpapers.
pub const MAX_WALLPAPER_SCRIM_PCT: u8 = 85;

/// `SQLite` `metadata` key for persisted Speed Dial shortcuts.
pub const META_KEY_NTP_SHORTCUTS: &str = "ntp.shortcuts.v1";

/// `SQLite` `metadata` key for persisted New Tab customization preferences.
pub const META_KEY_NTP_PREFS: &str = "ntp.prefs.v1";

/// `SQLite` `metadata` key for persisted dismissed Most Visited hosts.
pub const META_KEY_NTP_DISMISSED_SITES: &str = "ntp.dismissed_sites.v1";

/// Persisted user Speed Dial shortcut on the native New Tab page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeedDialShortcut {
    /// Stable monotonic shortcut identifier.
    pub id: u64,
    /// Display title shown below the tile icon.
    pub title: String,
    /// Normalized destination URL.
    pub url: String,
}

/// Snapshot stored temporarily to support one-click Undo after removing a Speed Dial tile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedShortcutUndo {
    /// Original zero-based grid index where the tile lived.
    pub index: usize,
    /// Removed shortcut payload.
    pub shortcut: SpeedDialShortcut,
}

/// Suggested frequently visited site derived from local `SQLite` history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MostVisitedSite {
    /// Display title (falls back to clean host when untitled).
    pub title: String,
    /// Target URL.
    pub url: String,
    /// Normalized host/site key (used for dismissal & deduplication).
    pub host: String,
    /// Total visit count recorded in local history.
    pub visit_count: u32,
    /// Optional cached `16x16` `RGBA8` favicon.
    pub favicon_rgba_16x16: Option<Box<[u8; FAVICON_RGBA_BYTES]>>,
}

/// Subtle dark native ambient gradient presets (0 network, 0 GPU).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AmbientPreset {
    /// Obsidian + subtle periwinkle/indigo radial glow (echoes Password Manager `.backdrop`).
    #[default]
    MidnightIndigo,
    /// Obsidian + subtle dark botanical emerald glow.
    BotanicalEmerald,
    /// Obsidian + subtle twilight plum-rose glow.
    ObsidianRose,
    /// A steel-blue spotlight with a cool horizon.
    Glacier,
    /// Warm copper and burgundy across a diagonal sky.
    EmberDusk,
    /// A soft lilac and violet aurora.
    LavenderHaze,
    /// A deep ocean-blue and teal aurora.
    BlueHour,
}

impl AmbientPreset {
    /// Presets in the order shown in Home's theme gallery.
    pub const ALL: [Self; 7] = [
        Self::MidnightIndigo,
        Self::BotanicalEmerald,
        Self::ObsidianRose,
        Self::Glacier,
        Self::EmberDusk,
        Self::LavenderHaze,
        Self::BlueHour,
    ];

    /// Stable serialization slug.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::MidnightIndigo => "midnight-indigo",
            Self::BotanicalEmerald => "botanical-emerald",
            Self::ObsidianRose => "obsidian-rose",
            Self::Glacier => "glacier",
            Self::EmberDusk => "ember-dusk",
            Self::LavenderHaze => "lavender-haze",
            Self::BlueHour => "blue-hour",
        }
    }

    /// Parses a preset from its serialization slug.
    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|preset| preset.slug() == slug)
    }

    /// Display label shown in the Customize drawer.
    pub const fn label(self) -> &'static str {
        match self {
            Self::MidnightIndigo => "Midnight Indigo",
            Self::BotanicalEmerald => "Botanical Emerald",
            Self::ObsidianRose => "Obsidian Rose",
            Self::Glacier => "Glacier",
            Self::EmberDusk => "Ember Dusk",
            Self::LavenderHaze => "Lavender Haze",
            Self::BlueHour => "Blue Hour",
        }
    }

    /// `(glow_a, strength_a, glow_b, strength_b)` parameters for `PixelCanvas::fill_ambient_gradient`.
    pub const fn ambient_glows(self) -> Option<(RgbHex, f32, RgbHex, f32)> {
        match self {
            Self::MidnightIndigo => Some((0x6E_7B_F2, 0.16, 0x10_B9_81, 0.06)),
            Self::BotanicalEmerald => Some((0x10_B9_81, 0.15, 0x38_BD_F8, 0.06)),
            Self::ObsidianRose => Some((0xEC_48_99, 0.14, 0x8B_5C_F6, 0.08)),
            _ => None,
        }
    }

    /// Gradient settings for a preset in the expanded gallery.
    pub const fn gradient(self) -> Option<HomeGradient> {
        let (effect, colors, direction) = match self {
            Self::Glacier => (
                GradientEffect::Radial,
                [0x43_7A_9D, 0x1C_3E_58, 0x08_11_23],
                1,
            ),
            Self::EmberDusk => (
                GradientEffect::Linear,
                [0x77_37_2A, 0x3A_19_2C, 0x13_0B_1B],
                1,
            ),
            Self::LavenderHaze => (
                GradientEffect::Aurora,
                [0x4F_3C_8B, 0x64_39_70, 0x0014_1532],
                1,
            ),
            Self::BlueHour => (
                GradientEffect::Aurora,
                [0x0010_5964, 0x22_43_70, 0x0A_12_2D],
                3,
            ),
            _ => return None,
        };
        Some(HomeGradient {
            effect,
            colors,
            direction,
            middle: true,
            dim_pct: 12,
        })
    }

    /// Swatch preview accent color.
    pub const fn swatch_accent(self) -> RgbHex {
        match self {
            Self::MidnightIndigo => 0x6E_7B_F2,
            Self::BotanicalEmerald => 0x10_B9_81,
            Self::ObsidianRose => 0xEC_48_99,
            Self::Glacier => 0x76_BD_E6,
            Self::EmberDusk => 0xEA_83_54,
            Self::LavenderHaze => 0xAC_8B_EC,
            Self::BlueHour => 0x56_BE_CC,
        }
    }
}

/// CPU-rendered Home background effects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GradientEffect {
    /// A flat fill using the first color.
    Solid,
    /// A directional blend across the page.
    Linear,
    /// An elliptical blend from an offset focal point.
    Radial,
    /// A curved blend with a broad, flowing band of color.
    Aurora,
}

impl GradientEffect {
    /// Effects in display order.
    pub const ALL: [Self; 4] = [Self::Solid, Self::Linear, Self::Radial, Self::Aurora];

    /// Stable preference value.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Solid => "solid",
            Self::Linear => "linear",
            Self::Radial => "radial",
            Self::Aurora => "aurora",
        }
    }

    /// Name shown in Home background settings.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Solid => "Solid",
            Self::Linear => "Linear",
            Self::Radial => "Radial",
            Self::Aurora => "Aurora",
        }
    }
}

/// Editable Home theme, kept when the user switches to another background.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HomeGradient {
    /// Selected rendering effect.
    pub effect: GradientEffect,
    /// Start, middle and end colors as `0xRRGGBB`.
    pub colors: [RgbHex; 3],
    /// Direction in clockwise 45-degree steps, starting from the right.
    pub direction: u8,
    /// Include the middle color in the gradient ramp.
    pub middle: bool,
    /// Dark scrim opacity from 0 to 85 percent.
    pub dim_pct: u8,
}

impl Default for HomeGradient {
    fn default() -> Self {
        Self {
            effect: GradientEffect::Aurora,
            colors: [0x2B_34_6A, 0x4A_2D_62, 0x0B_16_2A],
            direction: 1,
            middle: true,
            dim_pct: 12,
        }
    }
}

/// Persisted background appearance mode for the native New Tab page.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum NewTabBackground {
    /// Solid Obsidian canvas (`#0C0C0F`).
    #[default]
    DefaultDark,
    /// Subtle CPU-rendered radial ambient gradient over `#0C0C0F`.
    Ambient(AmbientPreset),
    /// The user's saved custom theme.
    CustomGradient,
    /// User-chosen local image file decoded off the UI thread with dark scrim overlay.
    CustomImage {
        /// Local filesystem path selected via the native Windows file picker.
        path: String,
    },
}

/// Font, size and color for one Home clock line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockTextStyle {
    /// Windows font family.
    pub family: String,
    /// Local font file to load privately, or an empty string for a Windows font.
    pub font_path: String,
    /// Font size in logical pixels.
    pub size: u8,
    /// Text color as `0xRRGGBB`.
    pub color: u32,
}

impl ClockTextStyle {
    /// Smallest size accepted by the clock editor.
    pub const MIN_SIZE: u8 = 8;
    /// Largest size accepted by the clock editor.
    pub const MAX_SIZE: u8 = 72;

    /// Logical height of a text row including room for descenders.
    pub fn line_height(&self) -> u32 {
        let size = u32::from(self.size.clamp(Self::MIN_SIZE, Self::MAX_SIZE));
        size + size.div_ceil(4) + 3
    }
}

/// Persisted display settings for the Home clock, greeting and date.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct HomeClockPrefs {
    /// Clock text style.
    pub time: ClockTextStyle,
    /// Greeting text style.
    pub greeting: ClockTextStyle,
    /// Date text style.
    pub date: ClockTextStyle,
    /// Windows time zone key. An empty key follows the system time zone.
    pub time_zone: String,
    /// Use a 24-hour clock.
    pub hour_24: bool,
    /// Include seconds in the time.
    pub show_seconds: bool,
    /// Show the greeting below the time.
    pub show_greeting: bool,
    /// Greeting override. An empty value selects a greeting by time of day.
    pub greeting_text: String,
    /// Show the date below the other clock lines.
    pub show_date: bool,
    /// Date template. Text outside supported placeholders is displayed verbatim.
    pub date_text: String,
}

impl Default for HomeClockPrefs {
    fn default() -> Self {
        let style = |size, color| ClockTextStyle {
            family: "Segoe UI".into(),
            font_path: String::new(),
            size,
            color,
        };
        Self {
            time: style(24, crate::theme::colors::TEXT_PRIMARY),
            greeting: style(12, crate::theme::colors::TEXT_MUTED),
            date: style(12, crate::theme::colors::TEXT_MUTED),
            time_zone: String::new(),
            hour_24: false,
            show_seconds: false,
            show_greeting: true,
            greeting_text: String::new(),
            show_date: false,
            date_text: "{weekday}, {month} {day}".into(),
        }
    }
}

impl HomeClockPrefs {
    pub(crate) fn styles(&self) -> [&ClockTextStyle; 3] {
        [&self.time, &self.greeting, &self.date]
    }

    pub(crate) fn line_heights(&self) -> [u32; 3] {
        [
            self.time.line_height(),
            if self.show_greeting {
                self.greeting.line_height()
            } else {
                0
            },
            if self.show_date {
                self.date.line_height()
            } else {
                0
            },
        ]
    }
}

/// Persisted New Tab visibility and background appearance preferences.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTabPrefs {
    /// Show minimal local clock + greeting header above the Petal lockup.
    pub show_clock_greeting: bool,
    /// Home clock, greeting and date appearance.
    pub clock: Arc<HomeClockPrefs>,
    /// Show the centered Hero Search Bar.
    pub show_search_bar: bool,
    /// Show the Speed Dial pinned shortcuts grid.
    pub show_pinned_shortcuts: bool,
    /// Show optional Most Visited suggestions from local history.
    pub show_most_visited: bool,
    /// Show the compact Quick Access pill strip for Petal's native internal pages.
    pub show_quick_access: bool,
    /// Background appearance mode.
    pub background: NewTabBackground,
    /// Saved custom theme, including when another background is active.
    pub custom_gradient: HomeGradient,
    /// Dark overlay scrim opacity percentage (`20..=85`) applied over custom wallpapers.
    pub scrim_opacity_pct: u8,
}

impl Default for NewTabPrefs {
    fn default() -> Self {
        Self {
            show_clock_greeting: false,
            clock: Arc::default(),
            show_search_bar: true,
            show_pinned_shortcuts: true,
            show_most_visited: false,
            show_quick_access: true,
            background: NewTabBackground::DefaultDark,
            custom_gradient: HomeGradient::default(),
            scrim_opacity_pct: DEFAULT_WALLPAPER_SCRIM_PCT,
        }
    }
}

impl NewTabPrefs {
    /// Returns scrim opacity clamped safely to `20..=85`.
    pub const fn clamped_scrim_pct(&self) -> u8 {
        if self.scrim_opacity_pct < MIN_WALLPAPER_SCRIM_PCT {
            MIN_WALLPAPER_SCRIM_PCT
        } else if self.scrim_opacity_pct > MAX_WALLPAPER_SCRIM_PCT {
            MAX_WALLPAPER_SCRIM_PCT
        } else {
            self.scrim_opacity_pct
        }
    }
}

/// Cached decoded `BGRA8` wallpaper texture prepared off the UI thread for zero-lag painting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WallpaperTexture {
    /// Source file path this decoded texture corresponds to.
    pub path: String,
    /// Decoded pixel width.
    pub width: u32,
    /// Decoded pixel height.
    pub height: u32,
    /// Top-down 32bpp `BGRA8` pixel bytes (`width * height * 4`).
    pub bgra: Vec<u8>,
}

/// Minimal history input row used to compute deduplicated Most Visited suggestions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryVisitInput {
    /// Visited URL.
    pub url: String,
    /// Last recorded page title.
    pub title: String,
    /// Total recorded visits.
    pub visit_count: u32,
    /// Unix seconds of the most recent visit.
    pub visited_at_secs: i64,
}

/// Pure-Rust controller managing persisted Speed Dial shortcuts, undo rollback,
/// dismissed Most Visited hosts, and New Tab customization preferences.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewTabState {
    /// Ordered pinned Speed Dial shortcuts (capped at [`MAX_SPEED_DIAL_TILES`]).
    pub shortcuts: Vec<SpeedDialShortcut>,
    /// Next monotonic shortcut ID.
    pub next_id: u64,
    /// Persisted customization preferences.
    pub prefs: NewTabPrefs,
    /// Canonical lowercase host keys dismissed by the user from Most Visited.
    pub dismissed_hosts: BTreeSet<String>,
    /// Single-step undo buffer for the most recently removed shortcut.
    pub last_removed: Option<RemovedShortcutUndo>,
}

impl NewTabState {
    /// Builds a [`NewTabState`] from persisted `SQLite` metadata strings (or seeds from
    /// `bookmarks` on first launch when `shortcuts_json` is `None`).
    pub fn load_or_seed(
        shortcuts_json: Option<&str>,
        prefs_json: Option<&str>,
        dismissed_json: Option<&str>,
        bookmarks: &[BookmarkRecord],
    ) -> Self {
        let shortcuts = match shortcuts_json {
            Some(raw) => parse_shortcuts_json(raw).unwrap_or_default(),
            None => bookmarks
                .iter()
                .take(MAX_SPEED_DIAL_TILES)
                .enumerate()
                .map(|(i, bm)| SpeedDialShortcut {
                    id: u64::try_from(i + 1).unwrap_or(1),
                    title: default_title_for_shortcut(&bm.title, &bm.url),
                    url: bm.url.clone(),
                })
                .collect(),
        };
        let next_id = shortcuts
            .iter()
            .map(|s| s.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let prefs = prefs_json.and_then(parse_prefs_json).unwrap_or_default();
        let dismissed_hosts = dismissed_json
            .and_then(parse_string_array_json)
            .map(|list| {
                list.into_iter()
                    .map(|h| h.trim().to_ascii_lowercase())
                    .filter(|h| !h.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        Self {
            shortcuts,
            next_id,
            prefs,
            dismissed_hosts,
            last_removed: None,
        }
    }

    /// Adds a new shortcut after normalizing and validating `raw_url`.
    pub fn add_shortcut(&mut self, raw_title: &str, raw_url: &str) -> Result<usize, &'static str> {
        if self.shortcuts.len() >= MAX_SPEED_DIAL_TILES {
            return Err("Maximum of 12 shortcuts reached.");
        }
        let url = normalize_shortcut_url(raw_url)?;
        let title = default_title_for_shortcut(raw_title, &url);
        let id = self.next_id.max(1);
        self.next_id = id.saturating_add(1);
        self.shortcuts.push(SpeedDialShortcut { id, title, url });
        self.last_removed = None;
        Ok(self.shortcuts.len() - 1)
    }

    /// Edits the shortcut at `index` in place after normalizing and validating `raw_url`.
    pub fn edit_shortcut(
        &mut self,
        index: usize,
        raw_title: &str,
        raw_url: &str,
    ) -> Result<(), &'static str> {
        let Some(slot) = self.shortcuts.get_mut(index) else {
            return Err("Shortcut not found.");
        };
        let url = normalize_shortcut_url(raw_url)?;
        let title = default_title_for_shortcut(raw_title, &url);
        slot.title = title;
        slot.url = url;
        Ok(())
    }

    /// Reorders a shortcut from index `from` to index `to`, returning `true` if order changed.
    pub fn move_shortcut(&mut self, from: usize, to: usize) -> bool {
        if from >= self.shortcuts.len() || to >= self.shortcuts.len() || from == to {
            return false;
        }
        let item = self.shortcuts.remove(from);
        self.shortcuts.insert(to, item);
        true
    }

    /// Removes the shortcut at `index` and records it in [`Self::last_removed`] for Undo.
    pub fn remove_shortcut(&mut self, index: usize) -> Option<SpeedDialShortcut> {
        if index >= self.shortcuts.len() {
            return None;
        }
        let removed = self.shortcuts.remove(index);
        self.last_removed = Some(RemovedShortcutUndo {
            index,
            shortcut: removed.clone(),
        });
        Some(removed)
    }

    /// Restores the most recently removed shortcut back to its exact original index.
    pub fn undo_last_removal(&mut self) -> Option<usize> {
        let undo = self.last_removed.take()?;
        if self.shortcuts.len() >= MAX_SPEED_DIAL_TILES {
            return None;
        }
        let insert_at = undo.index.min(self.shortcuts.len());
        self.shortcuts.insert(insert_at, undo.shortcut);
        Some(insert_at)
    }

    /// Permanently pins a suggested Most Visited site into Speed Dial if under the cap and
    /// not already pinned.
    pub fn pin_suggested(&mut self, title: &str, url: &str) -> Result<usize, &'static str> {
        let normalized = normalize_shortcut_url(url)?;
        if let Some(existing) = self
            .shortcuts
            .iter()
            .position(|s| s.url.eq_ignore_ascii_case(&normalized))
        {
            return Ok(existing);
        }
        self.add_shortcut(title, &normalized)
    }

    /// Dismisses a Most Visited site by host/URL so it no longer appears in suggestions.
    pub fn dismiss_suggested(&mut self, host_or_url: &str) -> bool {
        let key = canonical_site_key(host_or_url);
        if key.is_empty() {
            return false;
        }
        self.dismissed_hosts.insert(key)
    }

    /// Updates preferences, clamping `scrim_opacity_pct` to `20..=85`.
    pub fn set_prefs(&mut self, mut next: NewTabPrefs) {
        next.scrim_opacity_pct = next.clamped_scrim_pct();
        self.prefs = next;
    }

    /// Serializes [`Self::shortcuts`] to compact offline JSON for `SQLite` `metadata`.
    pub fn shortcuts_json(&self) -> String {
        serialize_shortcuts_json(&self.shortcuts)
    }

    /// Serializes [`Self::prefs`] to compact offline JSON for `SQLite` `metadata`.
    pub fn prefs_json(&self) -> String {
        serialize_prefs_json(&self.prefs)
    }

    /// Serializes [`Self::dismissed_hosts`] to compact offline JSON for `SQLite` `metadata`.
    pub fn dismissed_hosts_json(&self) -> String {
        let list: Vec<&str> = self.dismissed_hosts.iter().map(String::as_str).collect();
        serialize_string_array_json(&list)
    }
}

/// Validates and normalizes a user-entered Speed Dial URL.
///
/// Prepends `https://` to bare domains (e.g., `github.com` → `https://github.com`),
/// preserves `http://`, `https://`, and safe `petal://` internal URLs, and rejects
/// empty strings, whitespace-containing inputs, `javascript:`, `data:`, and `chrome://`.
pub fn normalize_shortcut_url(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a website URL.");
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("URL cannot contain spaces.");
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("chrome://")
        || lower.starts_with("chrome-extension://")
    {
        return Err("Unsupported or unsafe URL scheme.");
    }
    if lower.starts_with("https://") || lower.starts_with("http://") {
        let host = extract_host_from_url(trimmed);
        if host.is_empty() {
            return Err("Enter a valid domain name.");
        }
        return Ok(trimmed.to_owned());
    }
    if let Some(rest) = lower.strip_prefix("petal://") {
        if matches!(
            rest,
            "home" | "history" | "downloads" | "bookmarks" | "import" | "passwords"
        ) {
            return Ok(lower);
        }
        return Err("Unknown internal Petal page.");
    }
    if trimmed.contains("://") {
        return Err("Only http://, https://, or petal:// URLs are supported.");
    }
    if !looks_like_domain_or_host(trimmed) {
        return Err("Enter a valid domain (for example, github.com).");
    }
    Ok(format!("https://{trimmed}"))
}

fn looks_like_domain_or_host(input: &str) -> bool {
    let authority = input.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() {
        return false;
    }
    if authority.parse::<std::net::SocketAddr>().is_ok()
        || authority.parse::<std::net::Ipv4Addr>().is_ok()
    {
        return true;
    }
    let host = match authority.rsplit_once(':') {
        Some((h, port)) if port.parse::<u16>().is_ok() => h,
        Some(_) => return false,
        None => authority,
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if host.starts_with('.') || host.ends_with('.') || !host.contains('.') {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.iter().any(|l| l.is_empty()) {
        return false;
    }
    let Some(tld) = labels.last() else {
        return false;
    };
    if tld.len() < 2 || !tld.chars().all(|ch| ch.is_ascii_alphanumeric()) {
        return false;
    }
    labels.iter().all(|label| {
        label
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
    })
}

/// Derives a clean display title when the user leaves the Name field blank.
pub fn default_title_for_shortcut(raw_title: &str, normalized_url: &str) -> String {
    let trimmed = raw_title.trim();
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    let host = extract_host_from_url(normalized_url);
    let clean = host.strip_prefix("www.").unwrap_or(&host);
    if clean.is_empty() {
        normalized_url.to_owned()
    } else {
        clean.to_owned()
    }
}

/// Canonical site key for deduplicating Most Visited and matching dismissed/pinned hosts.
pub fn canonical_site_key(host_or_url: &str) -> String {
    let trimmed = host_or_url.trim();
    if trimmed.contains("://") {
        site_key_from_url(trimmed)
    } else {
        let lower = trimmed.to_ascii_lowercase();
        let no_port = lower.split(':').next().unwrap_or(&lower);
        no_port.strip_prefix("www.").unwrap_or(no_port).to_owned()
    }
}

/// Computes up to `limit` suggested Most Visited sites from local history rows, deduplicated
/// by canonical host and excluding already-pinned shortcut hosts/URLs and dismissed hosts.
pub fn compute_most_visited(
    history_rows: &[HistoryVisitInput],
    pinned_shortcuts: &[SpeedDialShortcut],
    dismissed_hosts: &BTreeSet<String>,
    limit: usize,
) -> Vec<MostVisitedSite> {
    if limit == 0 || history_rows.is_empty() {
        return Vec::new();
    }
    let mut excluded_hosts: BTreeSet<String> = dismissed_hosts.clone();
    let mut excluded_urls: BTreeSet<String> = BTreeSet::new();
    for tile in pinned_shortcuts {
        excluded_urls.insert(tile.url.trim().to_ascii_lowercase());
        let host = canonical_site_key(&tile.url);
        if !host.is_empty() {
            excluded_hosts.insert(host);
        }
    }

    // Aggregate visits per canonical host while keeping the highest-visit/most-recent URL.
    let mut by_host: std::collections::BTreeMap<String, (u32, i64, String, String)> =
        std::collections::BTreeMap::new();
    for row in history_rows {
        let trimmed = row.url.trim();
        let lower = trimmed.to_ascii_lowercase();
        if (!lower.starts_with("https://") && !lower.starts_with("http://"))
            || excluded_urls.contains(&lower)
        {
            continue;
        }
        let host = canonical_site_key(trimmed);
        if host.is_empty() || excluded_hosts.contains(&host) {
            continue;
        }
        by_host
            .entry(host.clone())
            .and_modify(|agg| {
                agg.0 = agg.0.saturating_add(row.visit_count.max(1));
                if row.visited_at_secs > agg.1 {
                    agg.1 = row.visited_at_secs;
                    trimmed.clone_into(&mut agg.2);
                    if !row.title.trim().is_empty() {
                        row.title.trim().clone_into(&mut agg.3);
                    }
                }
            })
            .or_insert_with(|| {
                (
                    row.visit_count.max(1),
                    row.visited_at_secs,
                    trimmed.to_owned(),
                    row.title.trim().to_owned(),
                )
            });
    }

    let mut ranked: Vec<MostVisitedSite> = by_host
        .into_iter()
        .map(|(host, (visit_count, _ts, url, title))| {
            let label = if title.is_empty() {
                host.clone()
            } else {
                title
            };
            MostVisitedSite {
                title: label,
                url,
                host,
                visit_count,
                favicon_rgba_16x16: None,
            }
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.visit_count
            .cmp(&a.visit_count)
            .then_with(|| a.host.cmp(&b.host))
    });
    ranked.truncate(limit);
    ranked
}

// ============================================================================
// Offline Zero-Dependency JSON Serialization & Parsing
// ============================================================================

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Serializes Speed Dial shortcuts to compact JSON.
pub fn serialize_shortcuts_json(shortcuts: &[SpeedDialShortcut]) -> String {
    let mut out = String::with_capacity(64 + shortcuts.len() * 64);
    out.push('[');
    for (idx, item) in shortcuts.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"id\":{},\"title\":", item.id);
        push_json_str(&mut out, &item.title);
        out.push_str(",\"url\":");
        push_json_str(&mut out, &item.url);
        out.push('}');
    }
    out.push(']');
    out
}

/// Serializes [`NewTabPrefs`] to compact JSON.
pub fn serialize_prefs_json(prefs: &NewTabPrefs) -> String {
    let mut out = String::with_capacity(256);
    out.push('{');
    let _ = write!(
        out,
        "\"show_clock_greeting\":{},\"show_search_bar\":{},\"show_pinned_shortcuts\":{},\"show_most_visited\":{},\"show_quick_access\":{},\"scrim_opacity_pct\":{},",
        prefs.show_clock_greeting,
        prefs.show_search_bar,
        prefs.show_pinned_shortcuts,
        prefs.show_most_visited,
        prefs.show_quick_access,
        prefs.clamped_scrim_pct(),
    );
    match &prefs.background {
        NewTabBackground::DefaultDark => {
            out.push_str("\"bg_mode\":\"default\"");
        }
        NewTabBackground::Ambient(preset) => {
            out.push_str("\"bg_mode\":\"ambient\",\"bg_preset\":");
            push_json_str(&mut out, preset.slug());
        }
        NewTabBackground::CustomGradient => out.push_str("\"bg_mode\":\"gradient\""),
        NewTabBackground::CustomImage { path } => {
            out.push_str("\"bg_mode\":\"image\",\"bg_path\":");
            push_json_str(&mut out, path);
        }
    }
    if prefs.custom_gradient != HomeGradient::default() {
        let gradient = prefs.custom_gradient;
        out.push_str(",\"gradient\":{\"effect\":");
        push_json_str(&mut out, gradient.effect.slug());
        let _ = write!(
            out,
            ",\"start\":{},\"center\":{},\"end\":{},\"direction\":{},\"middle\":{},\"dim\":{}}}",
            gradient.colors[0],
            gradient.colors[1],
            gradient.colors[2],
            gradient.direction,
            gradient.middle,
            gradient.dim_pct,
        );
    }
    if *prefs.clock != HomeClockPrefs::default() {
        let clock = &prefs.clock;
        out.push_str(",\"clock\":{");
        for (key, style) in ["time", "greeting", "date"].into_iter().zip(clock.styles()) {
            let _ = write!(out, "\"{key}\":{{\"family\":");
            push_json_str(&mut out, &style.family);
            out.push_str(",\"font_path\":");
            push_json_str(&mut out, &style.font_path);
            let _ = write!(out, ",\"size\":{},\"color\":{}}},", style.size, style.color);
        }
        let _ = write!(
            out,
            "\"hour_24\":{},\"show_seconds\":{},\"show_greeting\":{},\"show_date\":{},\"time_zone\":",
            clock.hour_24, clock.show_seconds, clock.show_greeting, clock.show_date,
        );
        push_json_str(&mut out, &clock.time_zone);
        out.push_str(",\"greeting_text\":");
        push_json_str(&mut out, &clock.greeting_text);
        out.push_str(",\"date_text\":");
        push_json_str(&mut out, &clock.date_text);
        out.push('}');
    }
    out.push('}');
    out
}

/// Serializes a string slice list to a compact JSON array.
pub fn serialize_string_array_json(values: &[&str]) -> String {
    let mut out = String::with_capacity(32 + values.len() * 20);
    out.push('[');
    for (idx, val) in values.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_json_str(&mut out, val);
    }
    out.push(']');
    out
}

struct JsonCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    const fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn eat(&mut self, ch: u8) -> bool {
        if self.peek() == Some(ch) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        if !self.eat(b'"') {
            return None;
        }
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Some(out);
            }
            if b == b'\\' {
                let esc = *self.bytes.get(self.pos)?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let hex =
                            std::str::from_utf8(self.bytes.get(self.pos..self.pos + 4)?).ok()?;
                        self.pos += 4;
                        let code = u32::from_str_radix(hex, 16).ok()?;
                        if let Some(c) = char::from_u32(code) {
                            out.push(c);
                        }
                    }
                    _ => return None,
                }
            } else {
                // Decode UTF-8 sequence starting at `self.pos - 1`.
                let start = self.pos - 1;
                let rest = std::str::from_utf8(&self.bytes[start..]).ok()?;
                let ch = rest.chars().next()?;
                out.push(ch);
                self.pos = start + ch.len_utf8();
            }
        }
        None
    }

    fn parse_u64(&mut self) -> Option<u64> {
        self.skip_ws();
        let start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()?
            .parse()
            .ok()
    }

    fn parse_bool(&mut self) -> Option<bool> {
        self.skip_ws();
        if self.bytes[self.pos..].starts_with(b"true") {
            self.pos += 4;
            Some(true)
        } else if self.bytes[self.pos..].starts_with(b"false") {
            self.pos += 5;
            Some(false)
        } else {
            None
        }
    }

    fn skip_value(&mut self) -> Option<()> {
        match self.peek()? {
            b'"' => {
                self.parse_string()?;
                Some(())
            }
            b'{' => {
                self.pos += 1;
                if self.eat(b'}') {
                    return Some(());
                }
                loop {
                    self.parse_string()?;
                    if !self.eat(b':') {
                        return None;
                    }
                    self.skip_value()?;
                    if self.eat(b'}') {
                        return Some(());
                    }
                    if !self.eat(b',') {
                        return None;
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                if self.eat(b']') {
                    return Some(());
                }
                loop {
                    self.skip_value()?;
                    if self.eat(b']') {
                        return Some(());
                    }
                    if !self.eat(b',') {
                        return None;
                    }
                }
            }
            b't' | b'f' => {
                self.parse_bool()?;
                Some(())
            }
            b'n' if self.bytes[self.pos..].starts_with(b"null") => {
                self.pos += 4;
                Some(())
            }
            b'-' | b'0'..=b'9' => {
                while self.pos < self.bytes.len()
                    && matches!(
                        self.bytes[self.pos],
                        b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
                    )
                {
                    self.pos += 1;
                }
                Some(())
            }
            _ => None,
        }
    }
}

/// Parses a JSON array of [`SpeedDialShortcut`] entries (capped to [`MAX_SPEED_DIAL_TILES`]).
pub fn parse_shortcuts_json(raw: &str) -> Option<Vec<SpeedDialShortcut>> {
    let mut cur = JsonCursor::new(raw);
    if !cur.eat(b'[') {
        return None;
    }
    let mut out = Vec::new();
    if cur.eat(b']') {
        return Some(out);
    }
    loop {
        if !cur.eat(b'{') {
            return None;
        }
        let mut id = 0_u64;
        let mut title = String::new();
        let mut url = String::new();
        if !cur.eat(b'}') {
            loop {
                let key = cur.parse_string()?;
                if !cur.eat(b':') {
                    return None;
                }
                match key.as_str() {
                    "id" => id = cur.parse_u64()?,
                    "title" => title = cur.parse_string()?,
                    "url" => url = cur.parse_string()?,
                    _ => cur.skip_value()?,
                }
                if cur.eat(b'}') {
                    break;
                }
                if !cur.eat(b',') {
                    return None;
                }
            }
        }
        if !url.is_empty() && out.len() < MAX_SPEED_DIAL_TILES {
            let final_id = if id == 0 {
                u64::try_from(out.len() + 1).unwrap_or(1)
            } else {
                id
            };
            out.push(SpeedDialShortcut {
                id: final_id,
                title: default_title_for_shortcut(&title, &url),
                url,
            });
        }
        if cur.eat(b']') {
            return Some(out);
        }
        if !cur.eat(b',') {
            return None;
        }
    }
}

/// Parses a JSON object into [`NewTabPrefs`], applying defaults for any omitted fields.
pub fn parse_prefs_json(raw: &str) -> Option<NewTabPrefs> {
    let mut cur = JsonCursor::new(raw);
    if !cur.eat(b'{') {
        return None;
    }
    let mut prefs = NewTabPrefs::default();
    let mut bg_mode = String::from("default");
    let mut bg_preset = String::new();
    let mut bg_path = String::new();
    if !cur.eat(b'}') {
        loop {
            let key = cur.parse_string()?;
            if !cur.eat(b':') {
                return None;
            }
            match key.as_str() {
                "show_clock_greeting" => prefs.show_clock_greeting = cur.parse_bool()?,
                "clock" => parse_clock_prefs(&mut cur, Arc::make_mut(&mut prefs.clock))?,
                "gradient" => parse_home_gradient(&mut cur, &mut prefs.custom_gradient)?,
                "show_search_bar" => prefs.show_search_bar = cur.parse_bool()?,
                "show_pinned_shortcuts" => prefs.show_pinned_shortcuts = cur.parse_bool()?,
                "show_most_visited" => prefs.show_most_visited = cur.parse_bool()?,
                "show_quick_access" => prefs.show_quick_access = cur.parse_bool()?,
                "scrim_opacity_pct" => {
                    let val = cur.parse_u64()?;
                    prefs.scrim_opacity_pct =
                        u8::try_from(val.min(100)).unwrap_or(DEFAULT_WALLPAPER_SCRIM_PCT);
                }
                "bg_mode" => bg_mode = cur.parse_string()?,
                "bg_preset" => bg_preset = cur.parse_string()?,
                "bg_path" => bg_path = cur.parse_string()?,
                _ => cur.skip_value()?,
            }
            if cur.eat(b'}') {
                break;
            }
            if !cur.eat(b',') {
                return None;
            }
        }
    }
    prefs.scrim_opacity_pct = prefs.clamped_scrim_pct();
    prefs.background = match bg_mode.as_str() {
        "ambient" => NewTabBackground::Ambient(
            AmbientPreset::from_slug(&bg_preset).unwrap_or(AmbientPreset::MidnightIndigo),
        ),
        "image" if !bg_path.trim().is_empty() => NewTabBackground::CustomImage { path: bg_path },
        "gradient" => NewTabBackground::CustomGradient,
        _ => NewTabBackground::DefaultDark,
    };
    Some(prefs)
}

fn parse_home_gradient(cur: &mut JsonCursor<'_>, gradient: &mut HomeGradient) -> Option<()> {
    parse_object_fields(cur, |cur, key| {
        match key {
            "effect" => {
                let slug = cur.parse_string()?;
                if let Some(effect) = GradientEffect::ALL
                    .into_iter()
                    .find(|effect| effect.slug() == slug)
                {
                    gradient.effect = effect;
                }
            }
            "start" => gradient.colors[0] = u32::try_from(cur.parse_u64()?.min(0xFF_FF_FF)).ok()?,
            "center" => {
                gradient.colors[1] = u32::try_from(cur.parse_u64()?.min(0xFF_FF_FF)).ok()?;
            }
            "end" => gradient.colors[2] = u32::try_from(cur.parse_u64()?.min(0xFF_FF_FF)).ok()?,
            "direction" => gradient.direction = u8::try_from(cur.parse_u64()?.min(7)).ok()?,
            "middle" => gradient.middle = cur.parse_bool()?,
            "dim" => gradient.dim_pct = u8::try_from(cur.parse_u64()?.min(85)).ok()?,
            _ => cur.skip_value()?,
        }
        Some(())
    })
}

fn parse_clock_prefs(cur: &mut JsonCursor<'_>, clock: &mut HomeClockPrefs) -> Option<()> {
    parse_object_fields(cur, |cur, key| {
        match key {
            "time" => parse_clock_style(cur, &mut clock.time)?,
            "greeting" => parse_clock_style(cur, &mut clock.greeting)?,
            "date" => parse_clock_style(cur, &mut clock.date)?,
            "time_zone" => clock.time_zone = cur.parse_string()?,
            "greeting_text" => clock.greeting_text = cur.parse_string()?,
            "date_text" => clock.date_text = cur.parse_string()?,
            "hour_24" => clock.hour_24 = cur.parse_bool()?,
            "show_seconds" => clock.show_seconds = cur.parse_bool()?,
            "show_greeting" => clock.show_greeting = cur.parse_bool()?,
            "show_date" => clock.show_date = cur.parse_bool()?,
            _ => cur.skip_value()?,
        }
        Some(())
    })
}

fn parse_clock_style(cur: &mut JsonCursor<'_>, style: &mut ClockTextStyle) -> Option<()> {
    parse_object_fields(cur, |cur, key| {
        match key {
            "family" => style.family = cur.parse_string()?,
            "font_path" => style.font_path = cur.parse_string()?,
            "size" => {
                let size = cur.parse_u64()?;
                style.size = u8::try_from(size)
                    .unwrap_or(ClockTextStyle::MAX_SIZE)
                    .clamp(ClockTextStyle::MIN_SIZE, ClockTextStyle::MAX_SIZE);
            }
            "color" => style.color = u32::try_from(cur.parse_u64()?.min(0xFF_FF_FF)).ok()?,
            _ => cur.skip_value()?,
        }
        Some(())
    })
}

fn parse_object_fields(
    cur: &mut JsonCursor<'_>,
    mut read_field: impl FnMut(&mut JsonCursor<'_>, &str) -> Option<()>,
) -> Option<()> {
    if !cur.eat(b'{') {
        return None;
    }
    if !cur.eat(b'}') {
        loop {
            let key = cur.parse_string()?;
            if !cur.eat(b':') {
                return None;
            }
            read_field(cur, &key)?;
            if cur.eat(b'}') {
                break;
            }
            if !cur.eat(b',') {
                return None;
            }
        }
    }
    Some(())
}

/// Parses a JSON array of strings.
pub fn parse_string_array_json(raw: &str) -> Option<Vec<String>> {
    let mut cur = JsonCursor::new(raw);
    if !cur.eat(b'[') {
        return None;
    }
    let mut out = Vec::new();
    if cur.eat(b']') {
        return Some(out);
    }
    loop {
        out.push(cur.parse_string()?);
        if cur.eat(b']') {
            return Some(out);
        }
        if !cur.eat(b',') {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_valid_urls_and_rejects_invalid_or_unsafe_schemes() {
        assert_eq!(
            normalize_shortcut_url("github.com/rust-lang").as_deref(),
            Ok("https://github.com/rust-lang")
        );
        assert_eq!(
            normalize_shortcut_url("  https://docs.rs/tokio  ").as_deref(),
            Ok("https://docs.rs/tokio")
        );
        assert_eq!(
            normalize_shortcut_url("http://localhost:8080/app").as_deref(),
            Ok("http://localhost:8080/app")
        );
        assert_eq!(
            normalize_shortcut_url("petal://history").as_deref(),
            Ok("petal://history")
        );

        assert!(normalize_shortcut_url("").is_err());
        assert!(normalize_shortcut_url("   ").is_err());
        assert!(normalize_shortcut_url("not a url").is_err());
        assert!(normalize_shortcut_url("justword").is_err());
        assert!(normalize_shortcut_url("javascript:alert(1)").is_err());
        assert!(normalize_shortcut_url("chrome://settings").is_err());
        assert!(normalize_shortcut_url("data:text/html,hi").is_err());
        assert!(normalize_shortcut_url("petal://nonexistent").is_err());
    }

    #[test]
    fn speed_dial_crud_cap_reorder_and_undo_rollback() {
        let mut state = NewTabState::default();
        assert_eq!(state.add_shortcut("GitHub", "github.com"), Ok(0));
        assert_eq!(state.add_shortcut("", "https://www.rust-lang.org"), Ok(1));
        assert_eq!(state.shortcuts[1].title, "rust-lang.org");

        // Edit in place.
        assert_eq!(
            state.edit_shortcut(1, "Rust & Cargo", "doc.rust-lang.org/cargo"),
            Ok(())
        );
        assert_eq!(state.shortcuts[1].title, "Rust & Cargo");
        assert_eq!(state.shortcuts[1].url, "https://doc.rust-lang.org/cargo");

        // Reorder.
        assert!(state.move_shortcut(1, 0));
        assert_eq!(state.shortcuts[0].title, "Rust & Cargo");
        assert!(!state.move_shortcut(0, 0));
        assert!(!state.move_shortcut(0, 5));

        // Remove + Undo restores exact index.
        let removed = state.remove_shortcut(0).expect("removed tile");
        assert_eq!(removed.title, "Rust & Cargo");
        assert_eq!(state.shortcuts.len(), 1);
        assert_eq!(state.undo_last_removal(), Some(0));
        assert_eq!(state.shortcuts.len(), 2);
        assert_eq!(state.shortcuts[0].title, "Rust & Cargo");
        assert_eq!(state.undo_last_removal(), None);

        // Enforce 12-tile cap.
        for i in 2..MAX_SPEED_DIAL_TILES {
            assert!(
                state
                    .add_shortcut(&format!("Site {i}"), &format!("site{i}.example"))
                    .is_ok()
            );
        }
        assert_eq!(state.shortcuts.len(), MAX_SPEED_DIAL_TILES);
        assert!(state.add_shortcut("Overflow", "overflow.example").is_err());
    }

    #[test]
    fn computes_most_visited_excluding_pinned_and_dismissed_hosts() {
        let mut state = NewTabState::default();
        let _ = state.add_shortcut("GitHub", "https://github.com");
        assert!(state.dismiss_suggested("https://news.ycombinator.com/"));

        let history = vec![
            HistoryVisitInput {
                url: "https://github.com/rust-lang/rust".to_owned(),
                title: "Rust repo".to_owned(),
                visit_count: 50,
                visited_at_secs: 200,
            },
            HistoryVisitInput {
                url: "https://news.ycombinator.com/".to_owned(),
                title: "Hacker News".to_owned(),
                visit_count: 40,
                visited_at_secs: 190,
            },
            HistoryVisitInput {
                url: "https://www.crates.io/crates/serde".to_owned(),
                title: "serde".to_owned(),
                visit_count: 10,
                visited_at_secs: 150,
            },
            HistoryVisitInput {
                url: "https://crates.io/".to_owned(),
                title: "crates.io".to_owned(),
                visit_count: 8,
                visited_at_secs: 180,
            },
            HistoryVisitInput {
                url: "https://docs.rs/".to_owned(),
                title: "Docs.rs".to_owned(),
                visit_count: 12,
                visited_at_secs: 170,
            },
        ];

        let mv = compute_most_visited(&history, &state.shortcuts, &state.dismissed_hosts, 6);
        assert_eq!(mv.len(), 2);
        assert_eq!(mv[0].host, "crates.io");
        assert_eq!(mv[0].visit_count, 18);
        assert_eq!(mv[0].title, "crates.io");
        assert_eq!(mv[1].host, "docs.rs");

        // Pinning promotes Docs.rs into Speed Dial.
        assert!(state.pin_suggested(&mv[1].title, &mv[1].url).is_ok());
        let mv_after = compute_most_visited(&history, &state.shortcuts, &state.dismissed_hosts, 6);
        assert_eq!(mv_after.len(), 1);
        assert_eq!(mv_after[0].host, "crates.io");
    }

    #[test]
    fn theme_presets_and_custom_gradient_round_trip() {
        let mut prefs = NewTabPrefs {
            background: NewTabBackground::CustomGradient,
            custom_gradient: HomeGradient {
                effect: GradientEffect::Radial,
                colors: [0x23_A7_99, 0x42_17_21, 0xE2_BE_1D],
                direction: 7,
                middle: false,
                dim_pct: 42,
            },
            ..NewTabPrefs::default()
        };
        assert_eq!(
            parse_prefs_json(&serialize_prefs_json(&prefs)),
            Some(prefs.clone())
        );
        for preset in AmbientPreset::ALL {
            prefs.background = NewTabBackground::Ambient(preset);
            assert_eq!(
                parse_prefs_json(&serialize_prefs_json(&prefs)),
                Some(prefs.clone())
            );
        }
    }

    #[test]
    fn json_round_trip_preserves_state_and_handles_empty_or_corrupt_metadata() {
        let mut state = NewTabState::default();
        let _ = state.add_shortcut("Barnes & Noble \"Books\"", "https://bn.com/?a=1&b=2");
        state.dismiss_suggested("ads.example.com");
        state.set_prefs(NewTabPrefs {
            show_clock_greeting: true,
            clock: Arc::new(HomeClockPrefs {
                time: ClockTextStyle {
                    family: "Imported Sans".into(),
                    font_path: r"C:\Fonts\日本語.otf".into(),
                    size: 38,
                    color: 0xED_D9_FF,
                },
                show_date: true,
                date_text: "\"Today\" · {year}".into(),
                time_zone: "Tokyo Standard Time".into(),
                ..HomeClockPrefs::default()
            }),
            show_search_bar: false,
            show_pinned_shortcuts: true,
            show_most_visited: true,
            show_quick_access: false,
            background: NewTabBackground::CustomImage {
                path: r"C:\Users\Leaf\Pictures\wall.png".to_owned(),
            },
            custom_gradient: HomeGradient {
                effect: GradientEffect::Linear,
                colors: [0x4C_11_99, 0x33_42_83, 0x04_3B_12],
                direction: 5,
                middle: false,
                dim_pct: 27,
            },
            scrim_opacity_pct: 95,
        });
        assert_eq!(state.prefs.scrim_opacity_pct, MAX_WALLPAPER_SCRIM_PCT);

        let s_json = state.shortcuts_json();
        let p_json = state.prefs_json();
        let d_json = state.dismissed_hosts_json();

        let restored = NewTabState::load_or_seed(Some(&s_json), Some(&p_json), Some(&d_json), &[]);
        assert_eq!(restored.shortcuts, state.shortcuts);
        assert_eq!(restored.prefs, state.prefs);
        assert_eq!(restored.dismissed_hosts, state.dismissed_hosts);

        // Explicit empty shortcuts array must NOT re-seed from bookmarks.
        let bms = vec![BookmarkRecord {
            id: 1,
            title: "Rust".to_owned(),
            url: "https://rust-lang.org".to_owned(),
            folder: String::new(),
            created_at_secs: 0,
        }];
        let empty = NewTabState::load_or_seed(Some("[]"), None, None, &bms);
        assert!(empty.shortcuts.is_empty());

        // First-run None seeds from bookmarks.
        let seeded = NewTabState::load_or_seed(None, None, None, &bms);
        assert_eq!(seeded.shortcuts.len(), 1);
        assert_eq!(seeded.shortcuts[0].url, "https://rust-lang.org");

        // Corrupt JSON degrades safely to defaults without panicking.
        let corrupt = NewTabState::load_or_seed(Some("{broken"), Some("nope"), Some("bad"), &[]);
        assert!(corrupt.shortcuts.is_empty());
        assert_eq!(corrupt.prefs, NewTabPrefs::default());
    }
}
