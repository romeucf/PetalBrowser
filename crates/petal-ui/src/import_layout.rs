//! Pure-Rust responsive layout and hit-testing for the native zero-renderer
//! Import Passwords & Logins surface (`petal://import`).

#![forbid(unsafe_code)]

use crate::native_home::NativeHomeModel;
use crate::theme::RectPx;

/// Hit target inside the native Import Passwords & Logins view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportPageHit {
    /// Rescan installed browsers button.
    RescanBrowsers,
    /// Select a detected browser card at the given index.
    BrowserCard(usize),
    /// Primary CTA button to import from the selected browser.
    ImportSelectedBrowser(usize),
    /// Secondary button to import from a local CSV file.
    ImportCsv,
    /// Toggle revealing/masking saved passwords.
    ToggleRevealPasswords,
    /// Clear all saved/imported passwords.
    ClearAllPasswords,
    /// Delete a specific saved password row by database ID.
    DeletePassword(i64),
}

/// Computed logical coordinates for every interactive element on the Import Passwords page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportPageLayout {
    /// Centered container left coordinate.
    pub left: u32,
    /// Centered container right coordinate.
    pub right: u32,
    /// Centered container width.
    pub content_w: u32,
    /// Welcome hero banner card rectangle.
    pub hero_rect: RectPx,
    /// `"Rescan"` button inside the hero header.
    pub rescan_btn: RectPx,
    /// Optional status/feedback banner below the hero card.
    pub feedback_rect: Option<RectPx>,
    /// Section heading Y coordinate for detected browsers.
    pub browsers_heading_y: u32,
    /// Detected browser cards: `(browser_index, card_rect)`.
    pub browser_cards: Vec<(usize, RectPx)>,
    /// Empty-state card when zero browsers are detected.
    pub empty_browsers_rect: Option<RectPx>,
    /// Primary `"Import from ..."` CTA pill button.
    pub import_btn: RectPx,
    /// Whether `import_btn` is actionable (a browser is selected).
    pub import_btn_enabled: bool,
    /// Secondary `"Import from CSV File..."` button.
    pub csv_btn: RectPx,
    /// Saved passwords section header Y coordinate.
    pub saved_heading_y: u32,
    /// `"Show / Hide Passwords"` toggle pill button.
    pub toggle_reveal_btn: RectPx,
    /// `"Clear All"` button (present when saved passwords exist).
    pub clear_btn: Option<RectPx>,
    /// Saved password rows: `(password_id, row_rect, delete_btn_rect)`.
    pub password_rows: Vec<(i64, RectPx, RectPx)>,
    /// Total logical height of the scrollable page content.
    pub total_content_height: u32,
}

