//! Ultra-Dark Obsidian design system tokens and responsive chrome geometry.

#![forbid(unsafe_code)]

use crate::model::{BOOKMARKS_BAR_HEIGHT_PX, CHROME_STRIP_HEIGHT_PX};
use crate::native_home::BookmarkTile;

/// Packed `0xRRGGBB` color token.
pub type RgbHex = u32;

/// Ultra-Dark Obsidian color palette tokens for Petal Browser chrome.
pub mod colors {
    use super::RgbHex;

    /// Row 1 window / tab strip background (`#09090B`).
    pub const TAB_STRIP_BG: RgbHex = 0x09_09_0B;
    /// Unified matte-black surface across Row 2 (toolbar) and Row 3 (bookmarks bar) (`#121215`).
    pub const TOOLBAR_BG: RgbHex = 0x12_12_15;
    /// Active floating pill tab fill (`#242429`).
    pub const TAB_ACTIVE_FILL: RgbHex = 0x24_24_29;
    /// Raised tab background while following the pointer.
    pub const TAB_DRAG_FILL: RgbHex = 0x32_32_39;
    /// Hovered inactive tab pill fill (`#1A1A1F`).
    pub const TAB_HOVER_FILL: RgbHex = 0x1A_1A_1F;
    /// Omnibox inner background (`#08080A`).
    pub const OMNIBOX_FILL: RgbHex = 0x08_08_0A;
    /// Omnibox unfocused border (`#2A2A32`).
    pub const OMNIBOX_BORDER_UNFOCUSED: RgbHex = 0x002A_2A32;
    /// Omnibox focused border (`#6E7BF2` crisp periwinkle/indigo ring).
    pub const OMNIBOX_BORDER_FOCUSED: RgbHex = 0x6E_7B_F2;
    /// Primary text (`#F0F0F5`).
    pub const TEXT_PRIMARY: RgbHex = 0xF0_F0_F5;
    /// Secondary text and active icons (`#C8C8D2`).
    pub const TEXT_SECONDARY: RgbHex = 0xC8_C8_D2;
    /// Muted and disabled icons (`#52525C`).
    pub const ICON_MUTED: RgbHex = 0x52_52_5C;
    /// Subtle dividers and chrome bottom hairline (`#222228`).
    pub const BORDER_SUBTLE: RgbHex = 0x22_22_28;
    /// Translucent white overlay alpha (~8% = `rgba(255, 255, 255, 0.08)`).
    pub const HOVER_OVERLAY_ALPHA: u8 = 20;
    /// Stronger hover alpha for close-tab circle (`rgba(255, 255, 255, 0.14)`).
    pub const CLOSE_TAB_HOVER_ALPHA: u8 = 36;
    /// Window close button hover fill (`#E81123`).
    pub const WINDOW_CLOSE_HOVER_FILL: RgbHex = 0xE8_11_23;
    /// Pure white icon for close-hover state (`#FFFFFF`).
    pub const WHITE: RgbHex = 0xFF_FF_FF;
    /// Native zero-renderer Home / Bookmarks surface background (`#0C0C0F`).
    pub const NATIVE_HOME_BG: RgbHex = 0x0C_0C_0F;
    /// Primary surface card / grouped container fill (`#121217`, Password Manager `--bg-surface`).
    pub const SURFACE_CARD: RgbHex = 0x12_12_17;
    /// Elevated control / icon-well surface fill (`#17171F`, Password Manager `--bg-surface-elevated`).
    pub const SURFACE_ELEVATED: RgbHex = 0x17_17_1F;
    /// Subtle hover fill for rows inside grouped surface cards (`#1A1A22`).
    pub const SURFACE_ROW_HOVER: RgbHex = 0x1A_1A_22;
    /// Subtle hover fill for elevated tile cards (`#1C1C26`, Password Manager `--bg-surface-hover`).
    pub const SURFACE_CARD_HOVER: RgbHex = 0x1C_1C_26;
    /// Subtle hover fill for ghost buttons and search-clear pills (`#23232D`).
    pub const SURFACE_GHOST_HOVER: RgbHex = 0x23_23_2D;
    /// Floating toast surface fill (`#1B1D2B`, Password Manager `.toast`).
    pub const TOAST_BG: RgbHex = 0x1B_1D_2B;
    /// Dark overlay scrim base color (`#050508`).
    pub const SURFACE_SCRIM: RgbHex = 0x05_05_08;
    /// High-contrast primary button fill (`#E4E4E7`, Password Manager `.btn--primary`).
    pub const BTN_PRIMARY_BG: RgbHex = 0xE4_E4_E7;
    /// High-contrast primary button hover fill (`#F4F4F5`).
    pub const BTN_PRIMARY_HOVER: RgbHex = 0xF4_F4_F5;
    /// Default hairline border (`#2D2D36`, Password Manager `--border-default`).
    pub const BORDER_DEFAULT: RgbHex = 0x2D_2D_36;
    /// Strong interactive border on hover (`#3C3C48`, Password Manager `--border-strong`).
    pub const BORDER_STRONG: RgbHex = 0x3C_3C_48;
    /// Muted ink for URLs, timestamps, placeholders, and captions (`#7C7C8E`, Password Manager `--text-muted`).
    pub const TEXT_MUTED: RgbHex = 0x7C_7C_8E;
    /// Destructive ghost button resting fill (`#1F1418`, Password Manager `.btn--danger-ghost`).
    pub const DANGER_GHOST_BG: RgbHex = 0x1F_14_18;
    /// Destructive ghost button hover fill (`#311A1E`).
    pub const DANGER_GHOST_BG_HOVER: RgbHex = 0x31_1A_1E;
    /// Destructive ghost button resting border (`#442328`).
    pub const DANGER_GHOST_BORDER: RgbHex = 0x44_23_28;
    /// Destructive ghost button hover border (`#702D34`).
    pub const DANGER_GHOST_BORDER_HOVER: RgbHex = 0x70_2D_34;
    /// Destructive ghost button resting text (`#F89898`).
    pub const DANGER_GHOST_TEXT: RgbHex = 0xF8_98_98;
    /// Destructive ghost button hover text and delete-icon hover ink (`#FECACA`).
    pub const DANGER_GHOST_TEXT_HOVER: RgbHex = 0xFE_CA_CA;
    /// Destructive row-icon hover fill (`#331B20`, Password Manager `.icon-btn--danger:hover`).
    pub const DANGER_ICON_HOVER_BG: RgbHex = 0x33_1B_20;
    /// Accent periwinkle/indigo (`#6E7BF2`).
    pub const ACCENT_INDIGO: RgbHex = 0x6E_7B_F2;
    /// Muted red audio-muted badge (`#EF4444`).
    pub const AUDIO_MUTED: RgbHex = 0xEF_44_44;
    /// Active emerald audio/keep-active accent (`#10B981`).
    pub const AUDIO_PLAYING: RgbHex = 0x10_B9_81;
    /// Deterministic site-avatar hue palette shared with the Password Manager vault.
    pub const SITE_AVATAR_HUES: [RgbHex; 6] = [
        0x6E_7B_F2, 0x10_B9_81, 0xF5_9E_0B, 0xEC_48_99, 0x38_BD_F8, 0xA7_8B_FA,
    ];
}

