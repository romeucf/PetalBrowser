//! Pure-Rust responsive layout, hit-testing, and keyboard focus graph for Petal's
//! native zero-renderer New Tab / Home page (`0` Blink renderers).

#![forbid(unsafe_code)]

use crate::ntp_state::{
    AmbientPreset, MAX_SPEED_DIAL_TILES, MAX_WALLPAPER_SCRIM_PCT, MIN_WALLPAPER_SCRIM_PCT,
    NewTabBackground, NewTabPrefs,
};
use crate::theme::RectPx;

/// Maximum logical width of the centered New Tab composition container.
pub const HOME_MAX_CONTENT_WIDTH_PX: u32 = 820;
/// Minimum logical width of the centered New Tab composition container.
pub const HOME_MIN_CONTENT_WIDTH_PX: u32 = 280;
/// Maximum logical width of the centered Hero Search Bar pill.
pub const HOME_SEARCH_MAX_WIDTH_PX: u32 = 620;
/// Logical height of the Hero Search Bar pill.
pub const HOME_SEARCH_HEIGHT_PX: u32 = 46;
/// Logical width of the transparent Petal brand lockup.
pub const HOME_LOGO_WIDTH_PX: u32 = 210;
/// Logical height of the transparent Petal brand lockup.
pub const HOME_LOGO_HEIGHT_PX: u32 = 98;
/// Logical height of the Add/Edit Shortcut modal card.
pub const MODAL_HEIGHT_PX: u32 = 292;
/// Logical width of the Add/Edit Shortcut modal card.
pub const MODAL_WIDTH_PX: u32 = 420;
/// Logical width of the right-anchored Customize side drawer.
pub const DRAWER_WIDTH_PX: u32 = 340;

const TILE_HEIGHT_PX: u32 = 104;
const TILE_GAP_PX: u32 = 14;
const MV_HEIGHT_PX: u32 = 82;
const MV_GAP_PX: u32 = 10;
const QUICK_PILL_H_PX: u32 = 32;
const QUICK_PILL_GAP_PX: u32 = 8;
const CUSTOMIZE_BTN_W_PX: u32 = 114;
const CUSTOMIZE_BTN_H_PX: u32 = 34;

/// Native internal destinations exposed in the New Tab Quick Access pill strip.
///
/// Strictly limited to real, working Petal internal pages (`NavigationTarget`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickAccessKind {
    /// `petal://history` (`Ctrl+H`).
    History,
    /// `petal://downloads` (`Ctrl+J`).
    Downloads,
    /// `petal://import` (Password Manager).
    Passwords,
    /// `petal://bookmarks` (`Ctrl+Shift+O`).
    Bookmarks,
}

impl QuickAccessKind {
    /// Ordered list of all working Quick Access destinations.
    pub const ALL: [Self; 4] = [
        Self::History,
        Self::Downloads,
        Self::Passwords,
        Self::Bookmarks,
    ];

    /// Short pill label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::History => "History",
            Self::Downloads => "Downloads",
            Self::Passwords => "Passwords",
            Self::Bookmarks => "Bookmarks",
        }
    }

    const fn pill_width_px(self) -> u32 {
        match self {
            Self::History => 94,
            Self::Downloads | Self::Bookmarks => 112,
            Self::Passwords => 110,
        }
    }
}

/// Overlay currently open above the New Tab canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HomeOverlayKind {
    /// Normal New Tab surface.
    #[default]
    None,
    /// Add or Edit Speed Dial shortcut modal.
    ShortcutModal,
    /// Right-anchored Customize New Tab side drawer.
    CustomizeDrawer,
}

/// Interactive hit target on the native New Tab surface or its active overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomePageHit {
    /// Hero search bar pill container.
    SearchBox,
    /// Trailing search submit button inside the hero search bar.
    SubmitSearch,
    /// Clear (`×`) button beside the submit button.
    ClearSearch,
    /// Primary clickable area of a Speed Dial shortcut mini-card.
    PinnedTile(usize),
    /// Hover `⋯` action menu button on a Speed Dial mini-card.
    PinnedTileMenu(usize),
    /// Trailing `+ Add shortcut` mini-card.
    AddShortcutTile,
    /// Primary clickable area of a Most Visited suggestion mini-card.
    MostVisitedTile(usize),
    /// One-click Pin micro-button on a Most Visited card.
    PinMostVisited(usize),
    /// One-click Dismiss (`×`) micro-button on a Most Visited card.
    DismissMostVisited(usize),
    /// Compact Quick Access pill button linking to an existing native internal page.
    QuickAccess(QuickAccessKind),
    /// Bottom-right `Customize` button.
    CustomizeButton,
    /// `Undo` action pill inside the bottom toast.
    ToastUndo,
    /// Dismiss `×` inside the bottom toast.
    ToastDismiss,
    /// Dimmed scrim outside the Add/Edit Shortcut modal.
    ModalBackdrop,
    /// Inert area inside the Add/Edit Shortcut modal card (absorbs clicks without closing).
    ModalBody,
    /// Close `×` button in the Add/Edit Shortcut modal header.
    ModalClose,
    /// Name input container inside the Add/Edit Shortcut modal.
    ModalNameField,
    /// URL input container inside the Add/Edit Shortcut modal.
    ModalUrlField,
    /// Secondary Cancel button inside the Add/Edit Shortcut modal.
    ModalCancel,
    /// Primary Save / Add button inside the Add/Edit Shortcut modal.
    ModalSave,
    /// Dimmed scrim outside the Customize drawer.
    DrawerBackdrop,
    /// Inert area inside the Customize drawer panel (absorbs clicks without closing).
    DrawerBody,
    /// Close `×` button inside the Customize drawer header.
    DrawerClose,
    /// Sticky footer button resetting all New Tab customizations to defaults.
    DrawerReset,
    /// Visibility toggle: Clock & Greeting.
    ToggleClockGreeting,
    /// Open the Home clock and date settings.
    EditClock,
    /// Visibility toggle: Search Bar.
    ToggleSearchBar,
    /// Visibility toggle: Pinned Shortcuts.
    TogglePinnedShortcuts,
    /// Visibility toggle: Most Visited.
    ToggleMostVisited,
    /// Visibility toggle: Quick Access Links.
    ToggleQuickAccess,
    /// Background choice: Default Dark.
    BgDefaultDark,
    /// Background choice: Ambient Gradient preset.
    BgAmbient(AmbientPreset),
    /// Open the theme gallery and custom Home background editor.
    EditBackground,
    /// Background choice: Pick custom local image via Windows file dialog.
    BgCustomImagePick,
    /// Clear custom image back to Default Dark.
    BgCustomImageClear,
    /// Overlay scrim slider hit mapped to percentage `20..=85`.
    ScrimSlider(u8),
}

/// Focusable element for keyboard traversal (`Tab`, `Shift+Tab`, arrow keys).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeFocusTarget {
    /// Hero Search Bar input.
    SearchBox,
    /// Pinned Speed Dial tile at index.
    PinnedTile(usize),
    /// Trailing `+ Add shortcut` tile.
    AddShortcutTile,
    /// Most Visited tile at index.
    MostVisitedTile(usize),
    /// Quick Access internal page pill.
    QuickAccess(QuickAccessKind),
    /// Bottom-right `Customize` button.
    CustomizeButton,
}

/// Keyboard navigation direction on the New Tab surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeNavKey {
    /// Forward `Tab`.
    TabNext,
    /// Backward `Shift+Tab`.
    TabPrev,
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
}

/// Computed logical geometry for a single Speed Dial shortcut mini-card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HomeTileSlot {
    /// Index into pinned shortcuts slice.
    pub tile_index: usize,
    /// Card bounding box in document-space logical coordinates.
    pub card_rect: RectPx,
    /// `40x40` centered favicon / domain-initial well.
    pub icon_well_rect: RectPx,
    /// Single-line centered title slot (`28px` height for zero descender clipping).
    pub title_rect: RectPx,
    /// Top-right `24x24` `⋯` context-menu trigger button.
    pub menu_btn_rect: RectPx,
}

