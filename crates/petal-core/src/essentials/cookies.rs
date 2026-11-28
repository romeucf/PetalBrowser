//! Section `5B.5`: Third-party cookie blocking, storage partitioning, and per-domain wipe.

use crate::engine::extract_host_from_url;
use crate::essentials::{EssentialCommand, EssentialError, EssentialEvent};

/// Configuration for Petal's cookie blocking, storage partitioning, and `document.cookie` versioning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CookiePolicyConfig {
    /// Block third-party cookies across different registrable sites (default: `true`).
    pub block_third_party_cookies: bool,
    /// Enable Chromium `ThirdPartyStoragePartitioning` (default: `true`).
    pub enable_storage_partitioning: bool,
    /// Enable Chromium `SharedMemoryDocumentCookieVersioning` (default: `true`).
    pub enable_shared_memory_cookie_versioning: bool,
}

impl Default for CookiePolicyConfig {
    fn default() -> Self {
        Self {
            block_third_party_cookies: true,
            enable_storage_partitioning: true,
            enable_shared_memory_cookie_versioning: true,
        }
    }
}

/// Controller managing cookie policy, Chromium feature flags, and per-domain site data wipes.
#[derive(Debug, Clone, Default)]
pub struct CookiePolicyController {
    config: CookiePolicyConfig,
    wiped_domains: Vec<String>,
}

impl CookiePolicyController {
    /// Creates a [`CookiePolicyController`] with the given [`CookiePolicyConfig`].
    #[must_use]
    pub const fn new(config: CookiePolicyConfig) -> Self {
        Self {
            config,
            wiped_domains: Vec::new(),
        }
    }

    /// Returns the active [`CookiePolicyConfig`].
    #[must_use]
    pub const fn config(&self) -> &CookiePolicyConfig {
        &self.config
    }

    /// Returns the Chromium feature flags enabled by this cookie policy (zero Section `5C` flags).
    #[must_use]
    pub fn chromium_feature_flags(&self) -> Vec<String> {
        let mut flags = Vec::new();
        if self.config.enable_storage_partitioning {
            flags.push("ThirdPartyStoragePartitioning".to_owned());
        }
        if self.config.enable_shared_memory_cookie_versioning {
            flags.push("SharedMemoryDocumentCookieVersioning".to_owned());
        }
        flags
    }

    /// Returns `true` when shared-memory `document.cookie` versioning is enabled.
    #[must_use]
    pub const fn is_shared_memory_cookie_versioning_enabled(&self) -> bool {
        self.config.enable_shared_memory_cookie_versioning
    }

    /// Evaluates whether a cookie from `request_host` is allowed under `top_level_host`.
    ///
    /// First-party and same-site (`eTLD+1`) requests are always allowed; cross-site requests are
    /// blocked when `block_third_party_cookies` is `true`.
    #[must_use]
    pub fn is_third_party_cookie_allowed(&self, request_host: &str, top_level_host: &str) -> bool {
        if !self.config.block_third_party_cookies {
            return true;
        }
        let Some(req_site) = registrable_domain(request_host) else {
            return false;
        };
        let Some(top_site) = registrable_domain(top_level_host) else {
            return false;
        };
        req_site == top_site
    }

    /// Builds an [`EssentialCommand::WipeSiteData`] command for `domain`.
    ///
    /// # Errors
    /// Returns [`EssentialError::InvalidArgument`] when `domain` normalizes to empty.
    pub fn build_site_data_wipe_command(
        &self,
        domain: &str,
    ) -> Result<EssentialCommand, EssentialError> {
        let normalized = normalize_domain(domain)?;
        Ok(EssentialCommand::WipeSiteData { domain: normalized })
    }

