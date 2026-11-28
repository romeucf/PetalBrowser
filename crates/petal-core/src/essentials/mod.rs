//! Lean, zero-bloat daily browser essentials (Section `5B.1`–`5B.7`, `5B.10`, `5B.16`).
//!
//! Organized into disjoint submodules for parallel ownership:
//! - **5B.1** (`omnibox`): Zero-network-request `Omnibox` with `!` bangs (`!w`, `!g`, `!ddg`, `!gh`)
//!   and local `FTS5` prefix matching.
//! - **5B.2** (`session_restore`): Lazy 30-tab session restoration (`1` active renderer + `29` `Discarded`).
//! - **5B.3** (`tls_https`): `HTTPS`-First automatic upgrades, `HSTS` state, and `CertSummary` DTOs.
//! - **5B.4** (`permissions`): Site permissions defaulting silently to `PermissionDecision::SilentDeny`.
//! - **5B.5** (`cookies`): Third-party cookie blocking, storage partitioning, per-domain wipe,
//!   and shared-memory `document.cookie` versioning.
//! - **5B.6** (`shortcuts`): Cross-OS keyboard shortcut mapper (`Ctrl` on Windows/Linux, `Cmd` on macOS).
//! - **5B.7** (`js_dialogs`): Non-blocking per-tab JS dialog queue with `while(true) alert()` flood suppression.
//! - **5B.10** (`clipboard_dnd`): OS-native clipboard copy/paste adapter and safe drag-and-drop validation.
//! - **5B.16** (`external_uri`): External protocol guard with user prompt and recursive launch throttling.
//! - **Media & UA** (`media_ua`, `reader_mode`): Standard desktop `User-Agent` metadata, platform
//!   hardware video decode flags, and `< 12 KB` user-triggered `Reader` mode bundle.

use std::fmt;

use crate::engine::{EngineError, TabId};
use crate::invariants::PolicyError;
use crate::traits::StorageError;

pub mod clipboard_dnd;
pub mod cookies;
pub mod external_uri;
pub mod js_dialogs;
pub mod media_ua;
pub mod omnibox;
pub mod permissions;
pub mod reader_mode;
pub mod session_restore;
pub mod shortcuts;
pub mod tls_https;

pub use clipboard_dnd::{
    ClipboardDndMediator, ClipboardPayload, DropPayload, MAX_CLIPBOARD_PNG_BYTES,
    MAX_CLIPBOARD_TEXT_BYTES, ValidatedDrop,
};
pub use cookies::{CookiePolicyConfig, CookiePolicyController};
pub use external_uri::{
    EXTERNAL_URI_COOLDOWN_MS, ExternalUriDecision, ExternalUriGuard, ExternalUriPrompt,
    MAX_PENDING_PROMPTS_PER_ORIGIN,
};
pub use js_dialogs::{
    DIALOG_FLOOD_THRESHOLD, DIALOG_FLOOD_WINDOW_MS, EnqueueDialogResult, JsDialogId, JsDialogKind,
    JsDialogOutcome, JsDialogRequest, SUPPRESS_DIALOGS_OFFER_TEXT, TabScopedJsDialogQueue,
};
pub use media_ua::{
    BrandVersion, DesktopPlatform, FORBIDDEN_UA_MARKERS, UserAgentMetadataDto, UserAgentPolicy,
};
pub use omnibox::{
    BangShortcut, InMemoryOmniboxFtsIndex, LocalFtsMatch, OmniboxEngine, OmniboxFtsProvider,
    OmniboxResolution, OmniboxSuggestion, OmniboxSuggestionKind, percent_encode_query,
};
pub use permissions::{
    ALL_PERMISSION_KINDS, InMemorySitePermissionStore, PermissionDecision, PermissionKind,
    SitePermissionManager, SitePermissionRecord, SitePermissionStore, normalize_origin,
};
pub use reader_mode::{
    READER_MODE_CSS, READER_MODE_MAX_BUNDLE_BYTES, READER_MODE_SCRIPT, ReaderModeBundle,
    ReaderModeExtractor,
};
pub use session_restore::{LazyRestoreReport, LazySessionRestorer};
pub use shortcuts::{BrowserAction, KeyChord, KeyCode, Modifiers, ShortcutMapper, TargetOs};
pub use tls_https::{CertSummary, HstsEntry, HttpsFirstController, HttpsUpgradeOutcome};

