//! Thread-safe `adblock::Engine` wrapper with `Ed25519`-verified `.dat` loading
//! and O(1) first-party shield exemptions.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use adblock::Engine;
use adblock::request::Request;
use ed25519_dalek::VerifyingKey;
use petal_core::{FilterAction, FilterEngine, FilterRequest};

use crate::FLATBUFFERS_MMAP_BUDGET_BYTES;
use crate::bundle::{
    AdblockError, CompileOptions, FilterListInput, compile_filter_lists,
    load_and_verify_prefixed_dat_files, parse_verifying_key_bytes, verify_dat_signature,
};
use crate::shields::ShieldExemptionSet;

/// Precompiled `FlatBuffers` `.dat` payload for Petal's built-in default filter bundle
/// (`EasyList`, `EasyPrivacy`, Peter Lowe's list, and uBlock core/privacy/quick-fixes).
pub const BUILTIN_DEFAULT_DAT: &[u8] = include_bytes!("../assets/default.dat");

/// 80-byte `Ed25519` detached signature envelope for [`BUILTIN_DEFAULT_DAT`].
pub const BUILTIN_DEFAULT_SIG: &[u8] = include_bytes!("../assets/default.dat.sig");

/// Hex-encoded 32-byte `Ed25519` public verifying key for [`BUILTIN_DEFAULT_SIG`].
pub const BUILTIN_DEFAULT_PUB: &[u8] = include_bytes!("../assets/default.pub");

/// Domain-scoped cosmetic stylesheet and generic-hide state for a top-level document URL.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CosmeticStylesheet {
    /// CSS rules ready to inject into a `<style>` element (empty when nothing applies).
    pub css: String,
    /// When `true`, generic class/ID cosmetic rules must not be applied to this document.
    pub generichide: bool,
}

/// Detailed evaluation decision produced by [`AdblockEngine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdblockDecision {
    /// Final allow/block action for the `URLLoaderThrottle`.
    pub action: FilterAction,
    /// `true` when the request bypassed `adblock::Engine` via an O(1) per-site shield exemption.
    pub exempted_by_shield: bool,
    /// `true` when an `$important` rule matched inside `adblock::Engine`.
    pub important: bool,
    /// Optional `$redirect` / `$redirect-rule` replacement payload.
    pub redirect: Option<String>,
    /// Optional `$removeparam` rewritten destination URL.
    pub rewritten_url: Option<String>,
}

impl AdblockDecision {
    /// Returns a standard allow decision.
    pub const fn allow() -> Self {
        Self {
            action: FilterAction::Allow,
            exempted_by_shield: false,
            important: false,
            redirect: None,
            rewritten_url: None,
        }
    }

    /// Returns an allow decision short-circuited by an O(1) per-site shield exemption.
    pub const fn exempted() -> Self {
        Self {
            action: FilterAction::Allow,
            exempted_by_shield: true,
            important: false,
            redirect: None,
            rewritten_url: None,
        }
    }

    /// Returns `true` when the request must be cancelled at the URL loader throttle.
    pub const fn is_blocked(&self) -> bool {
        matches!(self.action, FilterAction::Block)
    }
}

/// Lock-free runtime counters observed by [`AdblockEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AdblockStats {
    /// Total requests evaluated via [`AdblockEngine::check_network_request`].
    pub total_checks: u64,
    /// Total requests cancelled by blocking filter rules.
    pub blocked: u64,
    /// Total requests short-circuited by O(1) shield exemptions before `adblock::Engine`.
    pub exempted: u64,
}

/// Thread-safe production content-filtering engine wrapping `adblock-rust` 0.13.x.
///
/// Designed to live inside `Arc<AdblockEngine>` shared across Chromium's
/// `BrowserThread::IO` network sequence and the Rust control plane.
pub struct AdblockEngine {
    engine: Engine,
    dat_bytes_len: usize,
    shields: RwLock<ShieldExemptionSet>,
    has_exemptions: AtomicBool,
    total_checks: AtomicU64,
    blocked_count: AtomicU64,
    exempted_count: AtomicU64,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<AdblockEngine>();
};

impl Default for AdblockEngine {
    fn default() -> Self {
        Self::empty()
    }
}