    /// Records a per-domain site data wipe and emits [`EssentialEvent::SiteDataWiped`].
    ///
    /// # Errors
    /// Returns [`EssentialError::InvalidArgument`] when `domain` normalizes to empty.
    pub fn dispatch_site_data_wipe(
        &mut self,
        domain: &str,
    ) -> Result<EssentialEvent, EssentialError> {
        let normalized = normalize_domain(domain)?;
        self.wiped_domains.push(normalized.clone());
        Ok(EssentialEvent::SiteDataWiped { domain: normalized })
    }

    /// Returns the ordered history of domains wiped via [`Self::dispatch_site_data_wipe`].
    #[must_use]
    pub fn wiped_domains(&self) -> &[String] {
        &self.wiped_domains
    }
}

fn normalize_domain(raw: &str) -> Result<String, EssentialError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(EssentialError::InvalidArgument(
            "domain cannot be empty".to_owned(),
        ));
    }

    let extracted = if trimmed.contains("://") {
        extract_host_from_url(trimmed)
    } else {
        trimmed.to_ascii_lowercase()
    };

    let no_port = strip_port(&extracted).trim_matches('.');
    if no_port.is_empty() {
        return Err(EssentialError::InvalidArgument(format!(
            "invalid domain: {raw}"
        )));
    }
    Ok(no_port.to_owned())
}

fn strip_port(host: &str) -> &str {
    if host.starts_with('[') {
        return host.find(']').map_or(host, |idx| &host[..=idx]);
    }
    if host.matches(':').count() == 1
        && let Some((bare, _port)) = host.split_once(':')
    {
        return bare;
    }
    host
}

fn registrable_domain(host: &str) -> Option<String> {
    let trimmed = host.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    let bare = strip_port(&trimmed).trim_matches('.');
    if bare.is_empty() {
        return None;
    }

    // IPv6 literals, IPv4 addresses, or single-label hosts (e.g. localhost) compare as-is.
    if bare.starts_with('[') || bare.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return Some(bare.to_owned());
    }

    let labels: Vec<&str> = bare.split('.').filter(|s| !s.is_empty()).collect();
    match labels.len() {
        0 => None,
        1 | 2 => Some(labels.join(".")),
        len => Some(format!("{}.{}", labels[len - 2], labels[len - 1])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_enables_blocking_partitioning_and_cookie_versioning() {
        let ctrl = CookiePolicyController::default();
        assert!(ctrl.config().block_third_party_cookies);
        assert!(ctrl.is_shared_memory_cookie_versioning_enabled());
        assert_eq!(
            ctrl.chromium_feature_flags(),
            vec![
                "ThirdPartyStoragePartitioning".to_owned(),
                "SharedMemoryDocumentCookieVersioning".to_owned(),
            ]
        );
    }

    #[test]
    fn blocks_cross_site_allows_same_site() {
        let ctrl = CookiePolicyController::default();
        assert!(ctrl.is_third_party_cookie_allowed("cdn.example.com", "www.example.com"));
        assert!(!ctrl.is_third_party_cookie_allowed("tracker.adnet.test", "www.example.com"));

        let permissive = CookiePolicyController::new(CookiePolicyConfig {
            block_third_party_cookies: false,
            enable_storage_partitioning: true,
            enable_shared_memory_cookie_versioning: true,
        });
        assert!(permissive.is_third_party_cookie_allowed("tracker.adnet.test", "www.example.com"));
    }

    #[test]
    fn builds_and_dispatches_site_data_wipe() {
        let mut ctrl = CookiePolicyController::default();
        let cmd = ctrl
            .build_site_data_wipe_command("https://Example.COM:443/path")
            .expect("valid domain");
        assert_eq!(
            cmd,
            EssentialCommand::WipeSiteData {
                domain: "example.com".to_owned()
            }
        );

        let event = ctrl
            .dispatch_site_data_wipe("example.com")
            .expect("wipe event");
        assert_eq!(
            event,
            EssentialEvent::SiteDataWiped {
                domain: "example.com".to_owned()
            }
        );
        assert_eq!(ctrl.wiped_domains(), &["example.com".to_owned()]);
        assert!(ctrl.dispatch_site_data_wipe("   ").is_err());
    }
}
