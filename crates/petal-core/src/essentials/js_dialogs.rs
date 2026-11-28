//! Section `5B.7`: Non-blocking tab-scoped JS dialog queue with flood suppression.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::TabId;
use crate::essentials::{EssentialError, EssentialEvent};

/// Time window (`3_000 ms`) within which consecutive dialogs trigger flood suppression.
pub const DIALOG_FLOOD_WINDOW_MS: u64 = 3_000;

/// Minimum number of dialogs from the same origin within [`DIALOG_FLOOD_WINDOW_MS`] to offer suppression.
pub const DIALOG_FLOOD_THRESHOLD: usize = 2;

/// User-facing checkbox prompt shown when an origin floods JS dialogs.
pub const SUPPRESS_DIALOGS_OFFER_TEXT: &str = "Block additional dialogs from this origin";

/// Monotonic identifier for a queued JavaScript dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JsDialogId(pub u64);

/// JavaScript modal dialog variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsDialogKind {
    /// `window.alert(message)`.
    Alert,
    /// `window.confirm(message)`.
    Confirm,
    /// `window.prompt(message, default_text)`.
    Prompt {
        /// Initial input value supplied by the page.
        default_text: String,
    },
}

/// Queued JavaScript dialog request scoped to a single tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsDialogRequest {
    /// Unique dialog identifier.
    pub id: JsDialogId,
    /// Owning tab identifier.
    pub tab_id: TabId,
    /// Serialized origin that opened the dialog.
    pub origin: String,
    /// Dialog variant (`Alert`, `Confirm`, or `Prompt`).
    pub kind: JsDialogKind,
    /// Message text displayed to the user.
    pub message: String,
    /// Timestamp (`ms`) when the dialog was enqueued.
    pub created_at_ms: u64,
    /// Whether the UI should display [`SUPPRESS_DIALOGS_OFFER_TEXT`].
    pub offer_suppress_origin: bool,
}

/// User resolution for a queued JavaScript dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsDialogOutcome {
    /// User accepted the dialog, optionally providing prompt text.
    Accepted(Option<String>),
    /// User cancelled or dismissed the dialog.
    Dismissed,
    /// User dismissed the dialog and opted to suppress future dialogs from this origin.
    SuppressedByUser,
}

/// Result of attempting to enqueue a JavaScript dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueDialogResult {
    /// Dialog was appended to the tab's queue.
    Queued(JsDialogRequest),
    /// Dialog was silently dropped because its `(tab_id, origin)` is suppressed.
    AutoSuppressed,
}

/// Strictly per-tab JavaScript dialog queue that never blocks browser chrome or other tabs.
#[derive(Debug, Default)]
pub struct TabScopedJsDialogQueue {
    queues: BTreeMap<TabId, VecDeque<JsDialogRequest>>,
    suppressed_origins: BTreeMap<TabId, BTreeSet<String>>,
    recent_timestamps: BTreeMap<(TabId, String), VecDeque<u64>>,
    next_id: u64,
}

impl TabScopedJsDialogQueue {
    /// Creates an empty [`TabScopedJsDialogQueue`].
    pub fn new() -> Self {
        Self {
            queues: BTreeMap::new(),
            suppressed_origins: BTreeMap::new(),
            recent_timestamps: BTreeMap::new(),
            next_id: 1,
        }
    }

    /// Returns `false`: per-tab JS dialogs never block browser chrome.
    pub const fn is_chrome_blocked(&self) -> bool {
        false
    }

    /// Returns `true` only if `tab_id` itself currently has one or more queued dialogs.
    pub fn is_tab_blocked(&self, tab_id: TabId) -> bool {
        self.queues
            .get(&tab_id)
            .is_some_and(|queue| !queue.is_empty())
    }