impl AdblockEngine {
    /// Creates an empty filter engine with 0 rules and 0 network fetches.
    pub fn empty() -> Self {
        Self {
            engine: Engine::default(),
            dat_bytes_len: 0,
            shields: RwLock::new(ShieldExemptionSet::new()),
            has_exemptions: AtomicBool::new(false),
            total_checks: AtomicU64::new(0),
            blocked_count: AtomicU64::new(0),
            exempted_count: AtomicU64::new(0),
        }
    }

    /// Verifies and loads Petal's built-in default filter bundle (`EasyList`, `EasyPrivacy`,
    /// Peter Lowe's list, and uBlock core/privacy/quick-fixes) with strict `Ed25519`
    /// verification and zero network fetches.
    pub fn from_builtin_bundle() -> Result<Self, AdblockError> {
        let verifying_key = parse_verifying_key_bytes(BUILTIN_DEFAULT_PUB)?;
        Self::from_verified_dat_bytes(BUILTIN_DEFAULT_DAT, BUILTIN_DEFAULT_SIG, &verifying_key)
    }

    /// Compiles filter lists directly into an active [`AdblockEngine`].
    pub fn from_filter_lists(
        inputs: Vec<FilterListInput>,
        opts: CompileOptions,
    ) -> Result<Self, AdblockError> {
        let (dat_bytes, _, _) = compile_filter_lists(inputs, opts)?;
        Self::from_unverified_dat_bytes(&dat_bytes)
    }

    /// Verifies `dat_bytes` against `sig_bytes` using `verifying_key`, then deserializes
    /// the precompiled `FlatBuffers` `.dat` payload into an active [`AdblockEngine`].
    pub fn from_verified_dat_bytes(
        dat_bytes: &[u8],
        sig_bytes: &[u8],
        verifying_key: &VerifyingKey,
    ) -> Result<Self, AdblockError> {
        verify_dat_signature(dat_bytes, sig_bytes, verifying_key)?;
        Self::from_unverified_dat_bytes(dat_bytes)
    }

    /// Loads `.dat` and `.sig` files from disk, verifies the `Ed25519` signature in a single
    /// domain-prefixed buffer (eliminating a duplicate ~10.34 MiB peak allocation during startup),
    /// and deserializes the precompiled `FlatBuffers` filter set.
    pub fn from_verified_files(
        dat_path: &Path,
        sig_path: &Path,
        verifying_key: &VerifyingKey,
    ) -> Result<Self, AdblockError> {
        let (prefixed_buf, payload_offset) =
            load_and_verify_prefixed_dat_files(dat_path, sig_path, verifying_key)?;
        Self::from_unverified_dat_bytes(&prefixed_buf[payload_offset..])
    }

    /// Deserializes precompiled `adblock-rust` 0.13.x `.dat` bytes without signature checks.
    ///
    /// Prefer [`Self::from_verified_dat_bytes`] or [`Self::from_verified_files`] for
    /// persisted bundles loaded at browser startup.
    pub fn from_unverified_dat_bytes(dat_bytes: &[u8]) -> Result<Self, AdblockError> {
        let mut engine = Engine::default();
        engine
            .deserialize(dat_bytes)
            .map_err(|err| AdblockError::Deserialization(err.to_string()))?;
        Ok(Self {
            engine,
            dat_bytes_len: dat_bytes.len(),
            shields: RwLock::new(ShieldExemptionSet::new()),
            has_exemptions: AtomicBool::new(false),
            total_checks: AtomicU64::new(0),
            blocked_count: AtomicU64::new(0),
            exempted_count: AtomicU64::new(0),
        })
    }

    /// Allowlists a first-party domain (shields down) so requests initiated from it
    /// bypass `adblock::Engine` in O(1).
    pub fn allowlist_domain(&self, domain_or_url: &str) -> bool {
        let mut guard = self
            .shields
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let inserted = guard.allowlist(domain_or_url);
        self.has_exemptions
            .store(!guard.is_empty(), Ordering::Release);
        inserted
    }