impl ImportPageLayout {
    /// Computes deterministic unshifted document-space logical coordinates for the given
    /// viewport width, chrome top offset, and [`NativeHomeModel`].
    #[allow(clippy::too_many_lines)]
    pub fn compute(chrome_width: u32, chrome_top: u32, model: &NativeHomeModel) -> Self {
        let content_w = chrome_width.saturating_sub(64).clamp(280, 820);
        let left = chrome_width.saturating_sub(content_w) / 2;
        let right = left.saturating_add(content_w);

        let mut y = chrome_top.saturating_add(24);
        let content_start_y = y;

        // Hero welcome card (100px tall, or 136px on narrow viewports so subtitle wraps cleanly).
        let hero_h = if content_w < 540 { 136 } else { 100 };
        let hero_rect = RectPx::new(left, y, right, y.saturating_add(hero_h));
        let rescan_w = if content_w < 540 { 88_u32 } else { 104_u32 };
        let rescan_btn = RectPx::new(
            right.saturating_sub(rescan_w + 18),
            y.saturating_add(16),
            right.saturating_sub(18),
            y.saturating_add(48),
        );
        y = hero_rect.y2.saturating_add(16);

        // Optional feedback banner (tall enough for wrapped CSV / App-Bound guidance).
        let feedback_rect = if model.import_feedback.is_some() {
            let fb_h = if content_w < 540 { 92 } else { 76 };
            let rect = RectPx::new(left, y, right, y.saturating_add(fb_h));
            y = rect.y2.saturating_add(16);
            Some(rect)
        } else {
            None
        };

        // Step 1: Browser picker grid.
        let browsers_heading_y = y;
        y = y.saturating_add(28);

        let mut browser_cards = Vec::with_capacity(model.detected_browsers.len());
        let mut empty_browsers_rect = None;
        if model.detected_browsers.is_empty() {
            let empty_h = if content_w < 540 { 88 } else { 72 };
            let rect = RectPx::new(left, y, right, y.saturating_add(empty_h));
            y = rect.y2.saturating_add(16);
            empty_browsers_rect = Some(rect);
        } else {
            let cols = if content_w >= 680 {
                3_u32
            } else if content_w >= 420 {
                2_u32
            } else {
                1_u32
            };
            let gap = 12_u32;
            let total_gaps = gap.saturating_mul(cols.saturating_sub(1));
            let card_w = content_w.saturating_sub(total_gaps) / cols;
            let card_h = 84_u32;

            for idx in 0..model.detected_browsers.len() {
                let idx_u32 = u32::try_from(idx).unwrap_or(0);
                let col = idx_u32 % cols;
                let row = idx_u32 / cols;
                let cx1 = left.saturating_add(col.saturating_mul(card_w.saturating_add(gap)));
                let cx2 = if col + 1 == cols {
                    right
                } else {
                    cx1.saturating_add(card_w)
                };
                let cy1 = y.saturating_add(row.saturating_mul(card_h.saturating_add(gap)));
                let cy2 = cy1.saturating_add(card_h);
                browser_cards.push((idx, RectPx::new(cx1, cy1, cx2, cy2)));
            }

            let row_count = u32::try_from(model.detected_browsers.len())
                .unwrap_or(0)
                .div_ceil(cols);
            y = y
                .saturating_add(row_count.saturating_mul(card_h.saturating_add(gap)))
                .saturating_add(6);
        }

        // Action CTA row.
        let import_w = content_w.min(280);
        let import_btn = RectPx::new(left, y, left.saturating_add(import_w), y.saturating_add(40));
        let import_btn_enabled = model
            .selected_browser_index
            .is_some_and(|idx| idx < model.detected_browsers.len());

        let csv_w = 204_u32;
        let csv_btn = if left.saturating_add(import_w).saturating_add(12 + csv_w) <= right {
            let x1 = import_btn.x2.saturating_add(12);
            RectPx::new(x1, y, x1.saturating_add(csv_w), y.saturating_add(40))
        } else {
            let cy = import_btn.y2.saturating_add(10);
            RectPx::new(left, cy, left.saturating_add(csv_w.min(content_w)), cy + 40)
        };
        y = csv_btn.y2.saturating_add(26);

        // Saved passwords section.
        let saved_heading_y = y;
        let has_saved = !model.saved_passwords.is_empty();
        let clear_w = 88_u32;
        let reveal_w = 136_u32;
        let (toggle_reveal_btn, clear_btn) = if content_w < 440 {
            let btn_y1 = y.saturating_add(30);
            let btn_y2 = btn_y1.saturating_add(30);
            let reveal_rect = RectPx::new(left, btn_y1, left.saturating_add(reveal_w), btn_y2);
            let clear_rect = if has_saved {
                let cx1 = reveal_rect.x2.saturating_add(8);
                Some(RectPx::new(
                    cx1,
                    btn_y1,
                    cx1.saturating_add(clear_w).min(right),
                    btn_y2,
                ))
            } else {
                None
            };
            y = btn_y2.saturating_add(12);
            (reveal_rect, clear_rect)
        } else {
            let clear_rect = if has_saved {
                Some(RectPx::new(
                    right.saturating_sub(clear_w),
                    y.saturating_sub(2),
                    right,
                    y.saturating_add(28),
                ))
            } else {
                None
            };
            let reveal_x2 = clear_rect.map_or(right, |r| r.x1.saturating_sub(8));
            let reveal_rect = RectPx::new(
                reveal_x2.saturating_sub(reveal_w),
                y.saturating_sub(2),
                reveal_x2,
                y.saturating_add(28),
            );
            y = y.saturating_add(36);
            (reveal_rect, clear_rect)
        };

        let mut password_rows = Vec::with_capacity(model.saved_passwords.len());
        let row_h = 56_u32;
        let row_gap = 8_u32;
        for item in &model.saved_passwords {
            let row_rect = RectPx::new(left, y, right, y.saturating_add(row_h));
            let del_rect = RectPx::new(
                right.saturating_sub(36),
                y.saturating_add(12),
                right.saturating_sub(8),
                y.saturating_add(44),
            );
            password_rows.push((item.id, row_rect, del_rect));
            y = y.saturating_add(row_h + row_gap);
        }

        if has_saved {
            y = y.saturating_add(24);
        } else {
            y = y.saturating_add(68);
        }

        let total_content_height = y.saturating_sub(content_start_y).saturating_add(24);

        Self {
            left,
            right,
            content_w,
            hero_rect,
            rescan_btn,
            feedback_rect,
            browsers_heading_y,
            browser_cards,
            empty_browsers_rect,
            import_btn,
            import_btn_enabled,
            csv_btn,
            saved_heading_y,
            toggle_reveal_btn,
            clear_btn,
            password_rows,
            total_content_height,
        }
    }