/// Shared corner radius for grouped native page cards (`14px`).
pub const CARD_RADIUS_PX: f32 = 14.0;

/// Shared corner radius for Speed Dial mini-cards (`12px`, Password Manager `--radius-md`).
pub const TILE_CARD_RADIUS_PX: f32 = 12.0;

/// Shared corner radius for modal/drawer surfaces (`16px`, Password Manager `--radius-lg`).
pub const MODAL_RADIUS_PX: f32 = 16.0;

/// Shared corner radius for site favicon / domain-initial wells (`8px`).
pub const AVATAR_RADIUS_PX: f32 = 8.0;

/// Shared corner radius for compact row icon buttons (`7px`).
pub const ROW_ICON_BTN_RADIUS_PX: f32 = 7.0;

#[cfg(windows)]
pub(crate) const PAGE_TITLE_FONT_PX: u32 = 22;
#[cfg(windows)]
pub(crate) const PAGE_ROW_FONT_PX: u32 = 15;
#[cfg(windows)]
pub(crate) const PAGE_METADATA_FONT_PX: u32 = 13;

/// Height of Row 1 (frameless tab strip + CSD controls) in logical pixels.
pub const TAB_STRIP_ROW_HEIGHT_PX: u32 = 38;

/// Height of Row 2 (navigation toolbar + omnibox) in logical pixels.
pub const TOOLBAR_ROW_HEIGHT_PX: u32 = CHROME_STRIP_HEIGHT_PX - TAB_STRIP_ROW_HEIGHT_PX;

/// Vertical margin inside Row 1 above and below floating pill tabs.
pub const TAB_PILL_VERTICAL_MARGIN_PX: u32 = 4;

/// Corner radius for floating pill tabs.
pub const TAB_PILL_RADIUS_PX: f32 = 14.0;

const OMNIBOX_HEIGHT_PX: u16 = 28;
const OMNIBOX_EDIT_HEIGHT_PX: u32 = 22;

/// Corner radius for the pill-shaped omnibox (`height / 2` for full semicircular ends).
pub const OMNIBOX_RADIUS_PX: f32 = OMNIBOX_HEIGHT_PX as f32 / 2.0;

