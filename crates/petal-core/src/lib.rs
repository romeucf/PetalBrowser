//! Core domain types, traits, memory budgets, and architectural invariants for Petal Browser.
//!
//! `petal-core` is Layer 0 of the workspace DAG and strictly maintains zero dependencies on
//! UI toolkits, Chromium headers, `SQLite`, or FFI bridges.

#![forbid(unsafe_code)]

pub mod budget;
pub mod chromium_flags;
pub mod engine;
pub mod essentials;
pub mod extensions;
pub mod features;
pub mod invariants;
pub mod lifecycle;
pub mod mock_engine;
pub mod pdfium;
pub mod pressure;
pub mod process_model;
pub mod reclaim;
pub mod security;
pub mod thread_affinity;
pub mod traits;
pub mod translation;
pub mod updater;

pub use budget::{
    CHROME_STRIP_BYTES, CHROME_STRIP_HEIGHT_PX, CHROME_STRIP_WIDTH_PX, CHROME_UI_USS_MAX_BYTES,
    CHROME_UI_USS_MIN_BYTES, CI_PSS_REGRESSION_MAX_RATIO, HTTP_MEMORY_CACHE_DEFAULT_BYTES,
    HTTP_MEMORY_CACHE_MAX_BYTES, HTTP_MEMORY_CACHE_MIN_BYTES, MemoryBudget, PSS_TARGETS,
    PssScenario,
};
pub use engine::{
    CreateTabRequest, DEFAULT_ZOOM_FACTOR, EngineAdapter, EngineError, EngineEvent,
    EngineEventCallback, FindInPageOptions, FindInPageResult, HistoryEntry, MAX_ZOOM_FACTOR,
    MIN_ZOOM_FACTOR, MemoryPressureLevel, MemoryPurgeReport, NavigationTarget, PrintToPdfOptions,
    ProfileMode, ReloadMode, RendererProcessInfo, SerializedHistory, TabId, TabLifecycleState,
    TabSnapshot, extract_host_from_url, site_key_from_url,
};
pub use essentials::{
    ALL_SECTION_5B_ESSENTIALS, EssentialCommand, EssentialError, EssentialEvent, Section5BEssential,
};
pub use features::{
    ALL_SECTION_5A_FEATURES, FeatureError, INCOGNITO_RAM_CACHE_MAX_BYTES, Section5AFeature,
};
pub use invariants::{BloatFeature, EngineBackendKind, PolicyError, ensure_feature_allowed};
pub use lifecycle::{
    Clock, DISCARDED_TAB_SLOT_PREFIX, DiscardCandidate, DiscardPersistenceRouter, DiscardTier,
    DiscardedTabSnapshot, InMemoryNormalDiscardStore, IncognitoDiscardedTabStub,
    IncognitoMemoryDiscardStore, LifecycleError, LifecycleEvent, LifecycleInstant, LifecyclePolicy,
    LifecycleTickReport, MonotonicClock, NormalDiscardStore, RestoredDiscardPayload,
    TabActivitySignals, TabLifecycleManager, TestClock, TrackedTab, TransitionPlan,
    TransitionPreconditionInput, TransitionReason, TransitionRejection,
    check_rust_engine_agreement, classify_discard_tier, discarded_tab_slot_key,
    evaluate_timer_transition, is_valid_lifecycle_edge, rank_discard_candidates,
    validate_transition_preconditions, verify_post_transition_invariants,
};
pub use mock_engine::{MockEngine, MockEngineConfig};
pub use pdfium::{
    FPDF_RENDER_LIMITEDIMAGECACHE, PDFIUM_DEFAULT_RESIDENT_ESTIMATE_BYTES, PDFIUM_REQUIRED_SYMBOLS,
    PdfiumBackend, PdfiumDynamicLoader, PdfiumError, RenderedPdfPage, SimulatedPdfiumBackend,
};
pub use security::{
    AntiPhishingError, CanonicalUrl, LocalPrefixDb, Sha256, Sha512, UrlSafetyVerdict,
    canonicalize_url, ed25519_public_key_from_seed, ed25519_sign, ed25519_verify_strict,
    expand_host_path_expressions, expression_prefix_u32, sha256, sha256_prefix_u32,
};
pub use thread_affinity::{
    ThreadAffine, ThreadAffineArena, ThreadAffinityError, ThreadAffinityGuard,
};
pub use traits::{
    BookmarkRecord, ChromeSurface, ChromeView, DownloadRecord, FilterAction, FilterEngine,
    FilterRequest, HistoryRecord, PasswordRecord, StorageBackend, StorageError,
};
pub use updater::{
    DELTA_PATCH_MAGIC, DELTA_PATCH_VERSION, SignedDeltaUpdater, SignedUpdateManifest,
    UpdateManifest, UpdateSwapReport, UpdaterError, apply_delta_patch, create_delta_patch,
};