/// Computed logical geometry for a single Most Visited suggestion mini-card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MostVisitedSlot {
    /// Index into `most_visited` slice.
    pub site_index: usize,
    /// Card bounding box.
    pub card_rect: RectPx,
    /// `32x32` centered favicon / monogram well.
    pub icon_well_rect: RectPx,
    /// Centered title slot.
    pub title_rect: RectPx,
    /// Top-left `22x22` one-click Pin button.
    pub pin_btn_rect: RectPx,
    /// Top-right `22x22` one-click Dismiss (`×`) button.
    pub dismiss_btn_rect: RectPx,
}

/// Computed logical geometry for a Quick Access pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuickAccessSlot {
    /// Internal destination kind.
    pub kind: QuickAccessKind,
    /// Pill bounding box.
    pub rect: RectPx,
}

/// Viewport-fixed geometry for the centered Add/Edit Shortcut modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutModalLayout {
    /// Outer modal card rectangle.
    pub card_rect: RectPx,
    /// Top-right close `×` button.
    pub close_btn: RectPx,
    /// Name input outer rounded border rectangle.
    pub name_field_rect: RectPx,
    /// Inner bounds for the native Win32 Name `EDIT` control.
    pub name_edit_rect: RectPx,
    /// URL input outer rounded border rectangle.
    pub url_field_rect: RectPx,
    /// Inner bounds for the native Win32 URL `EDIT` control.
    pub url_edit_rect: RectPx,
    /// Inline validation error banner rectangle (between URL field and footer buttons).
    pub error_rect: RectPx,
    /// Secondary Cancel button.
    pub cancel_btn: RectPx,
    /// Primary Save / Add button.
    pub save_btn: RectPx,
}

/// Viewport-fixed geometry for the right-anchored Customize New Tab side drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CustomizeDrawerLayout {
    /// Outer drawer panel rectangle.
    pub panel_rect: RectPx,
    /// Top-right close `×` button.
    pub close_btn: RectPx,
    /// Horizontal hairline Y coordinate below the sticky header.
    pub header_divider_y: u32,
    /// Scrollable body viewport rectangle between header and footer dividers.
    pub body_clip_rect: RectPx,
    /// Total logical height of the scrollable body content.
    pub body_content_height: u32,
    /// Section heading Y for Visible Sections (document-space inside drawer body).
    pub section_visible_y: u32,
    /// Visibility toggle rows: `(HomePageHit, row_rect, switch_rect)`.
    pub toggles: [(HomePageHit, RectPx, RectPx); 5],
    /// Clock settings button beside the visibility switch.
    pub clock_settings_btn: RectPx,
    /// Horizontal divider Y between Visible Sections and Background.
    pub section_divider_y: u32,
    /// Section heading Y for Background Appearance.
    pub bg_heading_y: u32,
    /// Theme gallery button on the background heading row.
    pub bg_editor_btn: RectPx,
    /// Default Dark swatch card.
    pub bg_default_rect: RectPx,
    /// Ambient gradient swatch cards.
    pub bg_ambient_rects: [(AmbientPreset, RectPx); 3],
    /// Active expanded gallery theme or custom gradient summary card (`EditBackground`).
    pub bg_active_theme_rect: Option<RectPx>,
    /// Custom Local Image action card / picker button.
    pub bg_image_pick_rect: RectPx,
    /// Optional `"Clear"` button when a custom image is active.
    pub bg_image_clear_rect: Option<RectPx>,
    /// Optional Overlay Scrim slider track rectangle when a custom image is active.
    pub scrim_track_rect: Option<RectPx>,
    /// Scrim slider label Y coordinate.
    pub scrim_label_y: u32,
    /// Horizontal hairline Y coordinate above the sticky footer.
    pub footer_divider_y: u32,
    /// Sticky footer `"Reset to defaults"` button.
    pub reset_btn: RectPx,
}

impl CustomizeDrawerLayout {
    /// Maximum vertical scroll distance for the drawer body.
    pub const fn max_scroll(&self) -> u32 {
        self.body_content_height
            .saturating_sub(self.body_clip_rect.height())
    }

    /// Computes the thin scrollbar thumb rectangle inside `body_clip_rect` when overflowing.
    pub fn scrollbar_thumb(&self, drawer_scroll_y: u32) -> Option<RectPx> {
        let view_h = self.body_clip_rect.height();
        let max_scroll = self.max_scroll();
        if max_scroll == 0 || view_h < 28 {
            return None;
        }
        let track_top = self.body_clip_rect.y1.saturating_add(6);
        let track_bottom = self.body_clip_rect.y2.saturating_sub(6);
        let track_h = track_bottom.saturating_sub(track_top);
        if track_h < 20 {
            return None;
        }
        let thumb_h = (track_h.saturating_mul(view_h) / self.body_content_height)
            .clamp(24, track_h.saturating_sub(1));
        let travel = track_h.saturating_sub(thumb_h);
        let clamped_scroll = drawer_scroll_y.min(max_scroll);
        let top = track_top.saturating_add(travel.saturating_mul(clamped_scroll) / max_scroll);
        let right = self.body_clip_rect.x2.saturating_sub(4);
        Some(RectPx::new(
            right.saturating_sub(4),
            top,
            right,
            top.saturating_add(thumb_h),
        ))
    }
}

/// Complete deterministic logical layout for the native New Tab / Home page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomePageLayout {
    /// Viewport logical width.
    pub viewport_w: u32,
    /// Viewport logical height below chrome strip.
    pub viewport_h: u32,
    /// Centered content container left coordinate.
    pub left: u32,
    /// Centered content container right coordinate.
    pub right: u32,
    /// Centered content container width (`280..=820`).
    pub content_w: u32,
    /// Optional minimal Clock & Greeting header rectangle above the brand lockup.
    pub clock_rect: Option<RectPx>,
    /// Centered transparent Petal brand lockup rectangle.
    pub logo_rect: RectPx,
    /// Optional Hero Search Bar outer pill rectangle (present when `prefs.show_search_bar`).
    pub search_rect: Option<RectPx>,
    /// Trailing magnifying glass button inside `search_rect`.
    pub search_submit_btn: Option<RectPx>,
    /// Inner bounds for the native Win32 Hero Search `EDIT` control (document space).
    pub search_edit_rect: Option<RectPx>,
    /// Clear (`×`) button immediately left of the submit button when the query is non-empty.
    pub search_clear_btn: Option<RectPx>,
    /// Number of Speed Dial grid columns used for 2D keyboard navigation.
    pub tile_cols: usize,
    /// Positioned Speed Dial shortcut mini-cards.
    pub pinned_tiles: Vec<HomeTileSlot>,
    /// Trailing `+ Add shortcut` mini-card (present when shortcuts shown and count `< 12`).
    pub add_tile_rect: Option<RectPx>,
    /// Optional `"Most visited"` section label Y coordinate.
    pub most_visited_heading_y: Option<u32>,
    /// Positioned Most Visited suggestion cards.
    pub most_visited: Vec<MostVisitedSlot>,
    /// Positioned Quick Access internal page pills.
    pub quick_access: Vec<QuickAccessSlot>,
    /// Viewport-fixed bottom-right `Customize` button.
    pub customize_btn: RectPx,
    /// Optional viewport-fixed bottom-center toast banner (`Shortcut removed — Undo` / `URL copied`).
    pub toast_rect: Option<RectPx>,
    /// Optional `Undo` button inside `toast_rect`.
    pub toast_undo_btn: Option<RectPx>,
    /// Optional close `×` button inside `toast_rect`.
    pub toast_dismiss_btn: Option<RectPx>,
    /// Centered Add/Edit Shortcut modal geometry (viewport-fixed).
    pub modal: ShortcutModalLayout,
    /// Right-anchored Customize side drawer geometry (viewport-fixed).
    pub drawer: CustomizeDrawerLayout,
    /// Total logical document height for overflow scrolling on compact windows.
    pub total_content_height: u32,
}

