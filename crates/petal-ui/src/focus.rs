//! Keyboard traversal for the native chrome and the active web view.

/// One native chrome control or the handoff point to Chromium.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusTarget {
    /// Tab strip.
    Tabs,
    /// Address field.
    #[default]
    Address,
    /// Visible bookmarks row.
    Bookmarks,
    /// Active Chromium `WebContents`.
    Web,
}

/// Focus-navigation keys handled by the chrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusKey {
    /// Tab.
    Forward,
    /// Shift+Tab.
    Backward,
    /// F6 or Shift+F6, which switches panes.
    Pane,
}

/// Focus movement produced by the native ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FocusMove {
    /// Destination of the movement.
    pub target: FocusTarget,
    /// For the web destination, select the first (false) or last (true) DOM stop.
    /// None restores ordinary pane focus.
    pub web_traversal: Option<bool>,
}

/// Small native focus state. It remains available without an accessibility tree.
#[derive(Debug, Clone, Copy, Default)]
pub struct FocusRing {
    target: FocusTarget,
    bookmarks: bool,
    web: bool,
}

impl FocusRing {
    /// Reconcile the ring with the current chrome and active surface.
    pub fn configure(&mut self, bookmarks: bool, web: bool) {
        self.bookmarks = bookmarks;
        self.web = web;
        if !self.contains(self.target) {
            self.target = FocusTarget::Address;
        }
    }

    /// Current native or web focus target.
    pub const fn target(self) -> FocusTarget {
        self.target
    }

    /// Whether a focusable control or pane is available.
    pub const fn contains(self, target: FocusTarget) -> bool {
        match target {
            FocusTarget::Tabs | FocusTarget::Address => true,
            FocusTarget::Bookmarks => self.bookmarks,
            FocusTarget::Web => self.web,
        }
    }

    /// Focus a specific available control after a click or platform AT action.
    pub fn focus(&mut self, target: FocusTarget) -> Option<FocusMove> {
        if !self.contains(target) {
            return None;
        }
        self.target = target;
        Some(FocusMove {
            target,
            web_traversal: None,
        })
    }

    /// Process a chrome accelerator. Tab within a web page is left to Chromium.
    pub fn navigate(&mut self, key: FocusKey) -> Option<FocusMove> {
        if key == FocusKey::Pane {
            let destination = if self.web && self.target != FocusTarget::Web {
                FocusTarget::Web
            } else {
                FocusTarget::Address
            };
            return self.focus(destination);
        }
        if self.target == FocusTarget::Web {
            return None;
        }
        let reverse = key == FocusKey::Backward;
        let last_chrome = self.last_chrome();
        let target = match (self.target, reverse) {
            (FocusTarget::Tabs, false) | (FocusTarget::Bookmarks, true) => FocusTarget::Address,
            (FocusTarget::Address, true) => FocusTarget::Tabs,
            (FocusTarget::Address, false) if self.bookmarks => FocusTarget::Bookmarks,
            (_, _) if self.web => FocusTarget::Web,
            (_, true) => last_chrome,
            (_, false) => FocusTarget::Tabs,
        };
        self.target = target;
        Some(FocusMove {
            target,
            web_traversal: (target == FocusTarget::Web).then_some(reverse),
        })
    }

    /// Take focus when Chromium reaches the beginning or end of the DOM order.
    pub fn return_from_web(&mut self, reverse: bool) -> FocusMove {
        self.target = if reverse {
            self.last_chrome()
        } else {
            FocusTarget::Tabs
        };
        FocusMove {
            target: self.target,
            web_traversal: None,
        }
    }

    fn last_chrome(self) -> FocusTarget {
        if self.bookmarks {
            FocusTarget::Bookmarks
        } else {
            FocusTarget::Address
        }
    }
}

impl FocusMove {
    pub(crate) fn enqueue(
        self,
        web_tab: Option<petal_core::TabId>,
        commands: &mut std::collections::VecDeque<crate::UiCommand>,
    ) {
        use crate::UiCommand;

        match self.target {
            FocusTarget::Address => commands.push_back(UiCommand::FocusAddressBar),
            FocusTarget::Web => {
                if let Some(tab) = web_tab {
                    commands.push_back(UiCommand::FocusWebContent {
                        tab,
                        reverse: self.web_traversal,
                    });
                }
            }
            FocusTarget::Tabs | FocusTarget::Bookmarks => {}
        }
    }
}
