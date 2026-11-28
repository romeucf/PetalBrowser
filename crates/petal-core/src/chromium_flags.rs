//! Audited Chromium 159 `//content` command-line flag builder & validator.
//!
//! Generates deterministic, OS- and RAM-tier-adaptive startup flag vectors targeting real
//! Chromium 159 (`159.0.8154.34`) `//content`, `//base`, `//cc`, `//gpu`, `//media`, `//net`,
//! and `//ui` switches and `base::Feature` parameters across Windows, Linux, and macOS while
//! enforcing Section 5C bloat exclusions and Petal's PSS memory budgets.
//!
//! Every emitted switch is validated against [`VERIFIED_CHROMIUM_159_SWITCHES`], every enabled
//! feature against [`VERIFIED_ENABLED_FEATURES`], every disabled feature against
//! [`VERIFIED_DISABLED_FEATURES`], and every `--js-flags` token against [`VERIFIED_V8_JS_FLAGS`]
//! so zero invented or `//chrome`-only silently-ignored switches can ship.

use std::collections::HashSet;
use std::fmt;

use crate::budget::{
    HTTP_MEMORY_CACHE_DEFAULT_BYTES, HTTP_MEMORY_CACHE_MAX_BYTES, HTTP_MEMORY_CACHE_MIN_BYTES,
};
use crate::pressure::contract::{GIB, HardwareProfile, ProcessIsolationMode, RamTier};

/// Verified real Chromium 159 (`159.0.8154.34`) `//content`-active command-line switch names
/// (without leading `--`).
///
/// Every entry maps directly to an upstream Chromium switch read by stripped `//content`
/// (`base/base_switches.cc`, `cc/base/switches.cc`, `content/public/common/content_switches.cc`,
/// `gpu/config/gpu_switches.cc`, `ui/gl/gl_switches.cc`, or `ui/ozone/public/ozone_switches.cc`).
///
/// `//chrome`-only switches (e.g. `--disable-background-networking`, `--disable-domain-reliability`,
/// `--disable-preconnect`, `--dns-prefetch-disable`, `--no-pings`) and `//components/metrics`
/// switches (`--metrics-recording-only`) are intentionally excluded because stripped `//content`
/// silently ignores them; those behaviors are enforced natively via `ConfigureNetworkContextParams`,
/// `OverrideWebPreferences` (`hyperlink_auditing_enabled = false`), `args.base.gn`, and
/// `base::Feature` disables.
pub const VERIFIED_CHROMIUM_159_SWITCHES: &[&str] = &[
    "disable-features",
    "enable-features",
    "enable-gpu-rasterization",
    "enable-native-gpu-memory-buffers",
    "enable-skia-graphite",
    "enable-zero-copy",
    "js-flags",
    "ozone-platform-hint",
    "renderer-process-limit",
    "site-per-process",
    "use-angle",
];

/// Compatibility alias for [`VERIFIED_CHROMIUM_159_SWITCHES`].
pub const VERIFIED_CHROMIUM_134_SWITCHES: &[&str] = VERIFIED_CHROMIUM_159_SWITCHES;

/// Verified real Chromium 159 `//content`/`//gpu`/`//media`/`//net` `base::Feature` names
/// permitted inside `--enable-features=...`.
pub const VERIFIED_ENABLED_FEATURES: &[&str] = &[
    "SkiaGraphite",
    "BackForwardCache",
    "NetworkServiceInProcess",
    "MediaFoundationD3D11VideoCapture",
    "Vulkan",
    "AcceleratedVideoDecodeLinuxGL",
    "VideoToolboxVideoDecoder",
    "ThirdPartyStoragePartitioning",
];

/// Verified real V8 flags permitted inside Chromium's `--js-flags=...` switch
/// (`v8/src/flags/flag-definitions.h`).
pub const VERIFIED_V8_JS_FLAGS: &[&str] = &[
    "--optimize-for-size",
    "--max-semi-space-size",
    "--max-old-space-size",
    "--memory-reducer",
    "--memory-reducer-for-small-heaps",
];

/// Section 5C & memory-waste Chromium 159 `//content`/Blink/network `base::Feature`s permanently
/// disabled on every platform and tier.
///
/// - `SpareRendererForSitePerProcess` (`content/public/common/content_features.cc`): eliminates
///   30–50 MB idle spare renderer PSS.
/// - `Prerender2` (`third_party/blink/public/common/features.cc`): disables speculative prerender.
/// - `PrivacySandboxAdsAPIsOverride` (`content/public/common/content_features.cc`),
///   `BrowsingTopics`, `InterestGroupStorage`, `Fledge`, `ConversionMeasurement`,
///   `AttributionReporting` (`third_party/blink/public/common/features.cc` /
///   `services/network/public/cpp/features.cc`): disables all Privacy Sandbox APIs.
pub const PERMANENTLY_DISABLED_FEATURES: &[&str] = &[
    "SpareRendererForSitePerProcess",
    "Prerender2",
    "PrivacySandboxAdsAPIsOverride",
    "BrowsingTopics",
    "InterestGroupStorage",
    "Fledge",
    "ConversionMeasurement",
    "AttributionReporting",
];

/// Verified real Chromium 159 `//content` `base::Feature` names permitted inside
/// `--disable-features=...`.
pub const VERIFIED_DISABLED_FEATURES: &[&str] = PERMANENTLY_DISABLED_FEATURES;

