//! Section `5B.3`: `HTTPS`-First upgrade policy, `HSTS` state, and `CertSummary` inspection.

use std::collections::{BTreeMap, BTreeSet};

use crate::engine::extract_host_from_url;
use crate::essentials::{EssentialError, EssentialEvent};

/// Compact certificate metadata summary for native chrome `TLS` inspection UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertSummary {
    /// Target host name associated with the certificate.
    pub host: String,
    /// Subject Common Name (`CN`).
    pub subject_cn: String,
    /// Issuer Common Name (`CN`).
    pub issuer_cn: String,
    /// Certificate validity start timestamp in Unix seconds.
    pub valid_from_secs: i64,
    /// Certificate validity end timestamp in Unix seconds.
    pub valid_until_secs: i64,
    /// `SHA-256` fingerprint formatted as hexadecimal.
    pub sha256_fingerprint_hex: String,
    /// Negotiated `TLS` protocol version (e.g., `"TLSv1.3"`).
    pub tls_version: String,
    /// Whether chain and hostname verification succeeded.
    pub is_valid: bool,
}

impl CertSummary {
    /// Returns `true` when the certificate is expired at `now_secs`.
    #[must_use]
    pub const fn is_expired_at(&self, now_secs: i64) -> bool {
        now_secs >= self.valid_until_secs
    }
}

/// Recorded `HSTS` (`Strict-Transport-Security`) policy entry for a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HstsEntry {
    /// Normalized lowercase host name.
    pub host: String,
    /// Expiration timestamp in Unix seconds.
    pub expires_at_secs: i64,
    /// Whether `includeSubDomains` applies to child hosts.
    pub include_subdomains: bool,
}

/// Result of evaluating a navigation `URL` under `HTTPS`-First policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpsUpgradeOutcome {
    /// An `http://` `URL` was automatically upgraded to `https://`.
    Upgraded(String),
    /// The `URL` already used `https://`.
    AlreadyHttps(String),
    /// An `http://` `URL` targeting `localhost` / loopback was exempted without `HSTS`.
    ExemptLocalhost(String),
    /// An `http://` `URL` targeting a user-exempted host was allowed without `HSTS`.
    ExemptUserHost(String),
    /// Non-`HTTP`/`HTTPS` scheme passed through untouched (e.g., `petal://home`, `about:blank`).
    NonHttpPassthrough(String),
}

/// Controller enforcing `HTTPS`-First upgrades, `HSTS` pinning, and `CertSummary` storage.
#[derive(Debug, Clone, Default)]
pub struct HttpsFirstController {
    exempt_hosts: BTreeSet<String>,
    hsts_entries: BTreeMap<String, HstsEntry>,
    cert_summaries: BTreeMap<String, CertSummary>,
}

impl HttpsFirstController {
    /// Creates an empty [`HttpsFirstController`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a user exemption for `host` so `http://` is not auto-upgraded unless `HSTS` is active.
    ///
    /// Returns `true` if the host was newly added, or `false` if empty or already exempt.
    pub fn exempt_host(&mut self, host: &str) -> bool {
        let normalized = normalize_host(host);
        if normalized.is_empty() {
            return false;
        }
        self.exempt_hosts.insert(normalized)
    }

    /// Removes a user exemption for `host`, returning `true` if it was present.
    pub fn remove_exemption(&mut self, host: &str) -> bool {
        let normalized = normalize_host(host);
        if normalized.is_empty() {
            return false;
        }
        self.exempt_hosts.remove(&normalized)
    }

    /// Returns `true` when `host` has an explicit user exemption.
    #[must_use]
    pub fn is_host_exempt(&self, host: &str) -> bool {
        let normalized = normalize_host(host);
        !normalized.is_empty() && self.exempt_hosts.contains(&normalized)
    }