    /// Removes a previously allowlisted first-party domain (shields up).
    pub fn remove_allowlisted_domain(&self, domain_or_url: &str) -> bool {
        let mut guard = self
            .shields
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let removed = guard.remove(domain_or_url);
        self.has_exemptions
            .store(!guard.is_empty(), Ordering::Release);
        removed
    }

    /// Clears all per-site shield exemptions.
    pub fn clear_allowlisted_domains(&self) {
        let mut guard = self
            .shields
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
        self.has_exemptions.store(false, Ordering::Release);
    }

    /// Returns `true` if `domain_or_url` is currently covered by a shield exemption.
    pub fn is_domain_allowlisted(&self, domain_or_url: &str) -> bool {
        if !self.has_exemptions.load(Ordering::Acquire) {
            return false;
        }
        let guard = self
            .shields
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.contains_domain(domain_or_url)
    }

    /// Returns the number of allowlisted first-party domains.
    pub fn allowlisted_domain_count(&self) -> usize {
        let guard = self
            .shields
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.len()
    }

    /// Evaluates a network request using `"get"` as the default HTTP method.
    ///
    /// Executes the O(1) first-party shield exemption lookup before consulting
    /// `adblock::Engine::check_network_request`.
    pub fn check_network_request(
        &self,
        url: &str,
        source_url: &str,
        resource_type: &str,
    ) -> AdblockDecision {
        self.check_network_request_with_method(url, source_url, resource_type, "get")
    }

    /// Evaluates a network request with an explicit HTTP method (e.g., `"get"`, `"post"`).
    ///
    /// Executes the O(1) first-party shield exemption lookup before parsing URLs into
    /// `adblock::request::Request` or consulting `adblock::Engine::check_network_request`.
    pub fn check_network_request_with_method(
        &self,
        url: &str,
        source_url: &str,
        resource_type: &str,
        method: &str,
    ) -> AdblockDecision {
        self.total_checks.fetch_add(1, Ordering::Relaxed);

        if self.has_exemptions.load(Ordering::Acquire) {
            let guard = self
                .shields
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.is_request_exempt(url, source_url, resource_type) {
                self.exempted_count.fetch_add(1, Ordering::Relaxed);
                return AdblockDecision::exempted();
            }
        }

        let Ok(request) = Request::new(url, source_url, resource_type, method) else {
            return AdblockDecision::allow();
        };

        self.evaluate(&request)
    }

