//! Adaptive Process Model & Selective Site Isolation policy (owned by `@process-model`).
//!
//! Balances process-level security isolation against Petal Browser's strict PSS memory budgets
//! across 4 GB, 8 GB, 12 GB, and 16 GB+ hardware tiers.

use crate::engine::{ProfileMode, TabId, extract_host_from_url};
use crate::pressure::contract::{HardwareProfile, ProcessIsolationMode};

/// Default banking, finance, and payment domain patterns isolated under
/// [`ProcessIsolationMode::SelectiveIsolation`].
pub const DEFAULT_BANKING_DOMAINS: &[&str] = &[
    "chase.com",
    "wellsfargo.com",
    "bankofamerica.com",
    "citibank.com",
    "hsbc.com",
    "paypal.com",
    "stripe.com",
    "nubank.com.br",
    "itau.com.br",
    "bradesco.com.br",
];

/// Security metadata for a tab's current origin used to evaluate process isolation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginSecurityContext {
    /// Target URL of the navigation or committed document.
    pub url: String,
    /// Browser profile mode (`Normal` or `Incognito`).
    pub profile: ProfileMode,
    /// Whether the response declared a `Cross-Origin-Opener-Policy` (`COOP`) isolation header.
    pub has_coop_header: bool,
    /// Whether the origin is an authenticated session or login flow.
    pub is_authenticated_or_login: bool,
}

impl OriginSecurityContext {
    /// Creates a context for a public, unauthenticated web origin in the `Normal` profile.
    pub fn public_web(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            profile: ProfileMode::Normal,
            has_coop_header: false,
            is_authenticated_or_login: false,
        }
    }

    /// Creates a context for a `Normal`-profile origin that sent a `COOP` header.
    pub fn with_coop(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            profile: ProfileMode::Normal,
            has_coop_header: true,
            is_authenticated_or_login: false,
        }
    }

    /// Creates a context for an authenticated or login origin in the `Normal` profile.
    pub fn authenticated(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            profile: ProfileMode::Normal,
            has_coop_header: false,
            is_authenticated_or_login: true,
        }
    }

    /// Creates a context for an off-the-record `Incognito` navigation.
    pub fn incognito(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            profile: ProfileMode::Incognito,
            has_coop_header: false,
            is_authenticated_or_login: false,
        }
    }
}

/// Reason an origin was placed into a dedicated renderer process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IsolationReason {
    /// Hardware profile (`>= 14.5 GiB` RAM) enforces strict site-per-process isolation.
    StrictSiteIsolationProfile,
    /// Tab belongs to an off-the-record `Incognito` profile.
    IncognitoProfile,
    /// Origin matches a banking, finance, or payment host.
    BankingOrFinanceOrigin,
    /// Origin opted into `Cross-Origin-Opener-Policy` isolation.
    CrossOriginOpenerPolicy,
    /// Origin uses an extension scheme (`petal-extension://` or `chrome-extension://`).
    ExtensionOrigin,
    /// Origin is an authenticated session or login page.
    AuthenticatedOrLoginOrigin,
    /// Origin matches a user- or policy-configured custom isolated host pattern.
    CustomIsolatedOrigin,
}

/// Process placement decision returned by [`SelectiveIsolationPolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IsolationDecision {
    /// Origin requires a dedicated site-isolated renderer process.
    DedicatedProcess {
        /// Primary reason the origin requires dedicated isolation.
        reason: IsolationReason,
    },
    /// Public, unauthenticated origin eligible for the shared public renderer pool.
    SharedPublicPool,
}

impl IsolationDecision {
    /// Returns `true` when the decision mandates a dedicated renderer process.
    pub const fn is_dedicated(self) -> bool {
        matches!(self, Self::DedicatedProcess { .. })
    }
}

/// Policy determining whether an origin requires a dedicated renderer process or may share
/// the public unauthenticated renderer pool.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SelectiveIsolationPolicy {
    /// Additional host patterns (exact host, subdomain suffix, or `*.domain`) to isolate.
    pub extra_isolated_hosts: Vec<String>,
}

