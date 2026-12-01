//! Section `5B.1`: Zero-network `Omnibox` with `!` bangs and local `FTS5` matching.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::NavigationTarget;
use crate::essentials::EssentialError;

const GOOGLE_SEARCH_URL_TEMPLATE: &str = "https://www.google.com/search?q={query}";

/// A single local `FTS5`-style match returned by [`OmniboxFtsProvider`].
#[derive(Debug, Clone, PartialEq)]
pub struct LocalFtsMatch {
    /// Source category of the match (e.g., `"bookmark"` or `"history"`).
    pub source_kind: String,
    /// Destination `URL` of the matched entry.
    pub url: String,
    /// Human-readable title of the matched entry.
    pub title: String,
    /// Relevance score (higher values rank first).
    pub score: f64,
}

/// Trait abstracting local `FTS5` prefix search for the zero-network `Omnibox`.
pub trait OmniboxFtsProvider {
    /// Performs a local prefix search for `query`, returning at most `limit` matches.
    fn search_prefix(&self, query: &str, limit: usize) -> Vec<LocalFtsMatch>;
}

/// In-memory `FTS5`-style prefix index for deterministic offline `Omnibox` matching.
#[derive(Debug, Clone, Default)]
pub struct InMemoryOmniboxFtsIndex {
    entries: Vec<LocalFtsMatch>,
}

impl InMemoryOmniboxFtsIndex {
    /// Creates an empty [`InMemoryOmniboxFtsIndex`].
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Inserts a local bookmark or history entry into the in-memory index.
    pub fn add_entry(
        &mut self,
        source_kind: impl Into<String>,
        url: impl Into<String>,
        title: impl Into<String>,
        score: f64,
    ) {
        self.entries.push(LocalFtsMatch {
            source_kind: source_kind.into(),
            url: url.into(),
            title: title.into(),
            score,
        });
    }

    /// Returns the number of indexed entries.
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when the index contains no entries.
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl OmniboxFtsProvider for InMemoryOmniboxFtsIndex {
    fn search_prefix(&self, query: &str, limit: usize) -> Vec<LocalFtsMatch> {
        if limit == 0 {
            return Vec::new();
        }
        let query_tokens: Vec<String> = query
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .filter(|token| !token.is_empty())
            .collect();
        if query_tokens.is_empty() {
            return Vec::new();
        }

        let mut matches: Vec<LocalFtsMatch> = self
            .entries
            .iter()
            .filter(|entry| entry_matches_all_tokens(entry, &query_tokens))
            .cloned()
            .collect();

        matches.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.url.cmp(&b.url))
                .then_with(|| a.title.cmp(&b.title))
        });
        matches.truncate(limit);
        matches
    }
}

fn entry_matches_all_tokens(entry: &LocalFtsMatch, query_tokens: &[String]) -> bool {
    let title_lower = entry.title.to_ascii_lowercase();
    let url_lower = entry.url.to_ascii_lowercase();

    query_tokens.iter().all(|token| {
        title_lower.starts_with(token)
            || url_lower.starts_with(token)
            || title_lower
                .split(|ch: char| !ch.is_alphanumeric())
                .any(|word| !word.is_empty() && word.starts_with(token))
            || url_lower
                .split(|ch: char| !ch.is_alphanumeric())
                .any(|word| !word.is_empty() && word.starts_with(token))
    })
}

/// Definition of a `!` bang search shortcut (e.g., `!w`, `!g`, `!ddg`, `!gh`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BangShortcut {
    /// Bang trigger including leading `!` (e.g., `"!w"`).
    pub trigger: String,
    /// Human-readable target engine name (e.g., `"Wikipedia"`).
    pub name: String,
    /// `URL` template containing `{query}` placeholder.
    pub url_template: String,
}

impl BangShortcut {
    /// Expands the `URL` template with a percent-encoded `raw_query`.
    pub fn expand(&self, raw_query: &str) -> String {
        let encoded = percent_encode_query(raw_query.trim());
        self.url_template.replace("{query}", &encoded)
    }
}