/// Daily-essential feature categories from Section `5B` covered in `crates/petal-core/src/essentials/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section5BEssential {
    /// Section `5B.1`: Zero-network `Omnibox` with `!` bangs and local `FTS5` search.
    OmniboxZeroNetwork,
    /// Section `5B.2`: Lazy session restoration (`1` live renderer + discarded background tabs).
    LazySessionRestore,
    /// Section `5B.3`: `HTTPS`-First upgrade policy, `HSTS`, and compact `CertSummary` inspection.
    HttpsFirstAndCerts,
    /// Section `5B.4`: Site permissions defaulting silently to `SilentDeny`.
    SitePermissionsSilentDeny,
    /// Section `5B.5`: Third-party cookie blocking, partitioning, and per-domain wipe.
    CookiePolicyAndPartitioning,
    /// Section `5B.6`: Cross-OS keyboard shortcuts (`Ctrl` vs `Cmd`).
    CrossOsShortcuts,
    /// Section `5B.7`: Non-blocking tab-scoped JS dialog queue with flood suppression.
    TabScopedJsDialogs,
    /// Section `5B.10`: Clipboard text/`PNG` mediation and drag-and-drop validation.
    ClipboardAndDragDrop,
    /// Section `5B.16`: External protocol launch confirmation and flood throttling.
    ExternalUriGuard,
}

impl Section5BEssential {
    /// Returns the canonical Section `5B` specification code (e.g., `"5B.1"`).
    pub const fn code(self) -> &'static str {
        match self {
            Self::OmniboxZeroNetwork => "5B.1",
            Self::LazySessionRestore => "5B.2",
            Self::HttpsFirstAndCerts => "5B.3",
            Self::SitePermissionsSilentDeny => "5B.4",
            Self::CookiePolicyAndPartitioning => "5B.5",
            Self::CrossOsShortcuts => "5B.6",
            Self::TabScopedJsDialogs => "5B.7",
            Self::ClipboardAndDragDrop => "5B.10",
            Self::ExternalUriGuard => "5B.16",
        }
    }
}

/// Complete ordered list of all Section `5B` daily essentials implemented in this module.
pub const ALL_SECTION_5B_ESSENTIALS: [Section5BEssential; 9] = [
    Section5BEssential::OmniboxZeroNetwork,
    Section5BEssential::LazySessionRestore,
    Section5BEssential::HttpsFirstAndCerts,
    Section5BEssential::SitePermissionsSilentDeny,
    Section5BEssential::CookiePolicyAndPartitioning,
    Section5BEssential::CrossOsShortcuts,
    Section5BEssential::TabScopedJsDialogs,
    Section5BEssential::ClipboardAndDragDrop,
    Section5BEssential::ExternalUriGuard,
];

/// Shared command messages dispatched across daily-essential controllers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EssentialCommand {
    /// Request wiping all site storage, cookies, and permissions for a normalized domain.
    WipeSiteData {
        /// Target domain (e.g., `"example.com"`).
        domain: String,
    },
    /// Request launching an external protocol `URI` from `origin` pending user confirmation.
    OpenExternalUri {
        /// Initiating page origin.
        origin: String,
        /// Target external `URI`.
        uri: String,
    },
    /// Request injecting the static `Reader` mode stylesheet/script into `tab_id`.
    InjectReaderMode {
        /// Target tab identifier.
        tab_id: TabId,
    },
}

/// Shared domain events emitted by daily-essential controllers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EssentialEvent {
    /// An `http://` navigation was automatically upgraded to `https://`.
    HttpsUpgraded {
        /// Original `http://` URL.
        from: String,
        /// Upgraded `https://` URL.
        to: String,
    },
    /// A tab's origin was suppressed due to a consecutive JS dialog flood.
    DialogSuppressed {
        /// Affected tab identifier.
        tab_id: TabId,
        /// Suppressed page origin.
        origin: String,
    },
    /// Site cookies and partitioned storage were wiped for `domain`.
    SiteDataWiped {
        /// Normalized domain whose data was cleared.
        domain: String,
    },
}

/// Unified error type returned across Section `5B` daily-essential controllers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EssentialError {
    /// Referenced prompt, dialog, certificate, or tab was not found.
    NotFound(String),
    /// Invalid URL, malformed clipboard `PNG`, empty domain, or bad parameter.
    InvalidArgument(String),
    /// Operation was blocked by security, permission, or zero-bloat policy.
    BlockedByPolicy(String),
    /// Request was rate-limited or throttled (e.g., recursive external `URI` launch).
    Throttled(String),
    /// Underlying [`StorageError`].
    Storage(StorageError),
    /// Underlying [`EngineError`].
    Engine(EngineError),
    /// Underlying Section `5C` [`PolicyError`].
    Policy(PolicyError),
}

impl fmt::Display for EssentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(msg) => write!(f, "essential item not found: {msg}"),
            Self::InvalidArgument(msg) => write!(f, "invalid essential argument: {msg}"),
            Self::BlockedByPolicy(msg) => write!(f, "blocked by essential policy: {msg}"),
            Self::Throttled(msg) => write!(f, "throttled by essential guard: {msg}"),
            Self::Storage(err) => write!(f, "{err}"),
            Self::Engine(err) => write!(f, "{err}"),
            Self::Policy(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for EssentialError {}

impl From<StorageError> for EssentialError {
    fn from(value: StorageError) -> Self {
        Self::Storage(value)
    }
}

impl From<EngineError> for EssentialError {
    fn from(value: EngineError) -> Self {
        Self::Engine(value)
    }
}

impl From<PolicyError> for EssentialError {
    fn from(value: PolicyError) -> Self {
        Self::Policy(value)
    }
}