    /// Records or clears an `HSTS` policy for `host`.
    ///
    /// When `max_age_secs <= 0`, any existing `HSTS` entry for `host` is removed.
    ///
    /// # Errors
    /// Returns [`EssentialError::InvalidArgument`] when `host` normalizes to empty.
    pub fn record_hsts(
        &mut self,
        host: &str,
        max_age_secs: i64,
        include_subdomains: bool,
        now_secs: i64,
    ) -> Result<(), EssentialError> {
        let normalized = normalize_host(host);
        if normalized.is_empty() {
            return Err(EssentialError::InvalidArgument(
                "HSTS host cannot be empty".to_owned(),
            ));
        }

        if max_age_secs <= 0 {
            self.hsts_entries.remove(&normalized);
            return Ok(());
        }

        let entry = HstsEntry {
            host: normalized.clone(),
            expires_at_secs: now_secs.saturating_add(max_age_secs),
            include_subdomains,
        };
        self.hsts_entries.insert(normalized, entry);
        Ok(())
    }

    /// Returns `true` if an active `HSTS` entry covers `host` (exact match or parent `includeSubDomains`).
    #[must_use]
    pub fn is_hsts_active(&self, host: &str, now_secs: i64) -> bool {
        let normalized = normalize_host(host);
        if normalized.is_empty() {
            return false;
        }

        if let Some(entry) = self.hsts_entries.get(&normalized)
            && entry.expires_at_secs > now_secs
        {
            return true;
        }

        let mut remainder = normalized.as_str();
        while let Some((_, parent)) = remainder.split_once('.') {
            if let Some(entry) = self.hsts_entries.get(parent)
                && entry.include_subdomains
                && entry.expires_at_secs > now_secs
            {
                return true;
            }
            remainder = parent;
        }

        false
    }

    /// Evaluates `url` under `HTTPS`-First rules at `now_secs`.
    #[must_use]
    pub fn upgrade_url(&self, url: &str, now_secs: i64) -> HttpsUpgradeOutcome {
        let trimmed = url.trim();
        if starts_with_ignore_ascii_case(trimmed, "https://") {
            return HttpsUpgradeOutcome::AlreadyHttps(trimmed.to_owned());
        }

        if starts_with_ignore_ascii_case(trimmed, "http://") {
            let host = normalize_host(&extract_host_from_url(trimmed));
            if self.is_hsts_active(&host, now_secs) {
                return HttpsUpgradeOutcome::Upgraded(format!("https://{}", &trimmed[7..]));
            }
            if is_localhost_host(&host) {
                return HttpsUpgradeOutcome::ExemptLocalhost(trimmed.to_owned());
            }
            if self.exempt_hosts.contains(&host) {
                return HttpsUpgradeOutcome::ExemptUserHost(trimmed.to_owned());
            }
            return HttpsUpgradeOutcome::Upgraded(format!("https://{}", &trimmed[7..]));
        }

        HttpsUpgradeOutcome::NonHttpPassthrough(trimmed.to_owned())
    }

    /// Evaluates `url` and emits [`EssentialEvent::HttpsUpgraded`] when an upgrade occurs.
    #[must_use]
    pub fn upgrade_url_with_event(
        &self,
        url: &str,
        now_secs: i64,
    ) -> (HttpsUpgradeOutcome, Option<EssentialEvent>) {
        let outcome = self.upgrade_url(url, now_secs);
        let event = if let HttpsUpgradeOutcome::Upgraded(ref to) = outcome {
            Some(EssentialEvent::HttpsUpgraded {
                from: url.trim().to_owned(),
                to: to.clone(),
            })
        } else {
            None
        };
        (outcome, event)
    }

    /// Stores or replaces the latest [`CertSummary`] for `summary.host`.
    pub fn record_cert_summary(&mut self, summary: CertSummary) {
        let key = normalize_host(&summary.host);
        if !key.is_empty() {
            self.cert_summaries.insert(key, summary);
        }
    }

    /// Returns the recorded [`CertSummary`] for `host`, if available.
    #[must_use]
    pub fn inspect_cert(&self, host: &str) -> Option<&CertSummary> {
        let key = normalize_host(host);
        if key.is_empty() {
            return None;
        }
        self.cert_summaries.get(&key)
    }
}

fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return String::new();
    }

    if trimmed.starts_with('[') {
        if let Some(end_bracket) = trimmed.find(']') {
            return trimmed[..=end_bracket].to_owned();
        }
        return trimmed;
    }

    // Strip `:port` for hostnames and IPv4 addresses while leaving bare IPv6 intact.
    if trimmed.matches(':').count() == 1
        && let Some((host, _port)) = trimmed.split_once(':')
    {
        return host.to_owned();
    }

    trimmed
}