/// Section 5C bloat & memory-waste features that MUST NEVER appear in `--enable-features=...`.
pub const FORBIDDEN_ENABLED_FEATURES: &[&str] = &[
    "SpareRendererForSitePerProcess",
    "Prerender2",
    "PrivacySandboxAdsAPIsOverride",
    "TopicsAPI",
    "BrowsingTopics",
    "InterestGroupStorage",
    "Fledge",
    "ConversionMeasurement",
    "AttributionReporting",
    "PreloadMediaEngagementData",
    "OptimizationHints",
    "AutofillServerCommunication",
    "FieldTrial",
];

/// Target desktop operating system governing ANGLE, Ozone, and video decode flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetOs {
    /// Windows 10/11 (`--use-angle=d3d11`, `MediaFoundationD3D11VideoCapture`).
    Windows,
    /// Linux Wayland/X11 (`--ozone-platform-hint=auto`, `--use-angle=vulkan`, `Vulkan`,
    /// `AcceleratedVideoDecodeLinuxGL`).
    Linux,
    /// macOS Apple Silicon / Intel (`--use-angle=metal`, `VideoToolboxVideoDecoder`).
    MacOs,
}

impl TargetOs {
    /// Returns the compile-time target OS for the current host build.
    pub const fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            Self::Linux
        }
    }

    /// Returns a lowercase human-readable platform identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::MacOs => "macos",
        }
    }
}

/// V8 heap & GC tuning parameters serialized into Chromium's `--js-flags=...` switch.
///
/// Note: V8 pointer compression (`v8_enable_pointer_compression = true`) is compiled in via
/// `chromium/config/args.base.gn` and requires no runtime flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct V8HeapTuning {
    /// Pass `--optimize-for-size` to reduce compiled code and heap metadata footprint.
    pub optimize_for_size: bool,
    /// Young-generation semi-space ceiling in MiB (`--max-semi-space-size=<N>`).
    pub max_semi_space_size_mb: u32,
    /// Old-generation heap ceiling in MiB (`--max-old-space-size=<N>`).
    pub max_old_space_size_mb: u32,
    /// Pass `--memory-reducer` for idle GC heap shrinking.
    pub memory_reducer: bool,
    /// Pass `--memory-reducer-for-small-heaps` so small/background tabs also shrink promptly.
    pub memory_reducer_for_small_heaps: bool,
}

impl V8HeapTuning {
    /// Selects deterministic V8 heap caps tuned to `tier`.
    pub const fn for_ram_tier(tier: RamTier) -> Self {
        match tier {
            RamTier::ExtremeLowRam => Self {
                optimize_for_size: true,
                max_semi_space_size_mb: 4,
                max_old_space_size_mb: 256,
                memory_reducer: true,
                memory_reducer_for_small_heaps: true,
            },
            RamTier::UltraLowRam => Self {
                optimize_for_size: true,
                max_semi_space_size_mb: 8,
                max_old_space_size_mb: 512,
                memory_reducer: true,
                memory_reducer_for_small_heaps: true,
            },
            RamTier::Balanced => Self {
                optimize_for_size: true,
                max_semi_space_size_mb: 8,
                max_old_space_size_mb: 768,
                memory_reducer: true,
                memory_reducer_for_small_heaps: true,
            },
            RamTier::StrictIsolation => Self {
                optimize_for_size: true,
                max_semi_space_size_mb: 16,
                max_old_space_size_mb: 1024,
                memory_reducer: true,
                memory_reducer_for_small_heaps: true,
            },
        }
    }

    /// Formats the space-delimited value passed to `--js-flags=<value>`.
    pub fn to_js_flags_value(self) -> String {
        let mut tokens = Vec::with_capacity(5);
        if self.optimize_for_size {
            tokens.push("--optimize-for-size".to_owned());
        }
        tokens.push(format!(
            "--max-semi-space-size={}",
            self.max_semi_space_size_mb
        ));
        tokens.push(format!(
            "--max-old-space-size={}",
            self.max_old_space_size_mb
        ));
        if self.memory_reducer {
            tokens.push("--memory-reducer".to_owned());
        }
        if self.memory_reducer_for_small_heaps {
            tokens.push("--memory-reducer-for-small-heaps".to_owned());
        }
        tokens.join(" ")
    }
}

/// Real Chromium `BackForwardCache` `base::Feature` parameters (`content/browser/renderer_host/back_forward_cache_impl.cc`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackForwardCacheParams {
    /// Maximum cached pages (`cache_size`).
    pub cache_size: u32,
    /// Maximum foreground cached pages (`foreground_cache_size`).
    pub foreground_cache_size: u32,
    /// Time-to-live before eviction in seconds (`TimeToLiveInBackForwardCacheInSeconds`).
    pub ttl_seconds: u32,
}

impl BackForwardCacheParams {
    /// Selects RAM-bounded `BackForwardCache` limits per [`RamTier`].
    pub const fn for_ram_tier(tier: RamTier) -> Self {
        match tier {
            RamTier::ExtremeLowRam => Self {
                cache_size: 1,
                foreground_cache_size: 0,
                ttl_seconds: 30,
            },
            RamTier::UltraLowRam => Self {
                cache_size: 1,
                foreground_cache_size: 1,
                ttl_seconds: 60,
            },
            RamTier::Balanced => Self {
                cache_size: 2,
                foreground_cache_size: 1,
                ttl_seconds: 120,
            },
            RamTier::StrictIsolation => Self {
                cache_size: 3,
                foreground_cache_size: 1,
                ttl_seconds: 180,
            },
        }
    }