impl SelectiveIsolationPolicy {
    /// Creates a [`SelectiveIsolationPolicy`] with the default banking/finance rules.
    pub const fn new() -> Self {
        Self {
            extra_isolated_hosts: Vec::new(),
        }
    }

    /// Creates a [`SelectiveIsolationPolicy`] with custom extra isolated host patterns.
    pub fn with_extra_hosts(extra_isolated_hosts: Vec<String>) -> Self {
        Self {
            extra_isolated_hosts,
        }
    }

    /// Evaluates `ctx` under `mode` and returns an [`IsolationDecision`].
    pub fn evaluate(
        &self,
        mode: ProcessIsolationMode,
        ctx: &OriginSecurityContext,
    ) -> IsolationDecision {
        if ctx.profile == ProfileMode::Incognito {
            return IsolationDecision::DedicatedProcess {
                reason: IsolationReason::IncognitoProfile,
            };
        }

        if mode == ProcessIsolationMode::StrictSiteIsolation {
            return IsolationDecision::DedicatedProcess {
                reason: IsolationReason::StrictSiteIsolationProfile,
            };
        }

        if is_extension_scheme(&ctx.url) {
            return IsolationDecision::DedicatedProcess {
                reason: IsolationReason::ExtensionOrigin,
            };
        }

        if ctx.has_coop_header {
            return IsolationDecision::DedicatedProcess {
                reason: IsolationReason::CrossOriginOpenerPolicy,
            };
        }

        if ctx.is_authenticated_or_login {
            return IsolationDecision::DedicatedProcess {
                reason: IsolationReason::AuthenticatedOrLoginOrigin,
            };
        }

        let host = normalized_host(&ctx.url);
        if is_banking_or_finance_host(&host) {
            return IsolationDecision::DedicatedProcess {
                reason: IsolationReason::BankingOrFinanceOrigin,
            };
        }

        if self.matches_extra_host(&host) {
            return IsolationDecision::DedicatedProcess {
                reason: IsolationReason::CustomIsolatedOrigin,
            };
        }

        IsolationDecision::SharedPublicPool
    }

    fn matches_extra_host(&self, host: &str) -> bool {
        if host.is_empty() {
            return false;
        }
        self.extra_isolated_hosts
            .iter()
            .any(|pattern| host_matches_pattern(host, pattern))
    }
}

/// Opaque identifier for a renderer process slot managed by [`AdaptiveProcessModel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProcessSlotId(usize);

impl ProcessSlotId {
    /// Creates a [`ProcessSlotId`] from a zero-based slot index.
    pub const fn new(index: usize) -> Self {
        Self(index)
    }

    /// Returns the underlying zero-based slot index.
    pub const fn get(self) -> usize {
        self.0
    }
}

/// Result of assigning a tab to a renderer process slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessAssignment {
    /// Tab that was assigned.
    pub tab_id: TabId,
    /// Assigned renderer process slot.
    pub slot_id: ProcessSlotId,
    /// Profile owning the assigned slot (`Normal` and `Incognito` never share a slot).
    pub profile: ProfileMode,
    /// Isolation decision governing the assignment.
    pub decision: IsolationDecision,
    /// `true` when the tab reused an existing compatible slot rather than spawning a new one.
    pub reused_existing_slot: bool,
}

#[derive(Debug, Clone)]
struct ProcessSlot {
    id: ProcessSlotId,
    profile: ProfileMode,
    is_dedicated: bool,
    site_key: String,
    tabs: Vec<TabId>,
}

/// RAM-adaptive process model coordinating selective site isolation, Chromium startup flags,
/// and bounded renderer slot allocation.
#[derive(Debug, Clone)]
pub struct AdaptiveProcessModel {
    profile: HardwareProfile,
    policy: SelectiveIsolationPolicy,
    slots: Vec<ProcessSlot>,
}