/// Corner radius for `32x32` icon hover pills.
pub const ICON_BUTTON_RADIUS_PX: f32 = 6.0;

/// Width reserved on the right edge of Row 1 for tab-list chevron and min/max/close buttons.
pub const RIGHT_CONTROLS_WIDTH_PX: u32 =
    CAPTION_BTN_WIDTH_PX * 2 + CLOSE_BTN_WIDTH_PX + 4 + ICON_BTN_SIZE_PX;

/// Width of each caption control button (`Minimize`, `Maximize`).
const CAPTION_BTN_WIDTH_PX: u32 = 48;

/// Width of the caption `Close` button.
const CLOSE_BTN_WIDTH_PX: u32 = 48;

/// Size of standard square icon buttons (`32x32`).
pub const ICON_BTN_SIZE_PX: u32 = 32;

/// Axis-aligned integer rectangle in chrome coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RectPx {
    /// Left coordinate in pixels.
    pub x1: u32,
    /// Top coordinate in pixels.
    pub y1: u32,
    /// Exclusive right coordinate in pixels.
    pub x2: u32,
    /// Exclusive bottom coordinate in pixels.
    pub y2: u32,
}

impl RectPx {
    /// Constructs a [`RectPx`] from `(x1, y1, x2, y2)`.
    pub const fn new(x1: u32, y1: u32, x2: u32, y2: u32) -> Self {
        Self { x1, y1, x2, y2 }
    }

    /// Returns `true` when `(x, y)` falls inside `[x1, x2) x [y1, y2)`.
    pub const fn contains(self, x: u32, y: u32) -> bool {
        x >= self.x1 && x < self.x2 && y >= self.y1 && y < self.y2
    }

    /// Width in pixels.
    pub const fn width(self) -> u32 {
        self.x2.saturating_sub(self.x1)
    }

    /// Height in pixels.
    pub const fn height(self) -> u32 {
        self.y2.saturating_sub(self.y1)
    }

    /// Horizontal center in pixels.
    pub const fn center_x(self) -> u32 {
        self.x1.saturating_add(self.width() / 2)
    }

    /// Vertical center in pixels.
    pub const fn center_y(self) -> u32 {
        self.y1.saturating_add(self.height() / 2)
    }
}

/// Positioned bookmark chip in Row 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BookmarkChipSlot {
    /// Index into `NativeHomeModel::pinned_tiles`.
    pub tile_index: usize,
    /// Chip bounding box.
    pub rect: RectPx,
}

/// Complete responsive geometry for Rows 1, 2, and 3 at a given viewport width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromeGeometry {
    /// Viewport width in pixels.
    pub width_px: u32,
    /// Total chrome height (`72` or `98` px).
    pub total_height_px: u32,
    /// Tab search / open-tabs chevron button (`⌄`).
    pub tab_list_btn: RectPx,
    /// Window Minimize button (`—`).
    pub min_btn: RectPx,
    /// Window Maximize / Restore button (`❐`).
    pub max_btn: RectPx,
    /// Window Close button (`✕`).
    pub close_btn: RectPx,
    /// Toolbar Back button (`<`).
    pub back_btn: RectPx,
    /// Toolbar Forward button (`>`).
    pub forward_btn: RectPx,
    /// Toolbar Reload / Stop button (`↻` / `✕`).
    pub reload_btn: RectPx,
    /// Toolbar Bookmark Star button (`☆` / `★`).
    pub bookmark_star_btn: RectPx,
    /// Outer omnibox pill rectangle.
    pub omnibox_rect: RectPx,
    /// Inner left status/search icon slot inside the omnibox.
    pub omnibox_left_icon_rect: RectPx,
    /// Inner text `EDIT` control bounds inside the omnibox.
    pub omnibox_edit_rect: RectPx,
    /// Toolbar Downloads / Tasks button.
    pub downloads_btn: RectPx,
    /// Toolbar Hamburger menu (`≡`) button.
    pub menu_btn: RectPx,
}