    /// Formats the inline Chromium `base::FeatureList` specification
    /// (`BackForwardCache:cache_size/<C>/foreground_cache_size/<F>/TimeToLiveInBackForwardCacheInSeconds/<T>`).
    pub fn to_feature_spec(self) -> String {
        format!(
            "BackForwardCache:cache_size/{}/foreground_cache_size/{}/TimeToLiveInBackForwardCacheInSeconds/{}",
            self.cache_size, self.foreground_cache_size, self.ttl_seconds
        )
    }
}

/// Rust-side mirror of Petal's `cc::ManagedMemoryPolicy` compositor tile budgets.
///
/// Hidden/background tabs ALWAYS enforce `0` bytes (`CUTOFF_ALLOW_NOTHING`) and `0` resources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileMemoryPolicySpec {
    /// Compositor tile byte budget for hidden/background tabs (invariantly `0` bytes).
    pub hidden_tab_bytes_limit: usize,
    /// Compositor resource count ceiling for hidden/background tabs (invariantly `0`).
    pub hidden_tab_num_resources_limit: usize,
    /// Compositor tile byte budget for an active visible tab.
    pub active_tab_bytes_limit: usize,
}

impl TileMemoryPolicySpec {
    /// Returns the tier-scaled active tile budget paired with strict `0 B` hidden-tab eviction.
    pub const fn for_ram_tier(tier: RamTier) -> Self {
        let active_tab_bytes_limit = match tier {
            RamTier::ExtremeLowRam => 32 * 1024 * 1024,
            RamTier::UltraLowRam => 64 * 1024 * 1024,
            RamTier::Balanced => 96 * 1024 * 1024,
            RamTier::StrictIsolation => 128 * 1024 * 1024,
        };
        Self {
            hidden_tab_bytes_limit: 0,
            hidden_tab_num_resources_limit: 0,
            active_tab_bytes_limit,
        }
    }
}

/// Complete configuration used to synthesize and audit Chromium 159 startup flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChromiumFlagConfig {
    /// Target operating system.
    pub os: TargetOs,
    /// Detected or simulated host [`HardwareProfile`].
    pub hardware_profile: HardwareProfile,
    /// Unified Memory Architecture / zero-copy GPU rasterization toggle (default `true`).
    pub is_uma_gpu: bool,
    /// Enable Skia Graphite (`--enable-skia-graphite` + `SkiaGraphite` feature; default `true`).
    pub enable_skia_graphite: bool,
    /// Hard HTTP `MemoryCache` ceiling in bytes (`8..=16 MiB`; default `8 MiB`).
    pub memory_cache_cap_bytes: usize,
}

impl ChromiumFlagConfig {
    /// Constructs a [`ChromiumFlagConfig`] with Petal's defaults for `(os, hardware_profile)`.
    pub const fn for_profile(os: TargetOs, hardware_profile: HardwareProfile) -> Self {
        Self {
            os,
            hardware_profile,
            is_uma_gpu: true,
            enable_skia_graphite: true,
            memory_cache_cap_bytes: HTTP_MEMORY_CACHE_DEFAULT_BYTES,
        }
    }

    /// Convenience constructor for a simulated `ram_gib` host on `os`.
    pub const fn for_ram_gib(
        os: TargetOs,
        ram_gib: u64,
        opt_in_in_process_network_service: bool,
    ) -> Self {
        let total = ram_gib.saturating_mul(GIB);
        let avail = total / 2;
        let profile =
            HardwareProfile::from_ram_bytes(total, avail, opt_in_in_process_network_service);
        Self::for_profile(os, profile)
    }

    /// Returns the tier-matched [`V8HeapTuning`].
    pub const fn v8_tuning(self) -> V8HeapTuning {
        V8HeapTuning::for_ram_tier(self.hardware_profile.ram_tier)
    }

    /// Returns the tier-matched [`BackForwardCacheParams`].
    pub const fn bfcache_params(self) -> BackForwardCacheParams {
        BackForwardCacheParams::for_ram_tier(self.hardware_profile.ram_tier)
    }

    /// Returns the tier-matched [`TileMemoryPolicySpec`].
    pub const fn tile_memory_policy(self) -> TileMemoryPolicySpec {
        TileMemoryPolicySpec::for_ram_tier(self.hardware_profile.ram_tier)
    }
}

/// Errors produced when validating or auditing a Chromium command-line flag vector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlagAuditError {
    /// Requested HTTP `MemoryCache` cap violates the constitutional 8–16 MiB range.
    InvalidMemoryCacheCap {
        /// Caller-supplied cap in bytes.
        requested: usize,
        /// Constitutional lower bound (`8 MiB`).
        min: usize,
        /// Constitutional upper bound (`16 MiB`).
        max: usize,
    },
    /// Encountered a switch not present in [`VERIFIED_CHROMIUM_159_SWITCHES`] (invented or
    /// `//chrome`-only silently-ignored switch).
    UnknownOrInventedSwitch(String),
    /// A single-valued switch (`--enable-features`, `--disable-features`, `--js-flags`, etc.)
    /// was emitted more than once (Chromium silently drops earlier occurrences).
    DuplicateSwitch(String),
    /// A Section 5C forbidden bloat feature was enabled via `--enable-features=`.
    ForbiddenFeatureEnabled(String),
    /// A mandatory feature was missing from `--enable-features=` or `--disable-features=`.
    MissingRequiredFeature {
        /// Affected switch (`--enable-features` or `--disable-features`).
        flag: &'static str,
        /// Missing feature identifier.
        feature: &'static str,
    },
    /// An unverified or malformed token appeared inside `--js-flags=`.
    InvalidJsFlag(String),
    /// Malformed, duplicated, unverified, or out-of-range `base::Feature` / param entry.
    InvalidFeatureParam(String),
    /// Flag vector contradicts the active [`HardwareProfile`] isolation, graphics, or policy rules.
    PolicyViolation(String),
}