impl HomePageLayout {
    /// Computes deterministic logical coordinates for the New Tab surface.
    ///
    /// The Win32 renderer, hit testing, and child editors share client coordinates.
    /// The body DIB subtracts the chrome strip height from these positions.
    #[allow(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        clippy::similar_names
    )]
    pub fn compute(
        chrome_width: u32,
        chrome_top: u32,
        viewport_h: u32,
        pinned_count: usize,
        most_visited_count: usize,
        has_search_query: bool,
        has_toast: bool,
        has_toast_undo: bool,
        prefs: &NewTabPrefs,
    ) -> Self {
        let viewport_w = chrome_width.max(320);
        let view_h = viewport_h.max(240);
        let content_w = viewport_w
            .saturating_sub(64)
            .clamp(HOME_MIN_CONTENT_WIDTH_PX, HOME_MAX_CONTENT_WIDTH_PX);
        let left = viewport_w.saturating_sub(content_w) / 2;
        let right = left.saturating_add(content_w);

        // 1. Measure composition height first so we can optically upper-center it vertically.
        let clock_h = if prefs.show_clock_greeting {
            prefs.clock.line_heights().into_iter().sum()
        } else {
            0
        };
        let clock_gap = if prefs.show_clock_greeting { 10_u32 } else { 0 };
        let logo_h = HOME_LOGO_HEIGHT_PX;
        let search_block_h = if prefs.show_search_bar {
            24 + HOME_SEARCH_HEIGHT_PX
        } else {
            0
        };

        let show_add_tile = prefs.show_pinned_shortcuts && pinned_count < MAX_SPEED_DIAL_TILES;
        let total_sd_cards = if prefs.show_pinned_shortcuts {
            pinned_count + usize::from(show_add_tile)
        } else {
            0
        };
        let (tile_cols, tile_card_w) = compute_tile_grid_dims(content_w, total_sd_cards);
        let sd_rows = if total_sd_cards == 0 {
            0
        } else {
            total_sd_cards.div_ceil(tile_cols)
        };
        let sd_rows_u32 = u32::try_from(sd_rows).unwrap_or(0);
        let sd_grid_h = if sd_rows_u32 == 0 {
            0
        } else {
            sd_rows_u32 * TILE_HEIGHT_PX + sd_rows_u32.saturating_sub(1) * TILE_GAP_PX
        };
        let sd_block_h = if sd_grid_h > 0 { 32 + sd_grid_h } else { 0 };

        let mv_count = if prefs.show_most_visited {
            most_visited_count.min(6)
        } else {
            0
        };
        let (mv_cols, mv_card_w) = compute_mv_grid_dims(content_w, mv_count);
        let mv_rows = if mv_count == 0 {
            0
        } else {
            mv_count.div_ceil(mv_cols)
        };
        let mv_rows_u32 = u32::try_from(mv_rows).unwrap_or(0);
        let mv_grid_h = if mv_rows_u32 == 0 {
            0
        } else {
            mv_rows_u32 * MV_HEIGHT_PX + mv_rows_u32.saturating_sub(1) * MV_GAP_PX
        };
        let mv_block_h = if mv_grid_h > 0 {
            28 + 22 + mv_grid_h
        } else {
            0
        };

        let qa_block_h = if prefs.show_quick_access {
            28 + QUICK_PILL_H_PX
        } else {
            0
        };

        let comp_h =
            clock_h + clock_gap + logo_h + search_block_h + sd_block_h + mv_block_h + qa_block_h;
        let reserved_bottom = 64_u32;
        let usable_h = view_h.saturating_sub(reserved_bottom);
        let top_pad = if usable_h > comp_h + 48 {
            ((usable_h - comp_h) * 38 / 100).clamp(28, 220)
        } else {
            24
        };

        let mut y = chrome_top.saturating_add(top_pad);

        // Optional minimal Clock & Greeting header above the brand lockup.
        let clock_rect = if prefs.show_clock_greeting {
            let rect = RectPx::new(left, y, right, y.saturating_add(clock_h));
            y = rect.y2.saturating_add(clock_gap);
            Some(rect)
        } else {
            None
        };

        // Centered transparent Petal brand lockup.
        let logo_w = HOME_LOGO_WIDTH_PX.min(content_w);
        let logo_x1 = left.saturating_add(content_w.saturating_sub(logo_w) / 2);
        let logo_rect = RectPx::new(
            logo_x1,
            y,
            logo_x1.saturating_add(logo_w),
            y.saturating_add(logo_h),
        );
        y = logo_rect.y2;

        // Hero Search Bar pill.
        let (search_rect, search_submit_btn, search_edit_rect, search_clear_btn) =
            if prefs.show_search_bar {
                y = y.saturating_add(24);
                let search_w = content_w.min(HOME_SEARCH_MAX_WIDTH_PX);
                let sx1 = left.saturating_add(content_w.saturating_sub(search_w) / 2);
                let sx2 = sx1.saturating_add(search_w);
                let sy2 = y.saturating_add(HOME_SEARCH_HEIGHT_PX);
                let srect = RectPx::new(sx1, y, sx2, sy2);
                let submit_size = 40;
                let submit_top = y.saturating_add((HOME_SEARCH_HEIGHT_PX - submit_size) / 2);
                let submit_btn = RectPx::new(
                    sx2 - 8 - submit_size,
                    submit_top,
                    sx2 - 8,
                    submit_top.saturating_add(submit_size),
                );

                let clear_size = 26_u32;
                let clear_btn = if has_search_query {
                    let cy1 = y.saturating_add((HOME_SEARCH_HEIGHT_PX - clear_size) / 2);
                    Some(RectPx::new(
                        submit_btn.x1 - clear_size,
                        cy1,
                        submit_btn.x1,
                        cy1.saturating_add(clear_size),
                    ))
                } else {
                    None
                };

                let edit_left = sx1 + 20;
                let edit_right = clear_btn.map_or(submit_btn.x1, |c| c.x1) - 8;
                let edit_h = 22_u32;
                let edit_top = y.saturating_add((HOME_SEARCH_HEIGHT_PX - edit_h) / 2);
                let edit_rect = RectPx::new(
                    edit_left,
                    edit_top,
                    edit_right,
                    edit_top.saturating_add(edit_h),
                );
                y = sy2;
                (Some(srect), Some(submit_btn), Some(edit_rect), clear_btn)
            } else {
                (None, None, None, None)
            };

        // Speed Dial pinned shortcuts grid (+ trailing `+ Add shortcut` card when < 12).
        let mut pinned_tiles = Vec::with_capacity(pinned_count);
        let mut add_tile_rect = None;
        if total_sd_cards > 0 {
            y = y.saturating_add(32);
            let cols_u32 = u32::try_from(tile_cols).unwrap_or(1);
            for slot_idx in 0..total_sd_cards {
                let row = slot_idx / tile_cols;
                let col = slot_idx % tile_cols;
                let items_in_row = if row + 1 == sd_rows {
                    let rem = total_sd_cards % tile_cols;
                    if rem == 0 { tile_cols } else { rem }
                } else {
                    tile_cols
                };
                let items_u32 = u32::try_from(items_in_row).unwrap_or(cols_u32);
                let row_w = items_u32 * tile_card_w + items_u32.saturating_sub(1) * TILE_GAP_PX;
                let row_left = left.saturating_add(content_w.saturating_sub(row_w) / 2);
                let col_u32 = u32::try_from(col).unwrap_or(0);
                let row_u32 = u32::try_from(row).unwrap_or(0);

                let cx1 = row_left.saturating_add(col_u32 * (tile_card_w + TILE_GAP_PX));
                let cy1 = y.saturating_add(row_u32 * (TILE_HEIGHT_PX + TILE_GAP_PX));
                let card = RectPx::new(
                    cx1,
                    cy1,
                    cx1.saturating_add(tile_card_w),
                    cy1.saturating_add(TILE_HEIGHT_PX),
                );

                if slot_idx < pinned_count {
                    let well_size = 40_u32;
                    let wx1 = card.center_x().saturating_sub(well_size / 2);
                    let wy1 = card.y1.saturating_add(16);
                    let icon_well_rect = RectPx::new(
                        wx1,
                        wy1,
                        wx1.saturating_add(well_size),
                        wy1.saturating_add(well_size),
                    );
                    let title_rect = RectPx::new(
                        card.x1.saturating_add(8),
                        icon_well_rect.y2.saturating_add(10),
                        card.x2.saturating_sub(8),
                        card.y2.saturating_sub(10),
                    );
                    let menu_btn_rect = RectPx::new(
                        card.x2.saturating_sub(28),
                        card.y1.saturating_add(4),
                        card.x2.saturating_sub(4),
                        card.y1.saturating_add(28),
                    );
                    pinned_tiles.push(HomeTileSlot {
                        tile_index: slot_idx,
                        card_rect: card,
                        icon_well_rect,
                        title_rect,
                        menu_btn_rect,
                    });
                } else {
                    add_tile_rect = Some(card);
                }
            }
            y = y.saturating_add(sd_grid_h);
        }

        // Optional Most Visited suggestions row.
        let mut most_visited_heading_y = None;
        let mut most_visited = Vec::with_capacity(mv_count);
        if mv_count > 0 {
            y = y.saturating_add(28);
            most_visited_heading_y = Some(y);
            y = y.saturating_add(22);
            for slot_idx in 0..mv_count {
                let row = slot_idx / mv_cols;
                let col = slot_idx % mv_cols;
                let items_in_row = if row + 1 == mv_rows {
                    let rem = mv_count % mv_cols;
                    if rem == 0 { mv_cols } else { rem }
                } else {
                    mv_cols
                };
                let items_u32 = u32::try_from(items_in_row).unwrap_or(1);
                let row_w = items_u32 * mv_card_w + items_u32.saturating_sub(1) * MV_GAP_PX;
                let row_left = left.saturating_add(content_w.saturating_sub(row_w) / 2);
                let col_u32 = u32::try_from(col).unwrap_or(0);
                let row_u32 = u32::try_from(row).unwrap_or(0);

                let cx1 = row_left.saturating_add(col_u32 * (mv_card_w + MV_GAP_PX));
                let cy1 = y.saturating_add(row_u32 * (MV_HEIGHT_PX + MV_GAP_PX));
                let card = RectPx::new(
                    cx1,
                    cy1,
                    cx1.saturating_add(mv_card_w),
                    cy1.saturating_add(MV_HEIGHT_PX),
                );
                let well_size = 32_u32;
                let wx1 = card.center_x().saturating_sub(well_size / 2);
                let wy1 = card.y1.saturating_add(12);
                let icon_well_rect = RectPx::new(
                    wx1,
                    wy1,
                    wx1.saturating_add(well_size),
                    wy1.saturating_add(well_size),
                );
                let title_rect = RectPx::new(
                    card.x1.saturating_add(6),
                    icon_well_rect.y2.saturating_add(6),
                    card.x2.saturating_sub(6),
                    card.y2.saturating_sub(6),
                );
                let pin_btn_rect = RectPx::new(
                    card.x1.saturating_add(4),
                    card.y1.saturating_add(4),
                    card.x1.saturating_add(24),
                    card.y1.saturating_add(24),
                );
                let dismiss_btn_rect = RectPx::new(
                    card.x2.saturating_sub(24),
                    card.y1.saturating_add(4),
                    card.x2.saturating_sub(4),
                    card.y1.saturating_add(24),
                );
                most_visited.push(MostVisitedSlot {
                    site_index: slot_idx,
                    card_rect: card,
                    icon_well_rect,
                    title_rect,
                    pin_btn_rect,
                    dismiss_btn_rect,
                });
            }
            y = y.saturating_add(mv_grid_h);
        }

        // Compact Quick Access pill strip (strictly real internal pages).
        let mut quick_access = Vec::new();
        if prefs.show_quick_access {
            y = y.saturating_add(28);
            let total_pills_w: u32 = QuickAccessKind::ALL
                .iter()
                .map(|k| k.pill_width_px())
                .sum::<u32>()
                + QUICK_PILL_GAP_PX * 3;
            if total_pills_w <= content_w {
                let mut px = left.saturating_add(content_w.saturating_sub(total_pills_w) / 2);
                for kind in QuickAccessKind::ALL {
                    let pw = kind.pill_width_px();
                    quick_access.push(QuickAccessSlot {
                        kind,
                        rect: RectPx::new(
                            px,
                            y,
                            px.saturating_add(pw),
                            y.saturating_add(QUICK_PILL_H_PX),
                        ),
                    });
                    px = px.saturating_add(pw + QUICK_PILL_GAP_PX);
                }
                y = y.saturating_add(QUICK_PILL_H_PX);
            } else {
                // Two centered rows of 2 pills on narrow viewports.
                for chunk in QuickAccessKind::ALL.chunks(2) {
                    let row_w: u32 =
                        chunk.iter().map(|k| k.pill_width_px()).sum::<u32>() + QUICK_PILL_GAP_PX;
                    let mut px = left.saturating_add(content_w.saturating_sub(row_w) / 2);
                    for &kind in chunk {
                        let pw = kind.pill_width_px();
                        quick_access.push(QuickAccessSlot {
                            kind,
                            rect: RectPx::new(
                                px,
                                y,
                                px.saturating_add(pw),
                                y.saturating_add(QUICK_PILL_H_PX),
                            ),
                        });
                        px = px.saturating_add(pw + QUICK_PILL_GAP_PX);
                    }
                    y = y.saturating_add(QUICK_PILL_H_PX + 8);
                }
            }
        }

        let total_content_height = y.saturating_sub(chrome_top).saturating_add(72);

        // Viewport-fixed bottom-right Customize button.
        let cust_x2 = viewport_w.saturating_sub(20);
        let cust_x1 = cust_x2.saturating_sub(CUSTOMIZE_BTN_W_PX);
        let cust_y2 = chrome_top.saturating_add(view_h.saturating_sub(18));
        let cust_y1 = cust_y2.saturating_sub(CUSTOMIZE_BTN_H_PX);
        let customize_btn = RectPx::new(cust_x1, cust_y1, cust_x2, cust_y2);

        // Optional viewport-fixed bottom-center non-blocking toast banner.
        let (toast_rect, toast_undo_btn, toast_dismiss_btn) = if has_toast {
            let tw =
                if has_toast_undo { 286_u32 } else { 190_u32 }.min(viewport_w.saturating_sub(32));
            let th = 40_u32;
            let tx1 = viewport_w.saturating_sub(tw) / 2;
            let ty2 = chrome_top.saturating_add(view_h.saturating_sub(20));
            let ty1 = ty2.saturating_sub(th);
            let rect = RectPx::new(tx1, ty1, tx1.saturating_add(tw), ty2);
            let dismiss = RectPx::new(
                rect.x2.saturating_sub(30),
                rect.y1.saturating_add(8),
                rect.x2.saturating_sub(6),
                rect.y2.saturating_sub(8),
            );
            let undo = if has_toast_undo {
                Some(RectPx::new(
                    dismiss.x1.saturating_sub(68),
                    rect.y1.saturating_add(6),
                    dismiss.x1.saturating_sub(6),
                    rect.y2.saturating_sub(6),
                ))
            } else {
                None
            };
            (Some(rect), undo, Some(dismiss))
        } else {
            (None, None, None)
        };

        let modal = compute_modal_layout(viewport_w, chrome_top, view_h);
        let drawer = compute_drawer_layout(viewport_w, chrome_top, view_h, prefs);

        Self {
            viewport_w,
            viewport_h: view_h,
            left,
            right,
            content_w,
            clock_rect,
            logo_rect,
            search_rect,
            search_submit_btn,
            search_edit_rect,
            search_clear_btn,
            tile_cols,
            pinned_tiles,
            add_tile_rect,
            most_visited_heading_y,
            most_visited,
            quick_access,
            customize_btn,
            toast_rect,
            toast_undo_btn,
            toast_dismiss_btn,
            modal,
            drawer,
            total_content_height,
        }
    }

    /// Hit-tests `(x, y)` in logical window coordinates against either the active overlay
    /// (modal / drawer) or the main New Tab surface (accounting for `scroll_y`).
    pub fn hit_test(
        &self,
        x: u32,
        y: u32,
        chrome_top: u32,
        scroll_y: u32,
        overlay: HomeOverlayKind,
    ) -> Option<HomePageHit> {
        self.hit_test_scrolled(x, y, chrome_top, scroll_y, 0, overlay)
    }

    /// Hit-tests `(x, y)` in logical window coordinates with explicit `drawer_scroll_y`
    /// for scrollable Customize drawer bodies on compact viewports.
    pub fn hit_test_scrolled(
        &self,
        x: u32,
        y: u32,
        chrome_top: u32,
        scroll_y: u32,
        drawer_scroll_y: u32,
        overlay: HomeOverlayKind,
    ) -> Option<HomePageHit> {
        if y < chrome_top {
            return None;
        }
        match overlay {
            HomeOverlayKind::ShortcutModal => return Some(self.hit_test_modal(x, y)),
            HomeOverlayKind::CustomizeDrawer => {
                return Some(self.hit_test_drawer(x, y, drawer_scroll_y));
            }
            HomeOverlayKind::None => {}
        }

        // Viewport-fixed controls (toast + bottom-right Customize button) take priority over scrolled content.
        if let Some(undo) = self.toast_undo_btn
            && undo.contains(x, y)
        {
            return Some(HomePageHit::ToastUndo);
        }
        if let Some(dismiss) = self.toast_dismiss_btn
            && dismiss.contains(x, y)
        {
            return Some(HomePageHit::ToastDismiss);
        }
        if self.customize_btn.contains(x, y) {
            return Some(HomePageHit::CustomizeButton);
        }

        let doc_y = y.saturating_add(scroll_y);
        if let Some(submit_btn) = self.search_submit_btn
            && submit_btn.contains(x, doc_y)
        {
            return Some(HomePageHit::SubmitSearch);
        }
        if let Some(clear_rect) = self.search_clear_btn
            && clear_rect.contains(x, doc_y)
        {
            return Some(HomePageHit::ClearSearch);
        }
        if let Some(search_rect) = self.search_rect
            && search_rect.contains(x, doc_y)
        {
            return Some(HomePageHit::SearchBox);
        }
        for slot in &self.pinned_tiles {
            if slot.menu_btn_rect.contains(x, doc_y) {
                return Some(HomePageHit::PinnedTileMenu(slot.tile_index));
            }
            if slot.card_rect.contains(x, doc_y) {
                return Some(HomePageHit::PinnedTile(slot.tile_index));
            }
        }
        if let Some(add_rect) = self.add_tile_rect
            && add_rect.contains(x, doc_y)
        {
            return Some(HomePageHit::AddShortcutTile);
        }
        for slot in &self.most_visited {
            if slot.pin_btn_rect.contains(x, doc_y) {
                return Some(HomePageHit::PinMostVisited(slot.site_index));
            }
            if slot.dismiss_btn_rect.contains(x, doc_y) {
                return Some(HomePageHit::DismissMostVisited(slot.site_index));
            }
            if slot.card_rect.contains(x, doc_y) {
                return Some(HomePageHit::MostVisitedTile(slot.site_index));
            }
        }
        for slot in &self.quick_access {
            if slot.rect.contains(x, doc_y) {
                return Some(HomePageHit::QuickAccess(slot.kind));
            }
        }
        None
    }

    fn hit_test_modal(&self, x: u32, y: u32) -> HomePageHit {
        let m = self.modal;
        if !m.card_rect.contains(x, y) {
            return HomePageHit::ModalBackdrop;
        }
        if m.close_btn.contains(x, y) {
            return HomePageHit::ModalClose;
        }
        if m.name_field_rect.contains(x, y) {
            return HomePageHit::ModalNameField;
        }
        if m.url_field_rect.contains(x, y) {
            return HomePageHit::ModalUrlField;
        }
        if m.cancel_btn.contains(x, y) {
            return HomePageHit::ModalCancel;
        }
        if m.save_btn.contains(x, y) {
            return HomePageHit::ModalSave;
        }
        HomePageHit::ModalBody
    }

    fn hit_test_drawer(&self, x: u32, y: u32, drawer_scroll_y: u32) -> HomePageHit {
        let d = self.drawer;
        if !d.panel_rect.contains(x, y) {
            return HomePageHit::DrawerBackdrop;
        }
        if d.close_btn.contains(x, y) {
            return HomePageHit::DrawerClose;
        }
        if d.reset_btn.contains(x, y) {
            return HomePageHit::DrawerReset;
        }
        if !d.body_clip_rect.contains(x, y) {
            return HomePageHit::DrawerBody;
        }
        let by = y.saturating_add(drawer_scroll_y.min(d.max_scroll()));
        if d.clock_settings_btn.contains(x, by) {
            return HomePageHit::EditClock;
        }
        if d.bg_editor_btn.contains(x, by) {
            return HomePageHit::EditBackground;
        }
        if let Some(active_rect) = d.bg_active_theme_rect
            && active_rect.contains(x, by)
        {
            return HomePageHit::EditBackground;
        }
        for (hit, row_rect, _) in d.toggles {
            if row_rect.contains(x, by) {
                return hit;
            }
        }
        if d.bg_default_rect.contains(x, by) {
            return HomePageHit::BgDefaultDark;
        }
        for (preset, rect) in d.bg_ambient_rects {
            if rect.contains(x, by) {
                return HomePageHit::BgAmbient(preset);
            }
        }
        if let Some(clear_rect) = d.bg_image_clear_rect
            && clear_rect.contains(x, by)
        {
            return HomePageHit::BgCustomImageClear;
        }
        if d.bg_image_pick_rect.contains(x, by) {
            return HomePageHit::BgCustomImagePick;
        }
        if let Some(track) = d.scrim_track_rect {
            let expanded = RectPx::new(
                track.x1.saturating_sub(6),
                track.y1.saturating_sub(10),
                track.x2.saturating_add(6),
                track.y2.saturating_add(10),
            );
            if expanded.contains(x, by) {
                return HomePageHit::ScrimSlider(scrim_pct_for_x(track, x));
            }
        }
        HomePageHit::DrawerBody
    }

    /// Maps a pointer X coordinate inside a Speed Dial drag operation to the nearest target index.
    pub fn drop_index_for_point(&self, x: u32, doc_y: u32) -> Option<usize> {
        if self.pinned_tiles.is_empty() {
            return None;
        }
        for slot in &self.pinned_tiles {
            if slot.card_rect.contains(x, doc_y) {
                return Some(slot.tile_index);
            }
        }
        // Nearest tile center within 48px tolerance so dragging across gaps feels smooth.
        self.pinned_tiles
            .iter()
            .min_by_key(|slot| {
                let dx = slot.card_rect.center_x().abs_diff(x);
                let dy = slot.card_rect.center_y().abs_diff(doc_y);
                u64::from(dx) * u64::from(dx) + u64::from(dy) * u64::from(dy)
            })
            .map(|slot| slot.tile_index)
    }

    /// Returns the ordered keyboard Tab traversal list for all currently visible elements.
    pub fn focus_order(&self) -> Vec<HomeFocusTarget> {
        let mut order = Vec::with_capacity(
            1 + self.pinned_tiles.len() + 1 + self.most_visited.len() + self.quick_access.len() + 1,
        );
        if self.search_rect.is_some() {
            order.push(HomeFocusTarget::SearchBox);
        }
        for slot in &self.pinned_tiles {
            order.push(HomeFocusTarget::PinnedTile(slot.tile_index));
        }
        if self.add_tile_rect.is_some() {
            order.push(HomeFocusTarget::AddShortcutTile);
        }
        for slot in &self.most_visited {
            order.push(HomeFocusTarget::MostVisitedTile(slot.site_index));
        }
        for slot in &self.quick_access {
            order.push(HomeFocusTarget::QuickAccess(slot.kind));
        }
        order.push(HomeFocusTarget::CustomizeButton);
        order
    }

    /// Computes the next keyboard focus target given `current` and `key`.
    pub fn move_focus(
        &self,
        current: Option<HomeFocusTarget>,
        key: HomeNavKey,
    ) -> Option<HomeFocusTarget> {
        let order = self.focus_order();
        if order.is_empty() {
            return None;
        }
        match key {
            HomeNavKey::TabNext => match current.and_then(|c| order.iter().position(|t| *t == c)) {
                Some(idx) => Some(order[(idx + 1) % order.len()]),
                None => Some(order[0]),
            },
            HomeNavKey::TabPrev => match current.and_then(|c| order.iter().position(|t| *t == c)) {
                Some(idx) => Some(order[(idx + order.len() - 1) % order.len()]),
                None => Some(order[order.len() - 1]),
            },
            HomeNavKey::Left | HomeNavKey::Right | HomeNavKey::Up | HomeNavKey::Down => {
                self.move_focus_arrow(current, key, &order)
            }
        }
    }

    fn move_focus_arrow(
        &self,
        current: Option<HomeFocusTarget>,
        key: HomeNavKey,
        order: &[HomeFocusTarget],
    ) -> Option<HomeFocusTarget> {
        let total_sd = self.pinned_tiles.len() + usize::from(self.add_tile_rect.is_some());
        let sd_slot = match current {
            Some(HomeFocusTarget::PinnedTile(i)) => Some(i),
            Some(HomeFocusTarget::AddShortcutTile) if self.add_tile_rect.is_some() => {
                Some(self.pinned_tiles.len())
            }
            _ => None,
        };
        if let Some(slot) = sd_slot
            && total_sd > 0
        {
            let cols = self.tile_cols.max(1);
            let next_slot = match key {
                HomeNavKey::Left => slot.saturating_sub(1),
                HomeNavKey::Right => (slot + 1).min(total_sd - 1),
                HomeNavKey::Up => slot.saturating_sub(cols),
                HomeNavKey::Down => (slot + cols).min(total_sd - 1),
                HomeNavKey::TabNext | HomeNavKey::TabPrev => slot,
            };
            return Some(if next_slot < self.pinned_tiles.len() {
                HomeFocusTarget::PinnedTile(next_slot)
            } else {
                HomeFocusTarget::AddShortcutTile
            });
        }
        // Fallback: linear step for non-grid targets or initial arrow press.
        match key {
            HomeNavKey::Right | HomeNavKey::Down => self.move_focus(current, HomeNavKey::TabNext),
            HomeNavKey::Left | HomeNavKey::Up => {
                if current.is_none() && !self.pinned_tiles.is_empty() {
                    Some(HomeFocusTarget::PinnedTile(0))
                } else {
                    let _ = order;
                    self.move_focus(current, HomeNavKey::TabPrev)
                }
            }
            HomeNavKey::TabNext | HomeNavKey::TabPrev => None,
        }
    }

    /// Returns the document-space bounding rectangle for a focusable target (used to paint
    /// the `#6E7BF2` keyboard focus ring).
    pub fn focus_rect(&self, target: HomeFocusTarget) -> Option<(RectPx, bool)> {
        match target {
            HomeFocusTarget::SearchBox => self.search_rect.map(|r| (r, false)),
            HomeFocusTarget::PinnedTile(idx) => {
                self.pinned_tiles.get(idx).map(|s| (s.card_rect, false))
            }
            HomeFocusTarget::AddShortcutTile => self.add_tile_rect.map(|r| (r, false)),
            HomeFocusTarget::MostVisitedTile(idx) => {
                self.most_visited.get(idx).map(|s| (s.card_rect, false))
            }
            HomeFocusTarget::QuickAccess(kind) => self
                .quick_access
                .iter()
                .find(|s| s.kind == kind)
                .map(|s| (s.rect, false)),
            HomeFocusTarget::CustomizeButton => Some((self.customize_btn, true)),
        }
    }
}

