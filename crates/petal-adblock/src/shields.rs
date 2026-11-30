//! O(1) per-site shield exemptions for first-party domain allowlisting.
//!
//! Checked BEFORE constructing `adblock::request::Request` or consulting
//! `adblock::Engine`, keeping exempted checks sub-microsecond and allocation-free
//! on the common lowercase ASCII fast path.

use std::borrow::Cow;
use std::collections::HashSet;

/// Extracts the raw host (plus optional port) slice from a URL or bare domain
/// without allocating.
pub(crate) fn extract_host_slice(input: &str) -> &str {
    let trimmed = input.trim();
    let without_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);

    let without_port = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split_once(']').map_or(host_port, |(ipv6, _)| ipv6)
    } else if let Some((host, port)) = host_port.rsplit_once(':') {
        if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
            host
        } else {
            host_port
        }
    } else {
        host_port
    };

    without_port.trim_end_matches('.')
}

/// Normalizes a domain or URL into a canonical lowercase host string.
///
/// Returns `None` if the input has no valid host component.
pub fn normalize_domain(input: &str) -> Option<String> {
    let host = extract_host_slice(input);
    if host.is_empty() || host.contains(char::is_whitespace) {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

/// Set of allowlisted first-party domains checked in O(1) before `adblock::Engine`.
///
/// Allowlisting `"example.com"` exempts both `example.com` and subdomains such as
/// `cdn.example.com`, while never matching lookalikes such as `notexample.com`.
#[derive(Debug, Default, Clone)]
pub struct ShieldExemptionSet {
    domains: HashSet<String>,
}

impl ShieldExemptionSet {
    /// Creates an empty shield exemption set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a shield exemption set pre-populated from an iterator of domains or URLs.
    pub fn with_domains<I, S>(domains: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut set = Self::new();
        for domain in domains {
            let _ = set.allowlist(domain.as_ref());
        }
        set
    }

    /// Adds a first-party domain (or URL whose host is extracted) to the allowlist.
    ///
    /// Returns `true` if the normalized domain was newly inserted, `false` if already
    /// present or invalid.
    pub fn allowlist(&mut self, domain_or_url: &str) -> bool {
        let Some(normalized) = normalize_domain(domain_or_url) else {
            return false;
        };
        self.domains.insert(normalized)
    }

    /// Removes a previously allowlisted domain.
    ///
    /// Returns `true` if the domain was present and removed.
    pub fn remove(&mut self, domain_or_url: &str) -> bool {
        let Some(normalized) = normalize_domain(domain_or_url) else {
            return false;
        };
        self.domains.remove(&normalized)
    }

    /// Removes all allowlisted domains.
    pub fn clear(&mut self) {
        self.domains.clear();
    }

    /// Returns the number of allowlisted domains.
    pub fn len(&self) -> usize {
        self.domains.len()
    }

    /// Returns `true` when no domains are allowlisted.
    pub fn is_empty(&self) -> bool {
        self.domains.is_empty()
    }

    /// Checks whether `domain_or_url` (or any of its parent domain labels) is allowlisted.
    ///
    /// Executes in O(1) expected hash lookups per DNS label with zero heap allocations
    /// when the host slice is already ASCII lowercase.
    pub fn contains_domain(&self, domain_or_url: &str) -> bool {
        if self.domains.is_empty() {
            return false;
        }
        let host = extract_host_slice(domain_or_url);
        if host.is_empty() || host.contains(char::is_whitespace) {
            return false;
        }

        let candidate: Cow<'_, str> = if host.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(host.to_ascii_lowercase())
        } else {
            Cow::Borrowed(host)
        };

        let mut slice = candidate.as_ref();
        loop {
            if self.domains.contains(slice) {
                return true;
            }
            let Some((_, parent)) = slice.split_once('.') else {
                return false;
            };
            if parent.is_empty() {
                return false;
            }
            slice = parent;
        }
    }

    /// Returns `true` if a network request should bypass `adblock::Engine` due to a
    /// first-party shield exemption.
    ///
    /// For subresource requests, `source_url` identifies the first-party document.
    /// For top-level `"document"` / `"main_frame"` navigations where `source_url` may be
    /// empty, `url` itself is checked against the shield allowlist.
    pub fn is_request_exempt(&self, url: &str, source_url: &str, resource_type: &str) -> bool {
        if self.domains.is_empty() {
            return false;
        }
        if !source_url.is_empty() {
            return self.contains_domain(source_url);
        }
        if matches!(resource_type, "document" | "main_frame") && !url.is_empty() {
            return self.contains_domain(url);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_urls_ports_ipv6_and_trailing_dots() {
        assert_eq!(
            normalize_domain("HTTPS://User@Sub.Example.COM:8443/path?a=1#h"),
            Some("sub.example.com".to_owned())
        );
        assert_eq!(
            normalize_domain("Example.ORG."),
            Some("example.org".to_owned())
        );
        assert_eq!(
            normalize_domain("http://[::1]:8080/test"),
            Some("::1".to_owned())
        );
        assert_eq!(normalize_domain("   "), None);
    }

    #[test]
    fn matches_exact_and_subdomains_without_false_positives() {
        let mut shields = ShieldExemptionSet::new();
        assert!(shields.allowlist("News.Example.ORG"));
        assert!(!shields.allowlist("news.example.org"));

        assert!(shields.contains_domain("https://news.example.org/article"));
        assert!(shields.contains_domain("https://static.news.example.org/app.js"));
        assert!(!shields.contains_domain("https://fakenews.example.org/"));
        assert!(!shields.contains_domain("https://example.org/"));

        assert!(shields.is_request_exempt(
            "https://tracker.invalid/px.js",
            "https://news.example.org/home",
            "script"
        ));
        assert!(shields.is_request_exempt("https://news.example.org/", "", "document"));
        assert!(!shields.is_request_exempt("https://tracker.invalid/px.js", "", "script"));

        assert!(shields.remove("news.example.org"));
        assert!(!shields.contains_domain("https://news.example.org/"));
    }
}