impl fmt::Display for FlagAuditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMemoryCacheCap {
                requested,
                min,
                max,
            } => write!(
                f,
                "MemoryCache cap {requested} bytes outside allowed {min}..={max} byte range"
            ),
            Self::UnknownOrInventedSwitch(sw) => {
                write!(f, "unknown or ignored Chromium 159 //content switch: {sw}")
            }
            Self::DuplicateSwitch(sw) => write!(f, "duplicate Chromium switch: --{sw}"),
            Self::ForbiddenFeatureEnabled(feat) => {
                write!(f, "forbidden Section 5C feature enabled: {feat}")
            }
            Self::MissingRequiredFeature { flag, feature } => {
                write!(f, "missing required feature `{feature}` in {flag}")
            }
            Self::InvalidJsFlag(token) => write!(f, "invalid or unverified V8 js-flag: {token}"),
            Self::InvalidFeatureParam(msg) => write!(f, "invalid Chromium feature param: {msg}"),
            Self::PolicyViolation(msg) => write!(f, "Chromium flag policy violation: {msg}"),
        }
    }
}

impl std::error::Error for FlagAuditError {}

/// Synthesizes and self-audits the exact Chromium 159 `//content` command-line flag vector for
/// `config`.
pub fn build_chromium_flags(config: &ChromiumFlagConfig) -> Result<Vec<String>, FlagAuditError> {
    validate_memory_cache_cap(config)?;

    let profile = config.hardware_profile;
    let v8 = config.v8_tuning();
    let bfcache = config.bfcache_params();

    let mut flags = Vec::with_capacity(12);

    // 1. Real Chromium renderer process limit (`switches::kRendererProcessLimit`).
    flags.push(format!(
        "--renderer-process-limit={}",
        profile.max_renderers
    ));

    // 2. Strict site isolation ONLY on >= 14.5 GiB systems (`switches::kSitePerProcess`).
    if profile.isolation_mode == ProcessIsolationMode::StrictSiteIsolation {
        flags.push("--site-per-process".to_owned());
    }

    // 3. Real V8 heap/GC discipline (`switches::kJavaScriptFlags`).
    flags.push(format!("--js-flags={}", v8.to_js_flags_value()));

    // 4. Graphics backend: Skia Graphite + OS ANGLE/Ozone + UMA zero-copy rasterization.
    if config.enable_skia_graphite {
        flags.push("--enable-skia-graphite".to_owned());
    }
    match config.os {
        TargetOs::Windows => {
            flags.push("--use-angle=d3d11".to_owned());
        }
        TargetOs::Linux => {
            flags.push("--ozone-platform-hint=auto".to_owned());
            flags.push("--use-angle=vulkan".to_owned());
        }
        TargetOs::MacOs => {
            flags.push("--use-angle=metal".to_owned());
        }
    }
    if config.is_uma_gpu {
        flags.push("--enable-zero-copy".to_owned());
        flags.push("--enable-gpu-rasterization".to_owned());
        flags.push("--enable-native-gpu-memory-buffers".to_owned());
    }

    // 5. Consolidated single `--enable-features=...` (never duplicate in Chromium CommandLine).
    let mut enabled_features: Vec<String> = Vec::with_capacity(7);
    if config.enable_skia_graphite {
        enabled_features.push("SkiaGraphite".to_owned());
    }
    enabled_features.push(bfcache.to_feature_spec());
    if profile.network_service_in_process {
        // Real Chromium 159 feature (`features::kNetworkServiceInProcess`), strictly gated to 4 GB opt-in.
        enabled_features.push("NetworkServiceInProcess".to_owned());
    }
    match config.os {
        TargetOs::Windows => {
            enabled_features.push("MediaFoundationD3D11VideoCapture".to_owned());
        }
        TargetOs::Linux => {
            enabled_features.push("Vulkan".to_owned());
            enabled_features.push("AcceleratedVideoDecodeLinuxGL".to_owned());
        }
        TargetOs::MacOs => {
            enabled_features.push("VideoToolboxVideoDecoder".to_owned());
        }
    }
    enabled_features.push("ThirdPartyStoragePartitioning".to_owned());
    flags.push(format!("--enable-features={}", enabled_features.join(",")));

    // 6. Consolidated single `--disable-features=...` (SpareRenderer + Section 5C //content features).
    flags.push(format!(
        "--disable-features={}",
        PERMANENTLY_DISABLED_FEATURES.join(",")
    ));

    audit_chromium_flags(&flags, config)?;
    Ok(flags)
}