impl AdaptiveProcessModel {
    /// Creates an [`AdaptiveProcessModel`] from a detected [`HardwareProfile`].
    pub const fn new(profile: HardwareProfile) -> Self {
        Self {
            profile,
            policy: SelectiveIsolationPolicy::new(),
            slots: Vec::new(),
        }
    }

    /// Classifies host RAM bounds into a [`HardwareProfile`] and builds the process model.
    pub const fn from_ram_bytes(
        total_ram_bytes: u64,
        available_ram_bytes: u64,
        opt_in_in_process_network_service: bool,
    ) -> Self {
        let profile = HardwareProfile::from_ram_bytes(
            total_ram_bytes,
            available_ram_bytes,
            opt_in_in_process_network_service,
        );
        Self::new(profile)
    }

    /// Returns the active [`HardwareProfile`].
    pub const fn hardware_profile(&self) -> HardwareProfile {
        self.profile
    }

    /// Returns an immutable reference to the [`SelectiveIsolationPolicy`].
    pub const fn policy(&self) -> &SelectiveIsolationPolicy {
        &self.policy
    }

    /// Returns a mutable reference to the [`SelectiveIsolationPolicy`].
    pub const fn policy_mut(&mut self) -> &mut SelectiveIsolationPolicy {
        &mut self.policy
    }

    /// Returns the number of currently allocated renderer process slots.
    pub const fn active_slot_count(&self) -> usize {
        self.slots.len()
    }

    /// Evaluates `ctx` against the active hardware isolation mode and selective policy.
    pub fn evaluate_origin(&self, ctx: &OriginSecurityContext) -> IsolationDecision {
        self.policy.evaluate(self.profile.isolation_mode, ctx)
    }

    /// Builds Chromium `//content` command-line switches for this [`HardwareProfile`].
    pub fn chromium_switches(&self) -> Vec<String> {
        let mut switches = Vec::new();
        if self.profile.isolation_mode == ProcessIsolationMode::StrictSiteIsolation {
            switches.push("--site-per-process".to_owned());
        }
        if self.profile.network_service_in_process {
            switches.push("--in-process-network-service".to_owned());
        }
        switches.push(format!(
            "--petal-max-renderers={}",
            self.profile.max_renderers
        ));
        switches
    }

    /// Assigns `tab_id` to a renderer process slot according to `ctx` and `profile.max_renderers`.
    ///
    /// Dedicated origins never share slots with [`IsolationDecision::SharedPublicPool`] tabs,
    /// and [`ProfileMode::Normal`] never shares slots with [`ProfileMode::Incognito`].
    pub fn assign_process_slot(
        &mut self,
        tab_id: TabId,
        ctx: &OriginSecurityContext,
    ) -> ProcessAssignment {
        self.detach_tab(tab_id);
        let decision = self.evaluate_origin(ctx);
        let site_key = normalized_host(&ctx.url);

        if decision.is_dedicated() {
            return self.assign_dedicated_slot(tab_id, ctx.profile, decision, site_key);
        }

        self.assign_pooled_slot(tab_id, ctx.profile, decision)
    }

    fn detach_tab(&mut self, tab_id: TabId) {
        for slot in &mut self.slots {
            slot.tabs.retain(|&existing| existing != tab_id);
        }
    }

    fn assign_dedicated_slot(
        &mut self,
        tab_id: TabId,
        profile: ProfileMode,
        decision: IsolationDecision,
        site_key: String,
    ) -> ProcessAssignment {
        if let Some(slot) = self
            .slots
            .iter_mut()
            .find(|s| s.is_dedicated && s.profile == profile && s.site_key == site_key)
        {
            slot.tabs.push(tab_id);
            return ProcessAssignment {
                tab_id,
                slot_id: slot.id,
                profile,
                decision,
                reused_existing_slot: true,
            };
        }

        if self.slots.len() < self.profile.max_renderers.max(1) {
            return self.allocate_slot(tab_id, profile, decision, true, site_key);
        }

        if let Some(slot) = self
            .slots
            .iter_mut()
            .filter(|s| s.is_dedicated && s.profile == profile)
            .min_by_key(|s| s.tabs.len())
        {
            slot.tabs.push(tab_id);
            return ProcessAssignment {
                tab_id,
                slot_id: slot.id,
                profile,
                decision,
                reused_existing_slot: true,
            };
        }

        self.allocate_slot(tab_id, profile, decision, true, site_key)
    }