    /// Match a subresource whose source and destination have already been canonicalized
    /// by the browser. Honors O(1) per-site shield exemptions and normalizes mixed-case hosts.
    pub fn check_canonical_subresource(
        &self,
        url: &str,
        document: &str,
        kind: &str,
        method: &str,
    ) -> AdblockDecision {
        fn site(host: &str) -> &str {
            use addr::{parser::DomainName, psl::List};
            List.parse_domain_name(host)
                .map_or(host, |name| name.root().unwrap_or_else(|| name.suffix()))
        }
        fn lower_ascii(input: &str) -> Cow<'_, str> {
            if input.bytes().any(|b| b.is_ascii_uppercase()) {
                Cow::Owned(input.to_ascii_lowercase())
            } else {
                Cow::Borrowed(input)
            }
        }
        self.total_checks.fetch_add(1, Ordering::Relaxed);
        if self.has_exemptions.load(Ordering::Acquire) {
            let guard = self
                .shields
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.is_request_exempt(url, document, kind) {
                self.exempted_count.fetch_add(1, Ordering::Relaxed);
                return AdblockDecision::exempted();
            }
        }
        let canonical_url: Cow<'_, str> = if let Some((scheme, rest)) = url.split_once("://")
            && scheme.bytes().any(|b| b.is_ascii_uppercase())
        {
            let mut lower = String::with_capacity(url.len());
            lower.push_str(&scheme.to_ascii_lowercase());
            lower.push_str("://");
            lower.push_str(rest);
            Cow::Owned(lower)
        } else {
            Cow::Borrowed(url)
        };
        let host = lower_ascii(crate::shields::extract_host_slice(&canonical_url));
        let source = lower_ascii(crate::shields::extract_host_slice(document));
        let third_party = source.is_empty() || site(&host) != site(&source);
        self.evaluate(&Request::preparsed(
            &canonical_url,
            &host,
            &source,
            kind,
            third_party,
            method,
        ))
    }

    /// Computes domain-specific cosmetic hiding CSS rules and `$generichide` state for `url`.
    ///
    /// Returns an empty stylesheet with `generichide: true` when the document domain is
    /// covered by a first-party shield exemption.
    pub fn cosmetic_stylesheet_for_url(&self, url: &str) -> CosmeticStylesheet {
        if url.is_empty() || self.is_domain_allowlisted(url) {
            return CosmeticStylesheet {
                css: String::new(),
                generichide: true,
            };
        }
        let resources = self.engine.url_cosmetic_resources(url);
        let css = format_hide_selectors_css(resources.hide_selectors.iter().map(String::as_str));
        CosmeticStylesheet {
            css,
            generichide: resources.generichide,
        }
    }

    /// Computes generic cosmetic hiding CSS for the given DOM `classes` and `ids` on
    /// `document_url`, honoring both shield exemptions and `$generichide` / `#@#` exceptions.
    pub fn hidden_class_id_css(
        &self,
        document_url: &str,
        classes: &[String],
        ids: &[String],
    ) -> Option<String> {
        if document_url.is_empty()
            || (classes.is_empty() && ids.is_empty())
            || self.is_domain_allowlisted(document_url)
        {
            return None;
        }
        let resources = self.engine.url_cosmetic_resources(document_url);
        if resources.generichide {
            return None;
        }
        let selectors = self
            .engine
            .hidden_class_id_selectors(classes, ids, &resources.exceptions);
        let css = format_hide_selectors_css(selectors.iter().map(String::as_str));
        (!css.is_empty()).then_some(css)
    }

    fn evaluate(&self, request: &Request) -> AdblockDecision {
        let result = self.engine.check_network_request(request);
        let action = if result.should_block() {
            self.blocked_count.fetch_add(1, Ordering::Relaxed);
            FilterAction::Block
        } else {
            FilterAction::Allow
        };

        AdblockDecision {
            action,
            exempted_by_shield: false,
            important: result.important,
            redirect: result.redirect,
            rewritten_url: result.rewritten_url,
        }
    }

    /// Serializes the active `adblock::Engine` back into `.dat` bytes.
    pub fn serialize_dat(&self) -> Vec<u8> {
        self.engine.serialize()
    }

    /// Returns the byte size of the loaded precompiled `.dat` payload.
    pub const fn dat_bytes_len(&self) -> usize {
        self.dat_bytes_len
    }

    /// Returns `true` when the `.dat` payload fits within Petal's ~10.34 MiB filter footprint budget.
    pub const fn within_mmap_budget(&self) -> bool {
        self.dat_bytes_len <= FLATBUFFERS_MMAP_BUDGET_BYTES
    }

    /// Returns a snapshot of total, blocked, and shield-exempted request counts.
    pub fn stats(&self) -> AdblockStats {
        AdblockStats {
            total_checks: self.total_checks.load(Ordering::Relaxed),
            blocked: self.blocked_count.load(Ordering::Relaxed),
            exempted: self.exempted_count.load(Ordering::Relaxed),
        }
    }
}

impl FilterEngine for AdblockEngine {
    fn evaluate(&self, request: &FilterRequest<'_>) -> FilterAction {
        self.check_network_request(request.url, request.source_url, request.resource_type)
            .action
    }

    fn mapped_bytes(&self) -> usize {
        self.dat_bytes_len
    }
}

fn is_safe_css_selector(selector: &str) -> bool {
    let trimmed = selector.trim();
    !trimmed.is_empty()
        && !trimmed.contains('{')
        && !trimmed.contains('}')
        && !trimmed.contains('\n')
        && !trimmed.contains('\r')
        && !trimmed.to_ascii_lowercase().contains("</style")
}

fn format_hide_selectors_css<'a>(selectors: impl IntoIterator<Item = &'a str>) -> String {
    let mut css = String::new();
    for selector in selectors {
        let trimmed = selector.trim();
        if is_safe_css_selector(trimmed) {
            let _ = writeln!(css, "{trimmed}{{display:none!important;}}");
        }
    }
    css
}