/// Maps a logical X position along `track` to a clamped scrim percentage (`20..=85`).
pub fn scrim_pct_for_x(track: RectPx, x: u32) -> u8 {
    let w = track.width().max(1);
    let clamped = x.clamp(track.x1, track.x2).saturating_sub(track.x1);
    let span = u32::from(MAX_WALLPAPER_SCRIM_PCT - MIN_WALLPAPER_SCRIM_PCT);
    let pct = u32::from(MIN_WALLPAPER_SCRIM_PCT) + (clamped.saturating_mul(span) + w / 2) / w;
    u8::try_from(pct).unwrap_or(MIN_WALLPAPER_SCRIM_PCT)
}

fn compute_tile_grid_dims(content_w: u32, count: usize) -> (usize, u32) {
    if count == 0 {
        return (4, 120);
    }
    let max_cols = if content_w >= 760 {
        6_usize
    } else if content_w >= 620 {
        5
    } else if content_w >= 480 {
        4
    } else if content_w >= 340 {
        3
    } else {
        2
    };
    // Keep 7-8 tiles symmetrically balanced (4x2) on wide screens instead of 6+2 orphan rows.
    let cols = if count <= max_cols {
        count
    } else if matches!(count, 7 | 8) && max_cols >= 4 {
        4
    } else {
        max_cols
    }
    .max(1);

    let cols_u32 = u32::try_from(cols).unwrap_or(1);
    let total_gaps = TILE_GAP_PX.saturating_mul(cols_u32.saturating_sub(1));
    let avail = content_w.saturating_sub(total_gaps) / cols_u32;
    let card_w = avail.clamp(92, 122);
    (cols, card_w)
}