    fn assign_pooled_slot(
        &mut self,
        tab_id: TabId,
        profile: ProfileMode,
        decision: IsolationDecision,
    ) -> ProcessAssignment {
        if let Some(slot) = self
            .slots
            .iter_mut()
            .filter(|s| !s.is_dedicated && s.profile == profile)
            .min_by_key(|s| s.tabs.len())
        {
            slot.tabs.push(tab_id);
            return ProcessAssignment {
                tab_id,
                slot_id: slot.id,
                profile,
                decision,
                reused_existing_slot: true,
            };
        }

        self.allocate_slot(
            tab_id,
            profile,
            decision,
            false,
            String::from("public-pool"),
        )
    }

    fn allocate_slot(
        &mut self,
        tab_id: TabId,
        profile: ProfileMode,
        decision: IsolationDecision,
        is_dedicated: bool,
        site_key: String,
    ) -> ProcessAssignment {
        let slot_id = ProcessSlotId::new(self.slots.len());
        self.slots.push(ProcessSlot {
            id: slot_id,
            profile,
            is_dedicated,
            site_key,
            tabs: vec![tab_id],
        });
        ProcessAssignment {
            tab_id,
            slot_id,
            profile,
            decision,
            reused_existing_slot: false,
        }
    }
}

fn is_extension_scheme(url: &str) -> bool {
    let trimmed = url.trim();
    starts_with_ignore_ascii_case(trimmed, "petal-extension://")
        || starts_with_ignore_ascii_case(trimmed, "chrome-extension://")
}