    /// Returns `true` if `origin` is currently suppressed in `tab_id`.
    pub fn is_origin_suppressed(&self, tab_id: TabId, origin: &str) -> bool {
        self.suppressed_origins
            .get(&tab_id)
            .is_some_and(|origins| origins.contains(origin))
    }

    /// Suppresses `origin` in `tab_id`, purging any queued dialogs from that origin.
    pub fn suppress_origin(&mut self, tab_id: TabId, origin: &str) -> EssentialEvent {
        self.suppressed_origins
            .entry(tab_id)
            .or_default()
            .insert(origin.to_string());

        if let Some(queue) = self.queues.get_mut(&tab_id) {
            queue.retain(|req| req.origin != origin);
        }

        EssentialEvent::DialogSuppressed {
            tab_id,
            origin: origin.to_string(),
        }
    }

    /// Enqueues a JS dialog for `tab_id`, or auto-suppresses it if `origin` was blocked.
    pub fn enqueue(
        &mut self,
        tab_id: TabId,
        origin: impl Into<String>,
        kind: JsDialogKind,
        message: impl Into<String>,
        now_ms: u64,
    ) -> EnqueueDialogResult {
        let origin = origin.into();
        if self.is_origin_suppressed(tab_id, &origin) {
            return EnqueueDialogResult::AutoSuppressed;
        }

        let timestamps = self
            .recent_timestamps
            .entry((tab_id, origin.clone()))
            .or_default();
        while let Some(&front_ms) = timestamps.front() {
            if now_ms.saturating_sub(front_ms) > DIALOG_FLOOD_WINDOW_MS {
                timestamps.pop_front();
            } else {
                break;
            }
        }
        timestamps.push_back(now_ms);
        let offer_suppress_origin = timestamps.len() >= DIALOG_FLOOD_THRESHOLD;

        let id = JsDialogId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);

        let request = JsDialogRequest {
            id,
            tab_id,
            origin,
            kind,
            message: message.into(),
            created_at_ms: now_ms,
            offer_suppress_origin,
        };

        self.queues
            .entry(tab_id)
            .or_default()
            .push_back(request.clone());