/// Audits an arbitrary Chromium command-line flag vector against real Chromium 159 `//content`
/// switches, valueless switch hygiene, duplicate-switch safety, V8 `--js-flags`,
/// `BackForwardCache` params, verified feature allowlists, Section 5C exclusions, and the active
/// [`HardwareProfile`].
pub fn audit_chromium_flags(
    flags: &[String],
    config: &ChromiumFlagConfig,
) -> Result<(), FlagAuditError> {
    validate_memory_cache_cap(config)?;

    let mut seen_switches: HashSet<&str> = HashSet::with_capacity(flags.len());
    let mut enable_features_val: Option<&str> = None;
    let mut disable_features_val: Option<&str> = None;
    let mut js_flags_val: Option<&str> = None;
    let mut renderer_limit_val: Option<usize> = None;
    let mut use_angle_val: Option<&str> = None;
    let mut ozone_hint_val: Option<&str> = None;
    let mut has_site_per_process = false;
    let mut observed_gfx = ObservedGraphicsFlags::default();

    for raw in flags {
        let Some(stripped) = raw.strip_prefix("--") else {
            return Err(FlagAuditError::UnknownOrInventedSwitch(raw.clone()));
        };
        let (name, value) = match stripped.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (stripped, None),
        };

        if !VERIFIED_CHROMIUM_159_SWITCHES.contains(&name) {
            return Err(FlagAuditError::UnknownOrInventedSwitch(raw.clone()));
        }
        if !seen_switches.insert(name) {
            return Err(FlagAuditError::DuplicateSwitch(name.to_owned()));
        }

        match name {
            "enable-features" => enable_features_val = value,
            "disable-features" => disable_features_val = value,
            "js-flags" => js_flags_val = value,
            "use-angle" => use_angle_val = value,
            "ozone-platform-hint" => ozone_hint_val = value,
            "site-per-process" => {
                reject_unexpected_value(name, value)?;
                has_site_per_process = true;
            }
            "enable-skia-graphite" => {
                reject_unexpected_value(name, value)?;
                observed_gfx.skia_graphite_switch = true;
            }
            "enable-zero-copy" => {
                reject_unexpected_value(name, value)?;
                observed_gfx.zero_copy = true;
            }
            "enable-gpu-rasterization" => {
                reject_unexpected_value(name, value)?;
                observed_gfx.gpu_rasterization = true;
            }
            "enable-native-gpu-memory-buffers" => {
                reject_unexpected_value(name, value)?;
                observed_gfx.native_gpu_memory_buffers = true;
            }
            "renderer-process-limit" => {
                let parsed = value
                    .ok_or_else(|| {
                        FlagAuditError::PolicyViolation(
                            "--renderer-process-limit requires a positive integer value".to_owned(),
                        )
                    })?
                    .parse::<usize>()
                    .map_err(|_| {
                        FlagAuditError::PolicyViolation(format!(
                            "invalid --renderer-process-limit value in {raw}"
                        ))
                    })?;
                if parsed == 0 {
                    return Err(FlagAuditError::PolicyViolation(
                        "--renderer-process-limit must be >= 1".to_owned(),
                    ));
                }
                renderer_limit_val = Some(parsed);
            }
            _ => {}
        }
    }

    audit_renderer_and_isolation(config, renderer_limit_val, has_site_per_process)?;
    audit_graphics_and_platform(config, use_angle_val, ozone_hint_val, observed_gfx)?;
    audit_js_flags(config, js_flags_val)?;
    let enabled_names = audit_enabled_features(config, enable_features_val)?;
    let disabled_names = audit_disabled_features(disable_features_val)?;
    audit_no_feature_overlap(&enabled_names, &disabled_names)?;

    Ok(())
}

fn validate_memory_cache_cap(config: &ChromiumFlagConfig) -> Result<(), FlagAuditError> {
    if !(HTTP_MEMORY_CACHE_MIN_BYTES..=HTTP_MEMORY_CACHE_MAX_BYTES)
        .contains(&config.memory_cache_cap_bytes)
    {
        return Err(FlagAuditError::InvalidMemoryCacheCap {
            requested: config.memory_cache_cap_bytes,
            min: HTTP_MEMORY_CACHE_MIN_BYTES,
            max: HTTP_MEMORY_CACHE_MAX_BYTES,
        });
    }
    Ok(())
}

fn reject_unexpected_value(name: &str, value: Option<&str>) -> Result<(), FlagAuditError> {
    if let Some(val) = value {
        return Err(FlagAuditError::PolicyViolation(format!(
            "boolean Chromium switch --{name} must not carry a value (`={val}`)"
        )));
    }
    Ok(())
}

#[derive(Debug, Default, Clone, Copy)]
#[allow(clippy::struct_excessive_bools)]
struct ObservedGraphicsFlags {
    skia_graphite_switch: bool,
    zero_copy: bool,
    gpu_rasterization: bool,
    native_gpu_memory_buffers: bool,
}