fn compute_mv_grid_dims(content_w: u32, count: usize) -> (usize, u32) {
    if count == 0 {
        return (4, 112);
    }
    let max_cols = if content_w >= 720 {
        6_usize
    } else if content_w >= 540 {
        4
    } else if content_w >= 360 {
        3
    } else {
        2
    };
    let cols = count.min(max_cols).max(1);
    let cols_u32 = u32::try_from(cols).unwrap_or(1);
    let total_gaps = MV_GAP_PX.saturating_mul(cols_u32.saturating_sub(1));
    let avail = content_w.saturating_sub(total_gaps) / cols_u32;
    let card_w = avail.clamp(88, 118);
    (cols, card_w)
}

fn compute_modal_layout(viewport_w: u32, chrome_top: u32, view_h: u32) -> ShortcutModalLayout {
    let w = MODAL_WIDTH_PX.min(viewport_w.saturating_sub(32));
    let h = MODAL_HEIGHT_PX.min(view_h.saturating_sub(24));
    let x1 = viewport_w.saturating_sub(w) / 2;
    let y1 = chrome_top.saturating_add(view_h.saturating_sub(h) / 2);
    let card_rect = RectPx::new(x1, y1, x1.saturating_add(w), y1.saturating_add(h));

    let close_btn = RectPx::new(
        card_rect.x2.saturating_sub(40),
        card_rect.y1.saturating_add(14),
        card_rect.x2.saturating_sub(14),
        card_rect.y1.saturating_add(40),
    );
    let pad = 22_u32;
    let fx1 = card_rect.x1.saturating_add(pad);
    let fx2 = card_rect.x2.saturating_sub(pad);

    let name_y1 = card_rect.y1.saturating_add(78);
    let name_field_rect = RectPx::new(fx1, name_y1, fx2, name_y1.saturating_add(38));
    let name_edit_rect = RectPx::new(
        fx1.saturating_add(12),
        name_y1.saturating_add(8),
        fx2.saturating_sub(12),
        name_y1.saturating_add(30),
    );

    let url_y1 = name_field_rect.y2.saturating_add(34);
    let url_field_rect = RectPx::new(fx1, url_y1, fx2, url_y1.saturating_add(38));
    let url_edit_rect = RectPx::new(
        fx1.saturating_add(12),
        url_y1.saturating_add(8),
        fx2.saturating_sub(12),
        url_y1.saturating_add(30),
    );

    let error_rect = RectPx::new(
        fx1,
        url_field_rect.y2.saturating_add(8),
        fx2,
        url_field_rect.y2.saturating_add(30),
    );

    let btn_h = 36_u32;
    let btn_y2 = card_rect.y2.saturating_sub(20);
    let btn_y1 = btn_y2.saturating_sub(btn_h);
    let save_btn = RectPx::new(fx2.saturating_sub(96), btn_y1, fx2, btn_y2);
    let cancel_btn = RectPx::new(
        save_btn.x1.saturating_sub(96),
        btn_y1,
        save_btn.x1.saturating_sub(10),
        btn_y2,
    );

    ShortcutModalLayout {
        card_rect,
        close_btn,
        name_field_rect,
        name_edit_rect,
        url_field_rect,
        url_edit_rect,
        error_rect,
        cancel_btn,
        save_btn,
    }
}