    /// Hit-tests `(x, y)` in logical window coordinates against interactive elements below
    /// `chrome_top`, accounting for vertical scroll offset `scroll_y`.
    pub fn hit_test(
        &self,
        x: u32,
        y: u32,
        chrome_top: u32,
        scroll_y: u32,
        selected_browser_index: Option<usize>,
    ) -> Option<ImportPageHit> {
        if y < chrome_top {
            return None;
        }
        let doc_y = y.saturating_add(scroll_y);
        if self.rescan_btn.contains(x, doc_y) {
            return Some(ImportPageHit::RescanBrowsers);
        }
        for &(idx, rect) in &self.browser_cards {
            if rect.contains(x, doc_y) {
                return Some(ImportPageHit::BrowserCard(idx));
            }
        }
        if self.import_btn_enabled
            && self.import_btn.contains(x, doc_y)
            && let Some(idx) = selected_browser_index
        {
            return Some(ImportPageHit::ImportSelectedBrowser(idx));
        }
        if self.csv_btn.contains(x, doc_y) {
            return Some(ImportPageHit::ImportCsv);
        }
        if self.toggle_reveal_btn.contains(x, doc_y) {
            return Some(ImportPageHit::ToggleRevealPasswords);
        }
        if let Some(clear_rect) = self.clear_btn
            && clear_rect.contains(x, doc_y)
        {
            return Some(ImportPageHit::ClearAllPasswords);
        }
        for &(id, _, del_rect) in &self.password_rows {
            if del_rect.contains(x, doc_y) {
                return Some(ImportPageHit::DeletePassword(id));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_home::{BrowserKind, DetectedBrowserItem, SavedPasswordViewItem};

    #[test]
    fn computes_browser_cards_and_hit_tests_cleanly() {
        let mut model = NativeHomeModel::new();
        model.show_import_passwords_view = true;
        model.detected_browsers = vec![
            DetectedBrowserItem {
                id: "chrome:Default".to_owned(),
                name: "Google Chrome".to_owned(),
                profile_label: "Default".to_owned(),
                kind: BrowserKind::Chrome,
                accent_rgb: 0x42_85_F4,
                detected_logins_hint: Some(12),
                has_data: true,
                status_hint: "12 logins ready".to_owned(),
            },
            DetectedBrowserItem {
                id: "edge:Default".to_owned(),
                name: "Microsoft Edge".to_owned(),
                profile_label: "Default".to_owned(),
                kind: BrowserKind::Edge,
                accent_rgb: 0x00_78_D4,
                detected_logins_hint: Some(5),
                has_data: true,
                status_hint: "5 logins ready".to_owned(),
            },
        ];
        model.selected_browser_index = Some(1);
        model.saved_passwords = vec![SavedPasswordViewItem {
            id: 7,
            origin_url: "https://github.com".to_owned(),
            username: "alice".to_owned(),
            password: "secret".to_owned(),
            source_browser: "Microsoft Edge".to_owned(),
        }];

        let layout = ImportPageLayout::compute(1000, 72, &model);
        assert_eq!(layout.browser_cards.len(), 2);
        assert!(layout.import_btn_enabled);

        let card0 = layout.browser_cards[0].1;
        assert_eq!(
            layout.hit_test(card0.center_x(), card0.center_y(), 72, 0, Some(1)),
            Some(ImportPageHit::BrowserCard(0))
        );
        assert_eq!(
            layout.hit_test(
                layout.import_btn.center_x(),
                layout.import_btn.center_y(),
                72,
                0,
                Some(1)
            ),
            Some(ImportPageHit::ImportSelectedBrowser(1))
        );
        assert_eq!(
            layout.hit_test(
                layout.csv_btn.center_x(),
                layout.csv_btn.center_y(),
                72,
                0,
                Some(1)
            ),
            Some(ImportPageHit::ImportCsv)
        );
        let del = layout.password_rows[0].2;
        assert_eq!(
            layout.hit_test(del.center_x(), del.center_y(), 72, 0, Some(1)),
            Some(ImportPageHit::DeletePassword(7))
        );

        // Verify scrolled hit-testing remains exact and clicks inside chrome_top are ignored.
        let scroll_y = 80_u32;
        assert_eq!(
            layout.hit_test(
                del.center_x(),
                del.center_y() - scroll_y,
                72,
                scroll_y,
                Some(1)
            ),
            Some(ImportPageHit::DeletePassword(7))
        );
        assert_eq!(
            layout.hit_test(card0.center_x(), 40, 72, scroll_y, Some(1)),
            None
        );

        // Verify narrow viewport wraps controls cleanly without overlapping the heading.
        let narrow = ImportPageLayout::compute(344, 72, &model);
        assert!(narrow.toggle_reveal_btn.y1 >= narrow.saved_heading_y + 28);
        assert!(narrow.hero_rect.height() >= 136);
    }
}