fn audit_graphics_and_platform(
    config: &ChromiumFlagConfig,
    use_angle_val: Option<&str>,
    ozone_hint_val: Option<&str>,
    observed: ObservedGraphicsFlags,
) -> Result<(), FlagAuditError> {
    if observed.skia_graphite_switch != config.enable_skia_graphite {
        return Err(FlagAuditError::PolicyViolation(format!(
            "--enable-skia-graphite presence ({}) disagrees with config.enable_skia_graphite ({})",
            observed.skia_graphite_switch, config.enable_skia_graphite
        )));
    }

    let expected_angle = match config.os {
        TargetOs::Windows => "d3d11",
        TargetOs::Linux => "vulkan",
        TargetOs::MacOs => "metal",
    };
    if use_angle_val != Some(expected_angle) {
        return Err(FlagAuditError::PolicyViolation(format!(
            "expected --use-angle={expected_angle} for {}, found {use_angle_val:?}",
            config.os.as_str()
        )));
    }

    if config.os == TargetOs::Linux {
        if !matches!(ozone_hint_val, Some("auto" | "wayland" | "x11")) {
            return Err(FlagAuditError::PolicyViolation(format!(
                "Linux requires valid --ozone-platform-hint (auto|wayland|x11), found {ozone_hint_val:?}"
            )));
        }
    } else if ozone_hint_val.is_some() {
        return Err(FlagAuditError::PolicyViolation(format!(
            "--ozone-platform-hint is only valid on Linux, found on {}",
            config.os.as_str()
        )));
    }

    if config.is_uma_gpu {
        if !(observed.zero_copy && observed.gpu_rasterization && observed.native_gpu_memory_buffers)
        {
            return Err(FlagAuditError::PolicyViolation(
                "UMA zero-copy config requires --enable-zero-copy, --enable-gpu-rasterization, and --enable-native-gpu-memory-buffers"
                    .to_owned(),
            ));
        }
    } else if observed.zero_copy || observed.gpu_rasterization || observed.native_gpu_memory_buffers
    {
        return Err(FlagAuditError::PolicyViolation(
            "non-UMA config must not emit UMA zero-copy rasterization switches".to_owned(),
        ));
    }

    Ok(())
}

fn audit_renderer_and_isolation(
    config: &ChromiumFlagConfig,
    renderer_limit_val: Option<usize>,
    has_site_per_process: bool,
) -> Result<(), FlagAuditError> {
    let expected_limit = config.hardware_profile.max_renderers;
    if renderer_limit_val != Some(expected_limit) {
        return Err(FlagAuditError::PolicyViolation(format!(
            "expected --renderer-process-limit={expected_limit}, found {renderer_limit_val:?}"
        )));
    }

    let expect_strict =
        config.hardware_profile.isolation_mode == ProcessIsolationMode::StrictSiteIsolation;
    if has_site_per_process != expect_strict {
        return Err(FlagAuditError::PolicyViolation(format!(
            "--site-per-process presence ({has_site_per_process}) disagrees with isolation_mode {:?}",
            config.hardware_profile.isolation_mode
        )));
    }
    Ok(())
}

fn audit_js_flags(
    config: &ChromiumFlagConfig,
    js_flags_val: Option<&str>,
) -> Result<(), FlagAuditError> {
    let raw = js_flags_val.ok_or_else(|| FlagAuditError::InvalidJsFlag("<missing>".to_owned()))?;
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    if tokens.is_empty() {
        return Err(FlagAuditError::InvalidJsFlag("<empty>".to_owned()));
    }

    let expected = config.v8_tuning();
    let mut seen_js_flags: HashSet<&str> = HashSet::with_capacity(tokens.len());
    let mut semi_space_mb: Option<u32> = None;
    let mut old_space_mb: Option<u32> = None;

    for token in tokens {
        let (key, val) = match token.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (token, None),
        };
        if !VERIFIED_V8_JS_FLAGS.contains(&key) {
            return Err(FlagAuditError::InvalidJsFlag(token.to_owned()));
        }
        if !seen_js_flags.insert(key) {
            return Err(FlagAuditError::InvalidJsFlag(format!(
                "duplicate V8 flag: {key}"
            )));
        }
        if matches!(key, "--max-semi-space-size" | "--max-old-space-size") {
            let num = val
                .and_then(|v| v.parse::<u32>().ok())
                .ok_or_else(|| FlagAuditError::InvalidJsFlag(token.to_owned()))?;
            if num == 0 {
                return Err(FlagAuditError::InvalidJsFlag(token.to_owned()));
            }
            if key == "--max-semi-space-size" {
                semi_space_mb = Some(num);
            } else {
                old_space_mb = Some(num);
            }
        } else if val.is_some() {
            return Err(FlagAuditError::InvalidJsFlag(token.to_owned()));
        }
    }

    if semi_space_mb != Some(expected.max_semi_space_size_mb) {
        return Err(FlagAuditError::InvalidJsFlag(format!(
            "expected --max-semi-space-size={}, found {semi_space_mb:?}",
            expected.max_semi_space_size_mb
        )));
    }
    if old_space_mb != Some(expected.max_old_space_size_mb) {
        return Err(FlagAuditError::InvalidJsFlag(format!(
            "expected --max-old-space-size={}, found {old_space_mb:?}",
            expected.max_old_space_size_mb
        )));
    }
    if expected.optimize_for_size && !seen_js_flags.contains("--optimize-for-size") {
        return Err(FlagAuditError::InvalidJsFlag(
            "missing required --optimize-for-size".to_owned(),
        ));
    }
    if expected.memory_reducer && !seen_js_flags.contains("--memory-reducer") {
        return Err(FlagAuditError::InvalidJsFlag(
            "missing required --memory-reducer".to_owned(),
        ));
    }
    if expected.memory_reducer_for_small_heaps
        && !seen_js_flags.contains("--memory-reducer-for-small-heaps")
    {
        return Err(FlagAuditError::InvalidJsFlag(
            "missing required --memory-reducer-for-small-heaps".to_owned(),
        ));
    }

    Ok(())
}