fn starts_with_ignore_ascii_case(value: &str, prefix: &str) -> bool {
    value
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn normalized_host(url: &str) -> String {
    let raw = extract_host_from_url(url);
    if raw.starts_with('[') {
        if let Some(end) = raw.find(']') {
            return raw[..=end].to_owned();
        }
        return raw;
    }
    raw.split(':').next().unwrap_or_default().to_owned()
}

fn is_banking_or_finance_host(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    if host.contains("bank") {
        return true;
    }
    DEFAULT_BANKING_DOMAINS
        .iter()
        .any(|domain| host_matches_pattern(host, domain))
}

fn host_matches_pattern(host: &str, pattern: &str) -> bool {
    let clean = pattern.trim().trim_start_matches("*.").to_ascii_lowercase();
    if clean.is_empty() {
        return false;
    }
    if host == clean {
        return true;
    }
    host.strip_suffix(&clean)
        .is_some_and(|prefix| prefix.ends_with('.'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pressure::contract::{GIB, RamTier};

    #[test]
    fn selective_isolation_pools_public_news_and_isolates_sensitive_origins() {
        let model = AdaptiveProcessModel::from_ram_bytes(8 * GIB, 4 * GIB, false);
        assert_eq!(model.hardware_profile().ram_tier, RamTier::UltraLowRam);
        assert_eq!(
            model.hardware_profile().isolation_mode,
            ProcessIsolationMode::SelectiveIsolation
        );

        for news_url in [
            "https://news.ycombinator.com/",
            "https://www.reuters.com/world/",
            "https://www.bbc.com/news",
            "https://apnews.com/",
            "https://www.nytimes.com/",
        ] {
            let decision = model.evaluate_origin(&OriginSecurityContext::public_web(news_url));
            assert_eq!(decision, IsolationDecision::SharedPublicPool);
        }

        assert_eq!(
            model.evaluate_origin(&OriginSecurityContext::public_web(
                "https://chase.com/login"
            )),
            IsolationDecision::DedicatedProcess {
                reason: IsolationReason::BankingOrFinanceOrigin
            }
        );
        assert_eq!(
            model.evaluate_origin(&OriginSecurityContext::public_web(
                "https://portal.nubank.com.br/"
            )),
            IsolationDecision::DedicatedProcess {
                reason: IsolationReason::BankingOrFinanceOrigin
            }
        );
        assert_eq!(
            model.evaluate_origin(&OriginSecurityContext::with_coop("https://app.example/")),
            IsolationDecision::DedicatedProcess {
                reason: IsolationReason::CrossOriginOpenerPolicy
            }
        );
        assert_eq!(
            model.evaluate_origin(&OriginSecurityContext::authenticated(
                "https://mail.example/"
            )),
            IsolationDecision::DedicatedProcess {
                reason: IsolationReason::AuthenticatedOrLoginOrigin
            }
        );
        assert_eq!(
            model.evaluate_origin(&OriginSecurityContext::public_web(
                "petal-extension://adblock/options.html"
            )),
            IsolationDecision::DedicatedProcess {
                reason: IsolationReason::ExtensionOrigin
            }
        );
        assert_eq!(
            model.evaluate_origin(&OriginSecurityContext::incognito("https://bbc.com/")),
            IsolationDecision::DedicatedProcess {
                reason: IsolationReason::IncognitoProfile
            }
        );
    }

    #[test]
    fn strict_isolation_tier_isolates_all_origins_and_emits_switch() {
        let model = AdaptiveProcessModel::from_ram_bytes(16 * GIB, 10 * GIB, true);
        assert_eq!(model.hardware_profile().ram_tier, RamTier::StrictIsolation);
        assert!(!model.hardware_profile().network_service_in_process);

        let decision = model.evaluate_origin(&OriginSecurityContext::public_web(
            "https://www.bbc.com/news",
        ));
        assert_eq!(
            decision,
            IsolationDecision::DedicatedProcess {
                reason: IsolationReason::StrictSiteIsolationProfile
            }
        );

        let switches = model.chromium_switches();
        assert!(switches.contains(&"--site-per-process".to_owned()));
        assert!(!switches.contains(&"--in-process-network-service".to_owned()));
        assert!(switches.contains(&"--petal-max-renderers=10".to_owned()));
    }

    #[test]
    fn in_process_network_service_switch_requires_4gb_tier_and_opt_in() {
        let opted_out = AdaptiveProcessModel::from_ram_bytes(4 * GIB, 2 * GIB, false);
        assert!(
            !opted_out
                .chromium_switches()
                .contains(&"--in-process-network-service".to_owned())
        );

        let opted_in = AdaptiveProcessModel::from_ram_bytes(4 * GIB, 2 * GIB, true);
        assert!(
            opted_in
                .chromium_switches()
                .contains(&"--in-process-network-service".to_owned())
        );
        assert!(
            opted_in
                .chromium_switches()
                .contains(&"--petal-max-renderers=3".to_owned())
        );
    }

    #[test]
    fn process_slot_assignment_never_mixes_profiles_or_isolated_and_pooled() {
        let mut model = AdaptiveProcessModel::from_ram_bytes(4 * GIB, 2 * GIB, false);
        model
            .policy_mut()
            .extra_isolated_hosts
            .push("vault.internal".to_owned());

        let news1 = model.assign_process_slot(
            TabId::new(1),
            &OriginSecurityContext::public_web("https://www.reuters.com/"),
        );
        let news2 = model.assign_process_slot(
            TabId::new(2),
            &OriginSecurityContext::public_web("https://www.nytimes.com/"),
        );
        assert_eq!(news1.slot_id, news2.slot_id);
        assert!(news2.reused_existing_slot);

        let bank = model.assign_process_slot(
            TabId::new(3),
            &OriginSecurityContext::public_web("https://paypal.com/"),
        );
        assert_ne!(bank.slot_id, news1.slot_id);

        let incognito = model.assign_process_slot(
            TabId::new(4),
            &OriginSecurityContext::incognito("https://www.reuters.com/"),
        );
        assert_ne!(incognito.slot_id, news1.slot_id);
        assert_ne!(incognito.slot_id, bank.slot_id);
        assert!(model.active_slot_count() <= model.hardware_profile().max_renderers);
    }
}
