//! Non-negotiable architectural invariants and Section 5C bloat exclusion guards.

use std::fmt;

/// The only permitted web engine architecture in Petal Browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineBackendKind {
    /// Zero-renderer bootstrap stub (`NullEngineAdapter`).
    BootstrapStub,
    /// Stripped Chromium `//content` API (Blink + V8 pointer compression + Skia Graphite).
    /// Zero `//chrome`, zero CEF, zero `QtWebEngine`.
    StrippedChromiumContent,
}

/// Strictly forbidden bloat categories from Section 5C of the architectural constitution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BloatFeature {
    /// Local LLMs or AI sidebars.
    LocalLlmOrAiSidebar,
    /// Crypto wallets, Web3 RPCs, or token rewards.
    CryptoWeb3Rewards,
    /// Cloud sync or user account systems (HTML/JSON export/import only).
    CloudSyncOrAccounts,
    /// Telemetry, analytics, or Field Trials (Finch/UMA).
    TelemetryOrFieldTrials,
    /// Speculative preloading, prerendering, or aggressive DNS prefetch.
    SpeculativePreloading,
    /// News feeds, sponsored New Tab Pages, or coupon assistants.
    NewsFeedsOrSponsoredNtp,
    /// Built-in VPN, email, RSS, or social sidebars.
    BuiltInVpnOrSocialSidebar,
    /// Post-close background processes or Startup Boost.
    BackgroundProcessesOrStartupBoost,
    /// Privacy Sandbox (Topics, FLEDGE / Protected Audience, Attribution Reporting).
    PrivacySandbox,
    /// Heavy `WebUI` Settings or `WebUI` Print Preview.
    HeavyWebUiSettingsOrPrintPreview,
}

/// Error raised when a forbidden feature or invariant violation is requested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyError {
    /// The forbidden Section 5C feature category.
    pub forbidden_feature: BloatFeature,
}

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Section 5C violation: {:?} is strictly forbidden in Petal Browser",
            self.forbidden_feature
        )
    }
}

impl std::error::Error for PolicyError {}

/// Permanently rejects every Section 5C forbidden bloat category.
pub const fn ensure_feature_allowed(feature: BloatFeature) -> Result<(), PolicyError> {
    Err(PolicyError {
        forbidden_feature: feature,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_section_5c_features_are_rejected() {
        let forbidden = [
            BloatFeature::LocalLlmOrAiSidebar,
            BloatFeature::CryptoWeb3Rewards,
            BloatFeature::CloudSyncOrAccounts,
            BloatFeature::TelemetryOrFieldTrials,
            BloatFeature::SpeculativePreloading,
            BloatFeature::NewsFeedsOrSponsoredNtp,
            BloatFeature::BuiltInVpnOrSocialSidebar,
            BloatFeature::BackgroundProcessesOrStartupBoost,
            BloatFeature::PrivacySandbox,
            BloatFeature::HeavyWebUiSettingsOrPrintPreview,
        ];
        for item in forbidden {
            assert!(ensure_feature_allowed(item).is_err());
        }
    }
}