fn audit_enabled_features<'a>(
    config: &ChromiumFlagConfig,
    enable_features_val: Option<&'a str>,
) -> Result<HashSet<&'a str>, FlagAuditError> {
    let raw = enable_features_val.ok_or(FlagAuditError::MissingRequiredFeature {
        flag: "--enable-features",
        feature: "BackForwardCache",
    })?;

    let mut enabled_names: HashSet<&'a str> = HashSet::new();
    let mut has_skia_graphite = false;
    let mut has_bfcache = false;
    let mut has_network_in_process = false;

    for entry in raw.split(',') {
        if entry.is_empty() {
            return Err(FlagAuditError::InvalidFeatureParam(
                "empty feature entry in --enable-features".to_owned(),
            ));
        }
        let (feature_name, params) = match entry.split_once(':') {
            Some((name, p)) => (name, Some(p)),
            None => (entry, None),
        };

        if FORBIDDEN_ENABLED_FEATURES.contains(&feature_name) {
            return Err(FlagAuditError::ForbiddenFeatureEnabled(
                feature_name.to_owned(),
            ));
        }
        if !VERIFIED_ENABLED_FEATURES.contains(&feature_name) {
            return Err(FlagAuditError::InvalidFeatureParam(format!(
                "unverified Chromium 159 //content enabled feature: {feature_name}"
            )));
        }
        if !enabled_names.insert(feature_name) {
            return Err(FlagAuditError::InvalidFeatureParam(format!(
                "duplicate feature `{feature_name}` in --enable-features"
            )));
        }

        match feature_name {
            "SkiaGraphite" => {
                reject_unexpected_feature_params(feature_name, params)?;
                has_skia_graphite = true;
            }
            "NetworkServiceInProcess" => {
                reject_unexpected_feature_params(feature_name, params)?;
                has_network_in_process = true;
            }
            "BackForwardCache" => {
                audit_bfcache_params(params)?;
                has_bfcache = true;
            }
            _ => {
                reject_unexpected_feature_params(feature_name, params)?;
            }
        }
    }

    if config.enable_skia_graphite && !has_skia_graphite {
        return Err(FlagAuditError::MissingRequiredFeature {
            flag: "--enable-features",
            feature: "SkiaGraphite",
        });
    }
    if !config.enable_skia_graphite && has_skia_graphite {
        return Err(FlagAuditError::PolicyViolation(
            "SkiaGraphite enabled in --enable-features while config.enable_skia_graphite is false"
                .to_owned(),
        ));
    }
    if !has_bfcache {
        return Err(FlagAuditError::MissingRequiredFeature {
            flag: "--enable-features",
            feature: "BackForwardCache",
        });
    }

    audit_os_specific_enabled_features(config.os, &enabled_names)?;

    if has_network_in_process {
        if config.hardware_profile.ram_tier != RamTier::ExtremeLowRam
            || !config.hardware_profile.network_service_in_process
        {
            return Err(FlagAuditError::PolicyViolation(
                "NetworkServiceInProcess is only permitted on ExtremeLowRam (<= 5 GiB) with explicit opt-in"
                    .to_owned(),
            ));
        }
    } else if config.hardware_profile.network_service_in_process {
        return Err(FlagAuditError::MissingRequiredFeature {
            flag: "--enable-features",
            feature: "NetworkServiceInProcess",
        });
    }

    Ok(enabled_names)
}

fn reject_unexpected_feature_params(
    feature_name: &str,
    params: Option<&str>,
) -> Result<(), FlagAuditError> {
    if let Some(p) = params {
        return Err(FlagAuditError::InvalidFeatureParam(format!(
            "feature `{feature_name}` does not accept inline params (`:{p}`)"
        )));
    }
    Ok(())
}

fn audit_os_specific_enabled_features(
    os: TargetOs,
    enabled_names: &HashSet<&str>,
) -> Result<(), FlagAuditError> {
    let win_only = enabled_names.contains("MediaFoundationD3D11VideoCapture");
    let linux_only =
        enabled_names.contains("Vulkan") || enabled_names.contains("AcceleratedVideoDecodeLinuxGL");
    let mac_only = enabled_names.contains("VideoToolboxVideoDecoder");

    match os {
        TargetOs::Windows => {
            if linux_only || mac_only {
                return Err(FlagAuditError::PolicyViolation(
                    "Windows --enable-features must not contain Linux/macOS media/GPU features"
                        .to_owned(),
                ));
            }
        }
        TargetOs::Linux => {
            if win_only || mac_only {
                return Err(FlagAuditError::PolicyViolation(
                    "Linux --enable-features must not contain Windows/macOS media features"
                        .to_owned(),
                ));
            }
        }
        TargetOs::MacOs => {
            if win_only || linux_only {
                return Err(FlagAuditError::PolicyViolation(
                    "macOS --enable-features must not contain Windows/Linux media/GPU features"
                        .to_owned(),
                ));
            }
        }
    }
    Ok(())
}