/// Percent-encodes `raw` for safe inclusion in a search `URL` query parameter (`RFC 3986` unreserved bytes preserved).
pub fn percent_encode_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        if matches!(
            byte,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~'
        ) {
            out.push(char::from(*byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Classification of an [`OmniboxSuggestion`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OmniboxSuggestionKind {
    /// Expanded `!` bang search shortcut.
    BangSearch {
        /// Matched bang trigger (e.g., `"!w"`).
        trigger: String,
        /// Target search provider name (e.g., `"Wikipedia"`).
        name: String,
    },
    /// Direct `URL`, upgraded bare domain, or `petal://` native surface.
    DirectUrl,
    /// Local `FTS5` bookmark match.
    LocalBookmark,
    /// Local `FTS5` history match.
    LocalHistory,
    /// Default search engine query fallback.
    DefaultSearch,
}

/// A single ranked suggestion produced by [`OmniboxEngine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OmniboxSuggestion {
    /// Suggestion category.
    pub kind: OmniboxSuggestionKind,
    /// Text displayed in the `Omnibox` dropdown.
    pub display_text: String,
    /// Resolved destination `URL` or `petal://` target string.
    pub target_url: String,
    /// Zero-based rank order (`0` is highest).
    pub rank: usize,
}

/// Complete offline resolution result returned by [`OmniboxEngine::query`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OmniboxResolution {
    /// Primary navigation destination if the user presses Enter immediately.
    pub primary_target: NavigationTarget,
    /// Ordered local suggestions capped to the requested limit.
    pub suggestions: Vec<OmniboxSuggestion>,
    /// Number of network requests issued during resolution (always `0`).
    pub network_requests_made: u64,
}

/// Zero-network `Omnibox` resolver supporting `!` bangs, bare-domain `HTTPS` upgrades, and local `FTS5` search.
#[derive(Debug, Clone)]
pub struct OmniboxEngine<P: OmniboxFtsProvider = InMemoryOmniboxFtsIndex> {
    provider: P,
    default_search_template: String,
    bangs: BTreeMap<String, BangShortcut>,
}

impl<P: OmniboxFtsProvider> OmniboxEngine<P> {
    /// Creates a new [`OmniboxEngine`] backed by `provider` and built-in `!` bang shortcuts.
    pub fn new(provider: P) -> Self {
        let mut engine = Self {
            provider,
            default_search_template: GOOGLE_SEARCH_URL_TEMPLATE.to_owned(),
            bangs: BTreeMap::new(),
        };
        for shortcut in builtin_bangs() {
            engine
                .bangs
                .insert(shortcut.trigger.to_ascii_lowercase(), shortcut);
        }
        engine
    }

    /// Overrides the default search `URL` template (must contain `{query}`).
    #[must_use]
    pub fn with_default_search_template(mut self, template: impl Into<String>) -> Self {
        self.default_search_template = template.into();
        self
    }

    /// Registers or replaces a `!` bang shortcut.
    pub fn register_bang(&mut self, mut shortcut: BangShortcut) -> Result<(), EssentialError> {
        let trimmed_trigger = shortcut.trigger.trim();
        if trimmed_trigger.is_empty() {
            return Err(EssentialError::InvalidArgument(
                "bang trigger cannot be empty".to_owned(),
            ));
        }
        if !shortcut.url_template.contains("{query}") {
            return Err(EssentialError::InvalidArgument(
                "bang url_template must contain {query}".to_owned(),
            ));
        }
        let normalized_trigger = if trimmed_trigger.starts_with('!') {
            trimmed_trigger.to_owned()
        } else {
            format!("!{trimmed_trigger}")
        };
        shortcut.trigger = normalized_trigger;
        let key = shortcut.trigger.to_ascii_lowercase();
        self.bangs.insert(key, shortcut);
        Ok(())
    }

    /// Returns the cumulative number of network requests made by this engine (always `0`).
    pub const fn total_network_requests(&self) -> u64 {
        0
    }

    /// Resolves `raw_input` strictly offline using `!` bangs, `URL` parsing, and local `FTS5` matches.
    pub fn query(
        &self,
        raw_input: &str,
        limit: usize,
    ) -> Result<OmniboxResolution, EssentialError> {
        let trimmed = raw_input.trim();
        if trimmed.is_empty() {
            return Err(EssentialError::InvalidArgument(
                "omnibox query cannot be empty".to_owned(),
            ));
        }

        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("chrome://") || lower.starts_with("chrome-extension://") {
            return Err(EssentialError::BlockedByPolicy(format!(
                "forbidden Chromium WebUI scheme in omnibox input: {trimmed}"
            )));
        }

        if let Some(resolution) = Self::try_resolve_native_surface(trimmed, &lower, limit) {
            return Ok(resolution);
        }

        if let Some(resolution) = self.try_resolve_bang(trimmed, limit) {
            return Ok(resolution);
        }

        let (primary_target, primary_suggestion) = self.resolve_url_or_search(trimmed, &lower);
        let mut suggestions = Vec::new();
        if limit > 0 {
            suggestions.push(primary_suggestion);
            self.append_fts_suggestions(trimmed, limit, &mut suggestions);
        }
        assign_ranks(&mut suggestions);

        Ok(OmniboxResolution {
            primary_target,
            suggestions,
            network_requests_made: 0,
        })
    }

    fn try_resolve_native_surface(
        trimmed: &str,
        lower: &str,
        limit: usize,
    ) -> Option<OmniboxResolution> {
        let (target, display_url) = match lower {
            "petal://home" => (NavigationTarget::NativeHome, "petal://home"),
            "petal://bookmarks" => (NavigationTarget::NativeBookmarks, "petal://bookmarks"),
            "petal://downloads" => (NavigationTarget::NativeDownloads, "petal://downloads"),
            "petal://history" => (NavigationTarget::NativeHistory, "petal://history"),
            "petal://import" | "petal://passwords" => {
                (NavigationTarget::NativeImportPasswords, "petal://import")
            }
            _ => return None,
        };

        let mut suggestions = Vec::new();
        if limit > 0 {
            suggestions.push(OmniboxSuggestion {
                kind: OmniboxSuggestionKind::DirectUrl,
                display_text: trimmed.to_owned(),
                target_url: display_url.to_owned(),
                rank: 0,
            });
        }
        Some(OmniboxResolution {
            primary_target: target,
            suggestions,
            network_requests_made: 0,
        })
    }

    fn try_resolve_bang(&self, trimmed: &str, limit: usize) -> Option<OmniboxResolution> {
        if !trimmed.starts_with('!') {
            return None;
        }
        let (raw_bang, rest) = match trimmed.split_once(char::is_whitespace) {
            Some((bang, query)) => (bang, query.trim()),
            None => (trimmed, ""),
        };
        let shortcut = self.bangs.get(&raw_bang.to_ascii_lowercase())?;
        let target_url = shortcut.expand(rest);
        let display_text = if rest.is_empty() {
            format!("Search {}", shortcut.name)
        } else {
            format!("Search {} for \"{rest}\"", shortcut.name)
        };

        let mut suggestions = Vec::new();
        if limit > 0 {
            suggestions.push(OmniboxSuggestion {
                kind: OmniboxSuggestionKind::BangSearch {
                    trigger: shortcut.trigger.clone(),
                    name: shortcut.name.clone(),
                },
                display_text,
                target_url: target_url.clone(),
                rank: 0,
            });
            if !rest.is_empty() {
                self.append_fts_suggestions(rest, limit, &mut suggestions);
            }
        }
        assign_ranks(&mut suggestions);

        Some(OmniboxResolution {
            primary_target: NavigationTarget::Url(target_url),
            suggestions,
            network_requests_made: 0,
        })
    }

    fn resolve_url_or_search(
        &self,
        trimmed: &str,
        lower: &str,
    ) -> (NavigationTarget, OmniboxSuggestion) {
        if !trimmed.contains(char::is_whitespace) {
            if lower.starts_with("https://")
                || lower.starts_with("http://")
                || lower.starts_with("file://")
                || (lower.starts_with("about:") && trimmed.len() > "about:".len())
            {
                return (
                    NavigationTarget::Url(trimmed.to_owned()),
                    OmniboxSuggestion {
                        kind: OmniboxSuggestionKind::DirectUrl,
                        display_text: trimmed.to_owned(),
                        target_url: trimmed.to_owned(),
                        rank: 0,
                    },
                );
            }
            if is_bare_domain(trimmed) {
                let upgraded = format!("https://{trimmed}");
                return (
                    NavigationTarget::Url(upgraded.clone()),
                    OmniboxSuggestion {
                        kind: OmniboxSuggestionKind::DirectUrl,
                        display_text: upgraded.clone(),
                        target_url: upgraded,
                        rank: 0,
                    },
                );
            }
        }

        let encoded = percent_encode_query(trimmed);
        let search_url = self.default_search_template.replace("{query}", &encoded);
        (
            NavigationTarget::Url(search_url.clone()),
            OmniboxSuggestion {
                kind: OmniboxSuggestionKind::DefaultSearch,
                display_text: format!("Search for \"{trimmed}\""),
                target_url: search_url,
                rank: 0,
            },
        )
    }

    fn append_fts_suggestions(
        &self,
        query: &str,
        limit: usize,
        suggestions: &mut Vec<OmniboxSuggestion>,
    ) {
        if suggestions.len() >= limit {
            return;
        }
        let matches = self.provider.search_prefix(query, limit);
        for item in matches {
            if suggestions.len() >= limit {
                break;
            }
            if suggestions
                .iter()
                .any(|existing| existing.target_url == item.url)
            {
                continue;
            }
            let kind = if item.source_kind.eq_ignore_ascii_case("bookmark") {
                OmniboxSuggestionKind::LocalBookmark
            } else {
                OmniboxSuggestionKind::LocalHistory
            };
            let display_text = if item.title.is_empty() {
                item.url.clone()
            } else {
                format!("{} — {}", item.title, item.url)
            };
            suggestions.push(OmniboxSuggestion {
                kind,
                display_text,
                target_url: item.url,
                rank: 0,
            });
        }
    }
}

fn assign_ranks(suggestions: &mut [OmniboxSuggestion]) {
    for (idx, suggestion) in suggestions.iter_mut().enumerate() {
        suggestion.rank = idx;
    }
}

fn is_bare_domain(input: &str) -> bool {
    let host_and_port = input.split(['/', '?', '#']).next().unwrap_or_default();
    if host_and_port.parse::<std::net::SocketAddr>().is_ok()
        || host_and_port.parse::<std::net::Ipv4Addr>().is_ok()
        || host_and_port
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .is_some_and(|s| s.parse::<std::net::Ipv6Addr>().is_ok())
    {
        return true;
    }
    let host = match host_and_port.rsplit_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok() => host,
        Some(_) => return false,
        None => host_and_port,
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if host.starts_with('.') || host.ends_with('.') || !host.contains('.') {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.iter().any(|label| label.is_empty()) {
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

fn builtin_bangs() -> [BangShortcut; 6] {
    [
        BangShortcut {
            trigger: "!w".to_owned(),
            name: "Wikipedia".to_owned(),
            url_template: "https://en.wikipedia.org/wiki/Special:Search?search={query}".to_owned(),
        },
        BangShortcut {
            trigger: "!g".to_owned(),
            name: "Google".to_owned(),
            url_template: GOOGLE_SEARCH_URL_TEMPLATE.to_owned(),
        },
        BangShortcut {
            trigger: "!ddg".to_owned(),
            name: "DuckDuckGo".to_owned(),
            url_template: "https://duckduckgo.com/?q={query}".to_owned(),
        },
        BangShortcut {
            trigger: "!gh".to_owned(),
            name: "GitHub".to_owned(),
            url_template: "https://github.com/search?q={query}".to_owned(),
        },
        BangShortcut {
            trigger: "!mdn".to_owned(),
            name: "MDN Web Docs".to_owned(),
            url_template: "https://developer.mozilla.org/en-US/search?q={query}".to_owned(),
        },
        BangShortcut {
            trigger: "!crates".to_owned(),
            name: "crates.io".to_owned(),
            url_template: "https://crates.io/search?q={query}".to_owned(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_index() -> InMemoryOmniboxFtsIndex {
        let mut index = InMemoryOmniboxFtsIndex::new();
        index.add_entry(
            "bookmark",
            "https://doc.rust-lang.org/book/",
            "The Rust Programming Language",
            10.0,
        );
        index.add_entry(
            "history",
            "https://crates.io/crates/serde",
            "serde - Rust serialization",
            8.5,
        );
        index.add_entry(
            "history",
            "https://docs.rs/tokio/latest/tokio/",
            "tokio - Rust async runtime",
            7.0,
        );
        index
    }

    #[test]
    fn rejects_empty_and_chrome_schemes() {
        let engine = OmniboxEngine::new(sample_index());
        assert!(matches!(
            engine.query("   ", 5),
            Err(EssentialError::InvalidArgument(_))
        ));
        assert!(matches!(
            engine.query("chrome://settings", 5),
            Err(EssentialError::BlockedByPolicy(_))
        ));
        assert!(matches!(
            engine.query("chrome-extension://abcdef/popup.html", 5),
            Err(EssentialError::BlockedByPolicy(_))
        ));
    }

    #[test]
    fn resolves_builtin_bangs_with_zero_network_requests() {
        let engine = OmniboxEngine::new(sample_index());
        let res = engine.query("!w rust programming", 5).expect("resolve !w");
        assert_eq!(res.network_requests_made, 0);
        assert_eq!(engine.total_network_requests(), 0);
        assert_eq!(
            res.primary_target,
            NavigationTarget::Url(
                "https://en.wikipedia.org/wiki/Special:Search?search=rust%20programming".to_owned()
            )
        );
        assert_eq!(
            res.suggestions[0].kind,
            OmniboxSuggestionKind::BangSearch {
                trigger: "!w".to_owned(),
                name: "Wikipedia".to_owned(),
            }
        );
        assert_eq!(res.suggestions[0].rank, 0);

        let gh = engine.query("!GH tokio", 3).expect("case-insensitive bang");
        assert_eq!(
            gh.primary_target,
            NavigationTarget::Url("https://github.com/search?q=tokio".to_owned())
        );

        let mdn = engine.query("!mdn fetch api", 2).expect("resolve !mdn");
        assert_eq!(
            mdn.primary_target,
            NavigationTarget::Url(
                "https://developer.mozilla.org/en-US/search?q=fetch%20api".to_owned()
            )
        );

        let crates = engine.query("!crates adblock", 2).expect("resolve !crates");
        assert_eq!(
            crates.primary_target,
            NavigationTarget::Url("https://crates.io/search?q=adblock".to_owned())
        );
    }

    #[test]
    fn resolves_native_surfaces_and_upgrades_bare_domains() {
        let engine = OmniboxEngine::new(sample_index());
        let home = engine.query("petal://home", 5).expect("petal home");
        assert_eq!(home.primary_target, NavigationTarget::NativeHome);
        assert_eq!(home.network_requests_made, 0);

        let bookmarks = engine
            .query("petal://bookmarks", 5)
            .expect("petal bookmarks");
        assert_eq!(bookmarks.primary_target, NavigationTarget::NativeBookmarks);

        let domain = engine
            .query("example.com/docs?q=1", 5)
            .expect("bare domain");
        assert_eq!(
            domain.primary_target,
            NavigationTarget::Url("https://example.com/docs?q=1".to_owned())
        );
        assert_eq!(domain.suggestions[0].kind, OmniboxSuggestionKind::DirectUrl);

        let local_file = engine
            .query("file:///C:/Users/Test/page.html", 2)
            .expect("file url");
        assert_eq!(
            local_file.primary_target,
            NavigationTarget::Url("file:///C:/Users/Test/page.html".to_owned())
        );
        assert_eq!(
            local_file.suggestions[0].kind,
            OmniboxSuggestionKind::DirectUrl
        );
    }

    #[test]
    fn multi_token_prefix_fts_orders_by_score_and_maps_kinds() {
        let engine = OmniboxEngine::new(sample_index());
        let res = engine.query("rust prog", 5).expect("fts query");
        assert_eq!(res.network_requests_made, 0);
        assert_eq!(
            res.suggestions[0].kind,
            OmniboxSuggestionKind::DefaultSearch
        );
        assert_eq!(
            res.suggestions[1].kind,
            OmniboxSuggestionKind::LocalBookmark
        );
        assert_eq!(
            res.suggestions[1].target_url,
            "https://doc.rust-lang.org/book/"
        );

        let rust_all = engine.query("rust", 10).expect("multi match");
        assert_eq!(rust_all.suggestions.len(), 4);
        assert_eq!(rust_all.suggestions[1].rank, 1);
        assert_eq!(rust_all.suggestions[2].rank, 2);
        assert_eq!(rust_all.suggestions[3].rank, 3);
        assert_eq!(
            rust_all.suggestions[2].kind,
            OmniboxSuggestionKind::LocalHistory
        );
    }

    #[test]
    fn desktop_address_inputs_resolve_without_network() {
        let engine = OmniboxEngine::new(InMemoryOmniboxFtsIndex::new());
        for (input, expected) in [
            (
                "  HTTP://localhost:8080/path ",
                "HTTP://localhost:8080/path",
            ),
            ("example.org/docs", "https://example.org/docs"),
            ("127.0.0.1:8000", "https://127.0.0.1:8000"),
            ("[::1]/path", "https://[::1]/path"),
            (
                "rust & windows",
                "https://www.google.com/search?q=rust%20%26%20windows",
            ),
        ] {
            assert_eq!(
                engine
                    .query(input, 0)
                    .expect("offline resolution")
                    .primary_target,
                NavigationTarget::Url(expected.into())
            );
        }
    }

    #[test]
    fn custom_bang_and_default_search_template() {
        let mut engine = OmniboxEngine::new(InMemoryOmniboxFtsIndex::new())
            .with_default_search_template("https://search.example.org/?q={query}");
        engine
            .register_bang(BangShortcut {
                trigger: "rs".to_owned(),
                name: "Rust Docs".to_owned(),
                url_template: "https://docs.rs/releases/search?query={query}".to_owned(),
            })
            .expect("register custom bang");

        let custom = engine.query("!rs cxx", 3).expect("custom bang");
        assert_eq!(
            custom.primary_target,
            NavigationTarget::Url("https://docs.rs/releases/search?query=cxx".to_owned())
        );

        let default_res = engine.query("hello world", 3).expect("default search");
        assert_eq!(
            default_res.primary_target,
            NavigationTarget::Url("https://search.example.org/?q=hello%20world".to_owned())
        );
    }
}