impl ChromeGeometry {
    /// Computes deterministic chrome geometry for `width_px` and `show_bookmarks_bar`.
    pub fn compute(width_px: u32, show_bookmarks_bar: bool) -> Self {
        let total_height_px = if show_bookmarks_bar {
            CHROME_STRIP_HEIGHT_PX + BOOKMARKS_BAR_HEIGHT_PX
        } else {
            CHROME_STRIP_HEIGHT_PX
        };

        // Row 1 right controls (anchored right-to-left).
        let close_x1 = width_px.saturating_sub(CLOSE_BTN_WIDTH_PX);
        let max_x1 = close_x1.saturating_sub(CAPTION_BTN_WIDTH_PX);
        let min_x1 = max_x1.saturating_sub(CAPTION_BTN_WIDTH_PX);
        let chev_x2 = min_x1.saturating_sub(4);
        let chev_x1 = chev_x2.saturating_sub(ICON_BTN_SIZE_PX);

        let close_btn = RectPx::new(close_x1, 0, width_px, TAB_STRIP_ROW_HEIGHT_PX);
        let max_btn = RectPx::new(max_x1, 0, close_x1, TAB_STRIP_ROW_HEIGHT_PX);
        let min_btn = RectPx::new(min_x1, 0, max_x1, TAB_STRIP_ROW_HEIGHT_PX);
        let tab_list_btn = RectPx::new(chev_x1, 2, chev_x2, TAB_STRIP_ROW_HEIGHT_PX - 2);

        // Row 2 left navigation controls (centered in `38..72` with equal 4 px top/bottom gaps).
        let btn_y1 = TAB_STRIP_ROW_HEIGHT_PX + 4;
        let btn_y2 = btn_y1 + 26;
        let nav_button = |column| {
            let x = 8 + column * (ICON_BTN_SIZE_PX + 4);
            RectPx::new(x, btn_y1, x + ICON_BTN_SIZE_PX, btn_y2)
        };
        let back_btn = nav_button(0_u32);
        let forward_btn = nav_button(1);
        let reload_btn = nav_button(2);
        let bookmark_star_btn = nav_button(3);

        // Row 2 right utility cluster.
        let menu_x2 = width_px.saturating_sub(8);
        let menu_x1 = menu_x2.saturating_sub(ICON_BTN_SIZE_PX);
        let dl_x2 = menu_x1.saturating_sub(4);
        let dl_x1 = dl_x2.saturating_sub(ICON_BTN_SIZE_PX);

        let menu_btn = RectPx::new(menu_x1, btn_y1, menu_x2, btn_y2);
        let downloads_btn = RectPx::new(dl_x1, btn_y1, dl_x2, btn_y2);

        // Row 2 center omnibox (pill-shaped, flex-grow between star and right utility cluster).
        let omnibox_x1 = (bookmark_star_btn.x2 + 6).min(dl_x1.saturating_sub(68));
        let omnibox_x2 = dl_x1.saturating_sub(8).max(omnibox_x1.saturating_add(64));
        let omnibox_height = u32::from(OMNIBOX_HEIGHT_PX);
        let pill_top = TAB_STRIP_ROW_HEIGHT_PX + (TOOLBAR_ROW_HEIGHT_PX - omnibox_height) / 2;
        let pill_bottom = pill_top + omnibox_height;
        let omnibox_rect = RectPx::new(omnibox_x1, pill_top, omnibox_x2, pill_bottom);
        let omnibox_left_icon_rect = RectPx::new(
            omnibox_x1.saturating_add(4),
            pill_top,
            omnibox_x1.saturating_add(34).min(omnibox_x2),
            pill_bottom,
        );
        let edit_x1 = omnibox_left_icon_rect.x2.saturating_add(2);
        let edit_x2 = omnibox_x2.saturating_sub(14);
        let edit_top = omnibox_rect.center_y() - OMNIBOX_EDIT_HEIGHT_PX / 2;
        let omnibox_edit_rect = RectPx::new(
            edit_x1,
            edit_top,
            edit_x2,
            edit_top + OMNIBOX_EDIT_HEIGHT_PX,
        );

        Self {
            width_px,
            total_height_px,
            tab_list_btn,
            min_btn,
            max_btn,
            close_btn,
            back_btn,
            forward_btn,
            reload_btn,
            bookmark_star_btn,
            omnibox_rect,
            omnibox_left_icon_rect,
            omnibox_edit_rect,
            downloads_btn,
            menu_btn,
        }
    }

    /// Computes visible Row 3 bookmark chip rectangles within `width_px`.
    pub fn bookmark_chips(&self, tiles: &[BookmarkTile]) -> Vec<BookmarkChipSlot> {
        let max_right = self.width_px.saturating_sub(10);
        let mut cursor_x = 10;
        let mut out = Vec::with_capacity(tiles.len().min(12));

        for (idx, tile) in tiles.iter().enumerate() {
            if cursor_x >= max_right {
                break;
            }
            let char_count = u32::try_from(tile.title.chars().count()).unwrap_or(20);
            let est_width = char_count.saturating_mul(7).saturating_add(34);
            let chip_w = est_width.clamp(72, 164);
            let chip_x2 = cursor_x.saturating_add(chip_w).min(max_right);
            if chip_x2.saturating_sub(cursor_x) < 44 {
                break;
            }
            out.push(BookmarkChipSlot {
                tile_index: idx,
                rect: RectPx::new(cursor_x, 75, chip_x2, 103),
            });
            cursor_x = chip_x2.saturating_add(4);
        }
        out
    }
}