fn is_localhost_host(normalized_host: &str) -> bool {
    normalized_host == "localhost"
        || normalized_host == "127.0.0.1"
        || normalized_host == "[::1]"
        || normalized_host == "::1"
        || normalized_host.ends_with(".localhost")
}

fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    haystack
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrades_http_by_default_and_emits_event() {
        let ctrl = HttpsFirstController::new();
        let (outcome, event) = ctrl.upgrade_url_with_event("http://example.com/path?a=1", 100);
        assert_eq!(
            outcome,
            HttpsUpgradeOutcome::Upgraded("https://example.com/path?a=1".to_owned())
        );
        assert_eq!(
            event,
            Some(EssentialEvent::HttpsUpgraded {
                from: "http://example.com/path?a=1".to_owned(),
                to: "https://example.com/path?a=1".to_owned(),
            })
        );
    }

    #[test]
    fn exempts_localhost_and_user_hosts_unless_hsts_active() {
        let mut ctrl = HttpsFirstController::new();
        assert_eq!(
            ctrl.upgrade_url("http://localhost:8080/api", 100),
            HttpsUpgradeOutcome::ExemptLocalhost("http://localhost:8080/api".to_owned())
        );
        assert_eq!(
            ctrl.upgrade_url("http://127.0.0.1:3000", 100),
            HttpsUpgradeOutcome::ExemptLocalhost("http://127.0.0.1:3000".to_owned())
        );
        assert_eq!(
            ctrl.upgrade_url("http://[::1]:8000", 100),
            HttpsUpgradeOutcome::ExemptLocalhost("http://[::1]:8000".to_owned())
        );

        assert!(ctrl.exempt_host("intranet.local"));
        assert!(ctrl.is_host_exempt("INTRANET.LOCAL"));
        assert_eq!(
            ctrl.upgrade_url("http://intranet.local/dash", 100),
            HttpsUpgradeOutcome::ExemptUserHost("http://intranet.local/dash".to_owned())
        );

        ctrl.record_hsts("intranet.local", 3600, true, 100)
            .expect("valid HSTS host");
        assert!(ctrl.is_hsts_active("sub.intranet.local", 200));
        assert_eq!(
            ctrl.upgrade_url("http://sub.intranet.local/dash", 200),
            HttpsUpgradeOutcome::Upgraded("https://sub.intranet.local/dash".to_owned())
        );

        assert!(!ctrl.is_hsts_active("sub.intranet.local", 3700));
        assert!(ctrl.remove_exemption("intranet.local"));
        assert!(!ctrl.is_host_exempt("intranet.local"));
    }

    #[test]
    fn hsts_zero_max_age_clears_entry_and_passthroughs_non_http() {
        let mut ctrl = HttpsFirstController::new();
        ctrl.record_hsts("example.org", 600, false, 10)
            .expect("valid host");
        assert!(ctrl.is_hsts_active("example.org", 20));
        ctrl.record_hsts("example.org", 0, false, 20)
            .expect("clear HSTS");
        assert!(!ctrl.is_hsts_active("example.org", 20));

        assert_eq!(
            ctrl.upgrade_url("https://example.org", 20),
            HttpsUpgradeOutcome::AlreadyHttps("https://example.org".to_owned())
        );
        assert_eq!(
            ctrl.upgrade_url("petal://home", 20),
            HttpsUpgradeOutcome::NonHttpPassthrough("petal://home".to_owned())
        );
    }

    #[test]
    fn cert_summary_records_and_checks_expiry() {
        let mut ctrl = HttpsFirstController::new();
        let summary = CertSummary {
            host: "Example.COM".to_owned(),
            subject_cn: "example.com".to_owned(),
            issuer_cn: "Let's Encrypt R3".to_owned(),
            valid_from_secs: 100,
            valid_until_secs: 500,
            sha256_fingerprint_hex: "deadbeef".to_owned(),
            tls_version: "TLSv1.3".to_owned(),
            is_valid: true,
        };
        assert!(!summary.is_expired_at(499));
        assert!(summary.is_expired_at(500));

        ctrl.record_cert_summary(summary);
        let inspected = ctrl.inspect_cert("example.com").expect("cert stored");
        assert_eq!(inspected.tls_version, "TLSv1.3");
        assert!(inspected.is_valid);
    }
}