        EnqueueDialogResult::Queued(request)
    }

    /// Returns a reference to the frontmost pending dialog in `tab_id`, if any.
    pub fn peek_front(&self, tab_id: TabId) -> Option<&JsDialogRequest> {
        self.queues.get(&tab_id).and_then(VecDeque::front)
    }

    /// Resolves and removes the frontmost pending dialog in `tab_id`.
    #[allow(clippy::needless_pass_by_value)]
    pub fn resolve_front(
        &mut self,
        tab_id: TabId,
        outcome: JsDialogOutcome,
    ) -> Result<JsDialogRequest, EssentialError> {
        let req = self
            .queues
            .get_mut(&tab_id)
            .and_then(VecDeque::pop_front)
            .ok_or_else(|| {
                EssentialError::NotFound(format!("no pending JS dialog for tab {}", tab_id.get()))
            })?;

        if matches!(outcome, JsDialogOutcome::SuppressedByUser) {
            let _ = self.suppress_origin(tab_id, &req.origin);
        }

        Ok(req)
    }

    /// Returns the number of pending dialogs queued for `tab_id`.
    pub fn pending_count(&self, tab_id: TabId) -> usize {
        self.queues.get(&tab_id).map_or(0, VecDeque::len)
    }

    /// Clears all queued dialogs, flood history, and suppression state for `tab_id`.
    pub fn clear_tab(&mut self, tab_id: TabId) {
        self.queues.remove(&tab_id);
        self.suppressed_origins.remove(&tab_id);
        self.recent_timestamps.retain(|(tid, _), _| *tid != tab_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_tab_isolation_never_blocks_chrome_or_other_tabs() {
        let mut queue = TabScopedJsDialogQueue::new();
        let tab1 = TabId::new(1);
        let tab2 = TabId::new(2);

        assert!(!queue.is_chrome_blocked());
        assert!(!queue.is_tab_blocked(tab1));
        assert!(!queue.is_tab_blocked(tab2));

        let res = queue.enqueue(
            tab1,
            "https://example.com",
            JsDialogKind::Alert,
            "hi",
            1_000,
        );
        assert!(matches!(res, EnqueueDialogResult::Queued(_)));

        assert!(!queue.is_chrome_blocked());
        assert!(queue.is_tab_blocked(tab1));
        assert!(!queue.is_tab_blocked(tab2));
        assert_eq!(queue.pending_count(tab1), 1);
        assert_eq!(queue.pending_count(tab2), 0);
    }

    #[test]
    fn flood_detection_offers_suppression_within_window() {
        let mut queue = TabScopedJsDialogQueue::new();
        let tab = TabId::new(1);

        let first = match queue.enqueue(
            tab,
            "https://flood.test",
            JsDialogKind::Alert,
            "loop 1",
            1_000,
        ) {
            EnqueueDialogResult::Queued(req) => req,
            EnqueueDialogResult::AutoSuppressed => panic!("first dialog should queue"),
        };
        assert!(!first.offer_suppress_origin);

        let second = match queue.enqueue(
            tab,
            "https://flood.test",
            JsDialogKind::Alert,
            "loop 2",
            2_500,
        ) {
            EnqueueDialogResult::Queued(req) => req,
            EnqueueDialogResult::AutoSuppressed => panic!("second dialog should queue"),
        };
        assert!(second.offer_suppress_origin);
        assert_eq!(
            SUPPRESS_DIALOGS_OFFER_TEXT,
            "Block additional dialogs from this origin"
        );
    }

    #[test]
    fn suppressing_origin_defeats_while_true_alert_flood() {
        let mut queue = TabScopedJsDialogQueue::new();
        let tab = TabId::new(1);

        let _ = queue.enqueue(tab, "https://evil.test", JsDialogKind::Alert, "1", 100);
        let _ = queue.enqueue(tab, "https://evil.test", JsDialogKind::Alert, "2", 200);
        let _ = queue.enqueue(
            tab,
            "https://other.test",
            JsDialogKind::Confirm,
            "keep me",
            250,
        );
        assert_eq!(queue.pending_count(tab), 3);

        let resolved = queue
            .resolve_front(tab, JsDialogOutcome::SuppressedByUser)
            .expect("front dialog should exist");
        assert_eq!(resolved.origin, "https://evil.test");
        assert_eq!(queue.pending_count(tab), 1);
        assert_eq!(
            queue.peek_front(tab).map(|r| r.origin.as_str()),
            Some("https://other.test")
        );

        let flooded = queue.enqueue(tab, "https://evil.test", JsDialogKind::Alert, "3", 300);
        assert_eq!(flooded, EnqueueDialogResult::AutoSuppressed);
        assert_eq!(queue.pending_count(tab), 1);
    }

    #[test]
    fn suppress_origin_returns_event_and_clear_tab_resets_state() {
        let mut queue = TabScopedJsDialogQueue::new();
        let tab = TabId::new(42);

        let _ = queue.enqueue(
            tab,
            "https://site.test",
            JsDialogKind::Prompt {
                default_text: "abc".to_string(),
            },
            "enter",
            500,
        );
        let event = queue.suppress_origin(tab, "https://site.test");
        assert_eq!(
            event,
            EssentialEvent::DialogSuppressed {
                tab_id: tab,
                origin: "https://site.test".to_string(),
            }
        );
        assert!(!queue.is_tab_blocked(tab));

        queue.clear_tab(tab);
        let after_clear =
            queue.enqueue(tab, "https://site.test", JsDialogKind::Alert, "fresh", 600);
        assert!(matches!(after_clear, EnqueueDialogResult::Queued(_)));
        assert!(
            queue
                .resolve_front(TabId::new(999), JsDialogOutcome::Dismissed)
                .is_err()
        );
    }
}