#[allow(clippy::too_many_lines)]
fn compute_drawer_layout(
    viewport_w: u32,
    chrome_top: u32,
    view_h: u32,
    prefs: &NewTabPrefs,
) -> CustomizeDrawerLayout {
    let w = DRAWER_WIDTH_PX.min(viewport_w.saturating_sub(16));
    let x2 = viewport_w.saturating_sub(10);
    let x1 = x2.saturating_sub(w);
    let y1 = chrome_top.saturating_add(10);
    let y2 = chrome_top.saturating_add(view_h.saturating_sub(10));
    let panel_rect = RectPx::new(x1, y1, x2, y2);

    let close_btn = RectPx::new(
        panel_rect.x2.saturating_sub(40),
        panel_rect.y1.saturating_add(12),
        panel_rect.x2.saturating_sub(12),
        panel_rect.y1.saturating_add(40),
    );
    let header_divider_y = panel_rect.y1.saturating_add(52).min(panel_rect.y2);
    let footer_h = if panel_rect.height() > 140 {
        52_u32
    } else {
        44
    };
    let footer_divider_y = panel_rect
        .y2
        .saturating_sub(footer_h)
        .max(header_divider_y.saturating_add(1));

    let inner_x1 = panel_rect.x1.saturating_add(18);
    let inner_x2 = panel_rect.x2.saturating_sub(18);
    let inner_w = inner_x2.saturating_sub(inner_x1);

    let reset_btn = RectPx::new(
        inner_x1,
        footer_divider_y.saturating_add(10),
        inner_x2,
        panel_rect.y2.saturating_sub(10),
    );
    let body_clip_rect = RectPx::new(
        panel_rect.x1.saturating_add(1),
        header_divider_y.saturating_add(1),
        panel_rect.x2.saturating_sub(1),
        footer_divider_y,
    );

    let section_visible_y = body_clip_rect.y1.saturating_add(12);
    let mut cy = section_visible_y.saturating_add(24);
    let toggle_hits = [
        HomePageHit::ToggleClockGreeting,
        HomePageHit::ToggleSearchBar,
        HomePageHit::TogglePinnedShortcuts,
        HomePageHit::ToggleMostVisited,
        HomePageHit::ToggleQuickAccess,
    ];
    let mut toggles = [(
        HomePageHit::ToggleSearchBar,
        RectPx::default(),
        RectPx::default(),
    ); 5];
    for (idx, hit) in toggle_hits.into_iter().enumerate() {
        let row = RectPx::new(inner_x1, cy, inner_x2, cy.saturating_add(38));
        let sw = RectPx::new(
            inner_x2.saturating_sub(42),
            cy.saturating_add(8),
            inner_x2.saturating_sub(4),
            cy.saturating_add(30),
        );
        toggles[idx] = (hit, row, sw);
        cy = row.y2.saturating_add(4);
    }
    let clock_switch = toggles[0].2;
    let clock_settings_btn = RectPx::new(
        clock_switch.x1.saturating_sub(68),
        clock_switch.y1.saturating_sub(1),
        clock_switch.x1.saturating_sub(8),
        clock_switch.y2.saturating_add(1),
    );

    let section_divider_y = cy.saturating_add(8);
    let bg_heading_y = section_divider_y.saturating_add(14);
    let bg_editor_btn = RectPx::new(
        inner_x2.saturating_sub(84),
        bg_heading_y.saturating_sub(5),
        inner_x2,
        bg_heading_y.saturating_add(21),
    );
    cy = bg_heading_y.saturating_add(28);

    // 2x2 swatch grid for Default Dark + 3 Ambient Gradients.
    let gap = 8_u32;
    let swatch_w = inner_w.saturating_sub(gap) / 2;
    let swatch_h = 44_u32;
    let bg_default_rect = RectPx::new(inner_x1, cy, inner_x1 + swatch_w, cy + swatch_h);
    let bg_ambient_rects = [
        (
            AmbientPreset::MidnightIndigo,
            RectPx::new(inner_x1 + swatch_w + gap, cy, inner_x2, cy + swatch_h),
        ),
        (
            AmbientPreset::BotanicalEmerald,
            RectPx::new(
                inner_x1,
                cy + swatch_h + gap,
                inner_x1 + swatch_w,
                cy + swatch_h * 2 + gap,
            ),
        ),
        (
            AmbientPreset::ObsidianRose,
            RectPx::new(
                inner_x1 + swatch_w + gap,
                cy + swatch_h + gap,
                inner_x2,
                cy + swatch_h * 2 + gap,
            ),
        ),
    ];
    cy = cy.saturating_add(swatch_h * 2 + gap + 10);

    let has_expanded_theme = matches!(
        prefs.background,
        NewTabBackground::CustomGradient
            | NewTabBackground::Ambient(
                AmbientPreset::Glacier
                    | AmbientPreset::EmberDusk
                    | AmbientPreset::LavenderHaze
                    | AmbientPreset::BlueHour
            )
    );
    let bg_active_theme_rect = if has_expanded_theme {
        let rect = RectPx::new(inner_x1, cy, inner_x2, cy.saturating_add(40));
        cy = rect.y2.saturating_add(10);
        Some(rect)
    } else {
        None
    };

    let is_custom = matches!(prefs.background, NewTabBackground::CustomImage { .. });
    let (bg_image_pick_rect, bg_image_clear_rect) = if is_custom {
        let clear_w = 64_u32;
        let pick = RectPx::new(
            inner_x1,
            cy,
            inner_x2.saturating_sub(clear_w + 8),
            cy.saturating_add(38),
        );
        let clear = RectPx::new(
            inner_x2.saturating_sub(clear_w),
            cy,
            inner_x2,
            cy.saturating_add(38),
        );
        (pick, Some(clear))
    } else {
        (
            RectPx::new(inner_x1, cy, inner_x2, cy.saturating_add(38)),
            None,
        )
    };
    cy = bg_image_pick_rect.y2.saturating_add(12);

    let scrim_label_y = cy;
    let scrim_track_rect = if is_custom {
        let track_y = cy.saturating_add(24);
        cy = track_y.saturating_add(48);
        Some(RectPx::new(
            inner_x1.saturating_add(4),
            track_y,
            inner_x2.saturating_sub(4),
            track_y.saturating_add(6),
        ))
    } else {
        cy = cy.saturating_add(4);
        None
    };

    let body_content_height = cy.saturating_sub(body_clip_rect.y1);

    CustomizeDrawerLayout {
        panel_rect,
        close_btn,
        header_divider_y,
        body_clip_rect,
        body_content_height,
        section_visible_y,
        toggles,
        clock_settings_btn,
        section_divider_y,
        bg_heading_y,
        bg_editor_btn,
        bg_default_rect,
        bg_ambient_rects,
        bg_active_theme_rect,
        bg_image_pick_rect,
        bg_image_clear_rect,
        scrim_track_rect,
        scrim_label_y,
        footer_divider_y,
        reset_btn,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optically_centers_composition_across_laptop_1080p_and_ultrawide() {
        let prefs = NewTabPrefs::default();
        for (w, h) in [(1100, 680), (1920, 1008), (2560, 1368)] {
            let layout = HomePageLayout::compute(w, 72, h, 4, 0, false, false, false, &prefs);
            assert!(layout.content_w <= HOME_MAX_CONTENT_WIDTH_PX);
            assert_eq!(layout.left + layout.content_w, layout.right);
            // Brand lockup must be horizontally centered inside the viewport.
            let mid_x = w / 2;
            assert!(layout.logo_rect.center_x().abs_diff(mid_x) <= 2);
            let search = layout.search_rect.expect("search bar visible by default");
            assert!(search.center_x().abs_diff(mid_x) <= 2);
            // Optical upper-center: search bar sits above 55% of viewport and below chrome.
            assert!(search.y1 > 72 + 100);
            assert!(search.y2 < 72 + (h * 60 / 100));
        }
    }

    #[test]
    fn add_shortcut_card_appears_below_cap_and_hides_at_max_cap() {
        let prefs = NewTabPrefs::default();
        let under = HomePageLayout::compute(1280, 72, 720, 4, 0, false, false, false, &prefs);
        assert_eq!(under.pinned_tiles.len(), 4);
        assert!(under.add_tile_rect.is_some());

        let full = HomePageLayout::compute(
            1280,
            72,
            720,
            MAX_SPEED_DIAL_TILES,
            0,
            false,
            false,
            false,
            &prefs,
        );
        assert_eq!(full.pinned_tiles.len(), MAX_SPEED_DIAL_TILES);
        assert!(full.add_tile_rect.is_none());
    }

    #[test]
    fn quick_access_links_only_existing_native_internal_pages_and_visibility_toggles_reflow() {
        let mut prefs = NewTabPrefs::default();
        let full = HomePageLayout::compute(1200, 72, 760, 4, 4, true, true, true, &prefs);
        let kinds: Vec<QuickAccessKind> = full.quick_access.iter().map(|s| s.kind).collect();
        assert_eq!(
            kinds,
            vec![
                QuickAccessKind::History,
                QuickAccessKind::Downloads,
                QuickAccessKind::Passwords,
                QuickAccessKind::Bookmarks,
            ]
        );
        assert!(full.search_clear_btn.is_some());
        assert!(full.toast_undo_btn.is_some());

        // Ultra-minimal mode: hide search, shortcuts, most-visited, quick-access, show clock.
        prefs.show_clock_greeting = true;
        prefs.show_search_bar = false;
        prefs.show_pinned_shortcuts = false;
        prefs.show_most_visited = false;
        prefs.show_quick_access = false;
        let minimal = HomePageLayout::compute(1200, 72, 760, 4, 4, false, false, false, &prefs);
        assert!(minimal.clock_rect.is_some());
        assert!(minimal.search_rect.is_none());
        assert!(minimal.pinned_tiles.is_empty());
        assert!(minimal.add_tile_rect.is_none());
        assert!(minimal.most_visited.is_empty());
        assert!(minimal.quick_access.is_empty());
    }

    #[test]
    fn hit_tests_tiles_overlays_and_supports_keyboard_focus_navigation() {
        let prefs = NewTabPrefs {
            show_most_visited: true,
            background: NewTabBackground::CustomImage {
                path: "C:\\wall.png".to_owned(),
            },
            ..Default::default()
        };
        let layout = HomePageLayout::compute(1200, 72, 760, 6, 3, true, true, true, &prefs);

        // Tile body vs overflow menu button hit-testing.
        let t0 = layout.pinned_tiles[0];
        assert_eq!(
            layout.hit_test(
                t0.card_rect.center_x(),
                t0.card_rect.center_y(),
                72,
                0,
                HomeOverlayKind::None
            ),
            Some(HomePageHit::PinnedTile(0))
        );
        assert_eq!(
            layout.hit_test(
                t0.menu_btn_rect.center_x(),
                t0.menu_btn_rect.center_y(),
                72,
                0,
                HomeOverlayKind::None
            ),
            Some(HomePageHit::PinnedTileMenu(0))
        );

        // Most visited Pin & Dismiss hit-testing.
        let mv0 = layout.most_visited[0];
        assert_eq!(
            layout.hit_test(
                mv0.pin_btn_rect.center_x(),
                mv0.pin_btn_rect.center_y(),
                72,
                0,
                HomeOverlayKind::None
            ),
            Some(HomePageHit::PinMostVisited(0))
        );
        assert_eq!(
            layout.hit_test(
                mv0.dismiss_btn_rect.center_x(),
                mv0.dismiss_btn_rect.center_y(),
                72,
                0,
                HomeOverlayKind::None
            ),
            Some(HomePageHit::DismissMostVisited(0))
        );

        // Customize drawer captures backdrop and scrim slider hits.
        let track = layout
            .drawer
            .scrim_track_rect
            .expect("scrim slider active for custom image");
        assert!(matches!(
            layout.hit_test(track.center_x(), track.center_y(), 72, 0, HomeOverlayKind::CustomizeDrawer),
            Some(HomePageHit::ScrimSlider(p)) if (50..=56).contains(&p)
        ));
        assert_eq!(
            layout.hit_test(40, 200, 72, 0, HomeOverlayKind::CustomizeDrawer),
            Some(HomePageHit::DrawerBackdrop)
        );

        // Keyboard focus moves across Search -> Tiles -> Add -> Most Visited -> Quick Access -> Customize.
        assert_eq!(
            layout.move_focus(None, HomeNavKey::TabNext),
            Some(HomeFocusTarget::SearchBox)
        );
        assert_eq!(
            layout.move_focus(Some(HomeFocusTarget::SearchBox), HomeNavKey::TabNext),
            Some(HomeFocusTarget::PinnedTile(0))
        );
        assert_eq!(
            layout.move_focus(Some(HomeFocusTarget::PinnedTile(0)), HomeNavKey::Right),
            Some(HomeFocusTarget::PinnedTile(1))
        );
        assert_eq!(
            layout.move_focus(Some(HomeFocusTarget::PinnedTile(0)), HomeNavKey::Down),
            Some(HomeFocusTarget::PinnedTile(layout.tile_cols.min(5)))
        );
    }

    #[test]
    fn drawer_absorbs_dead_space_scrolls_compact_heights_and_exposes_reset() {
        let mut prefs = NewTabPrefs {
            background: NewTabBackground::Ambient(AmbientPreset::Glacier),
            ..Default::default()
        };
        let wide = HomePageLayout::compute(1280, 72, 760, 4, 0, false, false, false, &prefs);
        // Active expanded preset surfaces a dedicated summary card.
        let active_card = wide
            .drawer
            .bg_active_theme_rect
            .expect("expanded preset should expose active theme card");
        assert_eq!(
            wide.hit_test_scrolled(
                active_card.center_x(),
                active_card.center_y(),
                72,
                0,
                0,
                HomeOverlayKind::CustomizeDrawer
            ),
            Some(HomePageHit::EditBackground)
        );
        // Clicking empty header/padding inside panel_rect stays open (DrawerBody).
        assert_eq!(
            wide.hit_test_scrolled(
                wide.drawer.panel_rect.x1 + 24,
                wide.drawer.panel_rect.y1 + 20,
                72,
                0,
                0,
                HomeOverlayKind::CustomizeDrawer
            ),
            Some(HomePageHit::DrawerBody)
        );
        // Clicking reset button in sticky footer hits DrawerReset.
        assert_eq!(
            wide.hit_test_scrolled(
                wide.drawer.reset_btn.center_x(),
                wide.drawer.reset_btn.center_y(),
                72,
                0,
                0,
                HomeOverlayKind::CustomizeDrawer
            ),
            Some(HomePageHit::DrawerReset)
        );
        // Clicking dead space inside ShortcutModal returns ModalBody (does not steal focus or close).
        assert_eq!(
            wide.hit_test_scrolled(
                wide.modal.card_rect.x1 + 12,
                wide.modal.card_rect.y1 + 12,
                72,
                0,
                0,
                HomeOverlayKind::ShortcutModal
            ),
            Some(HomePageHit::ModalBody)
        );

        // Compact height triggers drawer scrolling and reaches bottom controls via drawer_scroll_y.
        prefs.background = NewTabBackground::CustomImage {
            path: r"C:\wall.png".to_owned(),
        };
        let compact = HomePageLayout::compute(1000, 72, 400, 2, 0, false, false, false, &prefs);
        let max_scroll = compact.drawer.max_scroll();
        assert!(max_scroll > 0);
        assert!(compact.drawer.scrollbar_thumb(max_scroll).is_some());
        let track = compact
            .drawer
            .scrim_track_rect
            .expect("scrim slider active");
        let target_y = track.center_y().saturating_sub(max_scroll);
        assert!(
            compact
                .drawer
                .body_clip_rect
                .contains(track.center_x(), target_y)
        );
        assert!(matches!(
            compact.hit_test_scrolled(
                track.center_x(),
                target_y,
                72,
                0,
                max_scroll,
                HomeOverlayKind::CustomizeDrawer
            ),
            Some(HomePageHit::ScrimSlider(_))
        ));
    }
}
