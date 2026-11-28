//! User-triggered `< 12 KB` zero-runtime `Reader` mode `DOM` simplification bundle.

use std::collections::HashSet;

use crate::engine::TabId;
use crate::essentials::{EssentialCommand, EssentialError};

/// Maximum allowed combined byte size (`12 KB`) for the static `Reader` mode script and `CSS`.
pub const READER_MODE_MAX_BUNDLE_BYTES: usize = 12 * 1024;

/// Static zero-runtime `DOM` simplification script for `Reader` mode.
///
/// Extracts `article`, `main`, or the largest text container, strips navigation, sidebars,
/// footers, scripts, iframes, and ad clutter, and renders a clean semantic container inside
/// the existing tab without spawning any additional renderer or network requests.
pub const READER_MODE_SCRIPT: &str = r#"(function(){
  if (document.getElementById('petal-reader-root')) { return; }
  var clutter = 'nav,aside,footer,script,noscript,iframe,style,svg,[role="banner"],[role="navigation"],[role="complementary"],.ad,.ads,.advertisement,[class*="ad-"],[id*="ad-"],ins.adsbygoogle';
  var clone = document.body ? document.body.cloneNode(true) : null;
  if (!clone) { return; }
  clone.querySelectorAll(clutter).forEach(function(n){ n.remove(); });
  var candidate = clone.querySelector('article') || clone.querySelector('main');
  if (!candidate) {
    var best = clone;
    var bestLen = 0;
    clone.querySelectorAll('section,div').forEach(function(el){
      var len = (el.textContent || '').trim().length;
      if (len > bestLen) { bestLen = len; best = el; }
    });
    candidate = best;
  }
  var root = document.createElement('main');
  root.id = 'petal-reader-root';
  var heading = document.createElement('h1');
  heading.textContent = document.title || '';
  var article = document.createElement('article');
  article.innerHTML = candidate ? candidate.innerHTML : '';
  root.appendChild(heading);
  root.appendChild(article);
  document.body.innerHTML = '';
  document.body.appendChild(root);
})();"#;

/// Static typography stylesheet for `Reader` mode.
pub const READER_MODE_CSS: &str = r#"#petal-reader-root {
  max-width: 68ch;
  margin: 2.5rem auto;
  padding: 0 1.25rem 4rem;
  font-family: Georgia, "Times New Roman", serif;
  font-size: 1.125rem;
  line-height: 1.7;
  color: #1f2328;
  background: #fdfcf9;
}
#petal-reader-root h1 {
  font-family: system-ui, -apple-system, sans-serif;
  font-size: 1.9rem;
  line-height: 1.25;
  margin-bottom: 1.5rem;
}
#petal-reader-root img { max-width: 100%; height: auto; }
@media (prefers-color-scheme: dark) {
  body { background: #16181c; }
  #petal-reader-root { color: #e6edf3; background: #16181c; }
}"#;

/// Bundled static `Reader` mode `DOM` simplification script and typography stylesheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReaderModeBundle {
    /// Static `DOM` simplification script.
    pub script: &'static str,
    /// Static typography `CSS` stylesheet.
    pub stylesheet: &'static str,
    /// Combined byte length of `script` and `stylesheet`.
    pub total_bytes: usize,
}

/// Controller tracking per-tab `Reader` mode activation and enforcing user-triggered policy.
#[derive(Debug, Default)]
pub struct ReaderModeExtractor {
    active_tabs: HashSet<TabId>,
}

impl ReaderModeExtractor {
    /// Creates a new [`ReaderModeExtractor`] with no active tabs.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the static `< 12 KB` [`ReaderModeBundle`].
    pub const fn bundle() -> ReaderModeBundle {
        let total_bytes = READER_MODE_SCRIPT.len() + READER_MODE_CSS.len();
        ReaderModeBundle {
            script: READER_MODE_SCRIPT,
            stylesheet: READER_MODE_CSS,
            total_bytes,
        }
    }

    /// Toggles `Reader` mode for `tab_id` only when `user_initiated` is `true`.
    ///
    /// Returns `Ok(Some(bundle))` when activated, `Ok(None)` when deactivated, or
    /// `Err(EssentialError::BlockedByPolicy)` when called automatically (`!user_initiated`).
    pub fn request_toggle(
        &mut self,
        tab_id: TabId,
        user_initiated: bool,
    ) -> Result<Option<ReaderModeBundle>, EssentialError> {
        if !user_initiated {
            return Err(EssentialError::BlockedByPolicy(
                "Reader mode can only be activated by explicit user action".to_owned(),
            ));
        }

        if self.active_tabs.remove(&tab_id) {
            Ok(None)
        } else {
            self.active_tabs.insert(tab_id);
            Ok(Some(Self::bundle()))
        }
    }

    /// Returns `true` if `Reader` mode is currently active on `tab_id`.
    pub fn is_active(&self, tab_id: TabId) -> bool {
        self.active_tabs.contains(&tab_id)
    }

    /// Clears `Reader` mode state when `tab_id` closes or navigates away.
    pub fn clear_tab(&mut self, tab_id: TabId) {
        self.active_tabs.remove(&tab_id);
    }

    /// Builds an [`EssentialCommand::InjectReaderMode`] command for `tab_id`.
    pub const fn build_inject_command(tab_id: TabId) -> EssentialCommand {
        EssentialCommand::InjectReaderMode { tab_id }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_stays_strictly_under_12_kb_budget() {
        let bundle = ReaderModeExtractor::bundle();
        assert_eq!(
            bundle.total_bytes,
            READER_MODE_SCRIPT.len() + READER_MODE_CSS.len()
        );
        assert!(bundle.total_bytes < READER_MODE_MAX_BUNDLE_BYTES);
        assert!(bundle.script.contains("article"));
        assert!(bundle.script.contains("petal-reader-root"));
        assert!(bundle.stylesheet.contains("#petal-reader-root"));
    }

    #[test]
    fn automatic_activation_is_blocked_by_policy() {
        let mut extractor = ReaderModeExtractor::new();
        let tab = TabId::new(1);

        let err = extractor
            .request_toggle(tab, false)
            .expect_err("automatic Reader mode activation must be blocked");
        assert!(matches!(err, EssentialError::BlockedByPolicy(_)));
        assert!(!extractor.is_active(tab));
    }

    #[test]
    fn user_click_toggles_and_clear_tab_resets_state() {
        let mut extractor = ReaderModeExtractor::new();
        let tab = TabId::new(42);

        let activated = extractor
            .request_toggle(tab, true)
            .expect("user-initiated toggle should succeed");
        assert!(activated.is_some());
        assert!(extractor.is_active(tab));

        let deactivated = extractor
            .request_toggle(tab, true)
            .expect("second user-initiated toggle should deactivate");
        assert!(deactivated.is_none());
        assert!(!extractor.is_active(tab));

        let _ = extractor.request_toggle(tab, true).expect("re-activate");
        assert!(extractor.is_active(tab));
        extractor.clear_tab(tab);
        assert!(!extractor.is_active(tab));
    }

    #[test]
    fn build_inject_command_targets_expected_tab() {
        let cmd = ReaderModeExtractor::build_inject_command(TabId::new(7));
        assert_eq!(
            cmd,
            EssentialCommand::InjectReaderMode {
                tab_id: TabId::new(7)
            }
        );
    }
}