fn audit_bfcache_params(params: Option<&str>) -> Result<(), FlagAuditError> {
    let raw = params.ok_or_else(|| {
        FlagAuditError::InvalidFeatureParam(
            "BackForwardCache must specify explicit cache_size/foreground_cache_size/TimeToLiveInBackForwardCacheInSeconds params"
                .to_owned(),
        )
    })?;
    let parts: Vec<&str> = raw.split('/').collect();
    if parts.len() < 2 || !parts.len().is_multiple_of(2) {
        return Err(FlagAuditError::InvalidFeatureParam(format!(
            "BackForwardCache params must be key/value pairs: {raw}"
        )));
    }

    let mut seen_keys: HashSet<&str> = HashSet::with_capacity(3);
    let mut cache_size: Option<u32> = None;
    let mut foreground_cache_size: Option<u32> = None;
    let mut ttl_seconds: Option<u32> = None;

    for pair in parts.chunks_exact(2) {
        let key = pair[0];
        if !seen_keys.insert(key) {
            return Err(FlagAuditError::InvalidFeatureParam(format!(
                "duplicate BackForwardCache param key: {key}"
            )));
        }
        let val = pair[1].parse::<u32>().map_err(|_| {
            FlagAuditError::InvalidFeatureParam(format!(
                "non-integer BackForwardCache param `{key}`=`{}`",
                pair[1]
            ))
        })?;
        match key {
            "cache_size" => cache_size = Some(val),
            "foreground_cache_size" => foreground_cache_size = Some(val),
            "TimeToLiveInBackForwardCacheInSeconds" => ttl_seconds = Some(val),
            other => {
                return Err(FlagAuditError::InvalidFeatureParam(format!(
                    "unverified BackForwardCache param key: {other}"
                )));
            }
        }
    }

    let Some(cs) = cache_size else {
        return Err(FlagAuditError::InvalidFeatureParam(
            "BackForwardCache missing `cache_size`".to_owned(),
        ));
    };
    let Some(fg) = foreground_cache_size else {
        return Err(FlagAuditError::InvalidFeatureParam(
            "BackForwardCache missing `foreground_cache_size`".to_owned(),
        ));
    };
    let Some(ttl) = ttl_seconds else {
        return Err(FlagAuditError::InvalidFeatureParam(
            "BackForwardCache missing `TimeToLiveInBackForwardCacheInSeconds`".to_owned(),
        ));
    };

    if cs == 0 || cs > 6 || fg > cs || ttl == 0 || ttl > 600 {
        return Err(FlagAuditError::InvalidFeatureParam(format!(
            "BackForwardCache params out of memory-safe bounds: cache_size={cs}, foreground_cache_size={fg}, ttl={ttl}"
        )));
    }
    Ok(())
}

fn audit_disabled_features<'a>(
    disable_features_val: Option<&'a str>,
) -> Result<HashSet<&'a str>, FlagAuditError> {
    let raw = disable_features_val.ok_or(FlagAuditError::MissingRequiredFeature {
        flag: "--disable-features",
        feature: "SpareRendererForSitePerProcess",
    })?;
    let mut disabled: HashSet<&'a str> = HashSet::new();
    for entry in raw.split(',') {
        if entry.is_empty() {
            return Err(FlagAuditError::InvalidFeatureParam(
                "empty feature entry in --disable-features".to_owned(),
            ));
        }
        if !VERIFIED_DISABLED_FEATURES.contains(&entry) {
            return Err(FlagAuditError::InvalidFeatureParam(format!(
                "unverified Chromium 159 //content disabled feature: {entry}"
            )));
        }
        if !disabled.insert(entry) {
            return Err(FlagAuditError::InvalidFeatureParam(format!(
                "duplicate feature `{entry}` in --disable-features"
            )));
        }
    }
    for required in PERMANENTLY_DISABLED_FEATURES {
        if !disabled.contains(required) {
            return Err(FlagAuditError::MissingRequiredFeature {
                flag: "--disable-features",
                feature: required,
            });
        }
    }
    Ok(disabled)
}

fn audit_no_feature_overlap(
    enabled: &HashSet<&str>,
    disabled: &HashSet<&str>,
) -> Result<(), FlagAuditError> {
    for feature in enabled {
        if disabled.contains(feature) {
            return Err(FlagAuditError::PolicyViolation(format!(
                "feature `{feature}` appears in both --enable-features and --disable-features"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_audits_all_four_reference_targets() {
        for (os, gib) in [
            (TargetOs::Windows, 4),
            (TargetOs::Windows, 8),
            (TargetOs::Linux, 8),
            (TargetOs::MacOs, 16),
        ] {
            let cfg = ChromiumFlagConfig::for_ram_gib(os, gib, false);
            let flags = build_chromium_flags(&cfg).expect("reference target must pass self-audit");
            assert!(
                flags
                    .iter()
                    .any(|f| f.contains("SpareRendererForSitePerProcess"))
            );
            assert!(flags.iter().any(|f| f.contains("SkiaGraphite")));
            assert!(flags.iter().any(|f| f == "--enable-zero-copy"));
        }
    }

    #[test]
    fn rejects_invented_and_chrome_only_switches() {
        let cfg = ChromiumFlagConfig::for_ram_gib(TargetOs::Windows, 8, false);
        let baseline = build_chromium_flags(&cfg).expect("baseline valid");
        for bogus in [
            "--in-process-network-service",
            "--disable-background-networking",
            "--disable-preconnect",
            "--no-pings",
        ] {
            let mut flags = baseline.clone();
            flags.push(bogus.to_owned());
            assert!(matches!(
                audit_chromium_flags(&flags, &cfg),
                Err(FlagAuditError::UnknownOrInventedSwitch(_))
            ));
        }
    }
}
