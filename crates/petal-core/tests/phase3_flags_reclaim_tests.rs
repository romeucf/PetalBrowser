//! Phase 3.3 end-to-end integration tests for Petal Browser's audited Chromium 159 startup flag
//! builder, cross-platform OS virtual-memory reclamation wrappers (`EmptyWorkingSet`,
//! `MADV_FREE`, macOS `MADV_FREE_REUSABLE` -> `PROT_NONE`), and Chromium `//content` /
//! `//partition_alloc` C++ hook contracts.

#![forbid(unsafe_code)]

use std::fs;
use std::path::PathBuf;

use petal_core::budget::{
    HTTP_MEMORY_CACHE_DEFAULT_BYTES, HTTP_MEMORY_CACHE_MAX_BYTES, HTTP_MEMORY_CACHE_MIN_BYTES,
};
use petal_core::chromium_flags::{
    BackForwardCacheParams, ChromiumFlagConfig, FlagAuditError, PERMANENTLY_DISABLED_FEATURES,
    TargetOs, TileMemoryPolicySpec, V8HeapTuning, audit_chromium_flags, build_chromium_flags,
};
use petal_core::pressure::contract::{GIB, HardwareProfile, ProcessIsolationMode, RamTier};
use petal_core::reclaim::{
    DARWIN_EACCES, DEFAULT_PAGE_SIZE_BYTES, LINUX_EACCES, LINUX_EINVAL, LINUX_ENOSYS, LINUX_EPERM,
    LINUX_MADV_DONTNEED, LINUX_MADV_FREE, LinuxMadviseSyscalls, MACOS_ARM64_PAGE_SIZE_BYTES,
    MACOS_MADV_FREE_REUSABLE, MACOS_MADV_FREE_REUSE, MacOsVmSyscalls, POSIX_PROT_NONE,
    POSIX_PROT_READ, POSIX_PROT_READ_WRITE, PageRegion, ReclaimError, ReclaimOp, ReclaimStrategy,
    WIN32_ERROR_ACCESS_DENIED, WIN32_ERROR_INVALID_HANDLE, WIN32_ERROR_INVALID_PARAMETER,
    WIN32_ERROR_PRIVILEGE_NOT_HELD, WIN32_RECLAIM_ACCESS_MASK, Win32ReclaimSyscalls,
    decommit_macos_range_with, decommit_macos_region_with, reclaim_linux_range_with,
    reclaim_linux_region_with, recommit_macos_range_with, recommit_macos_region_with,
    trim_current_process_working_set_with, trim_process_working_set_with,
    verify_macos_decommit_ordering, verify_macos_recommit_ordering,
};

#[test]
fn reference_chromium_flag_vectors_audit_and_print() {
    let targets = [
        ("4 GB Windows", TargetOs::Windows, 4_u64),
        ("8 GB Windows", TargetOs::Windows, 8_u64),
        ("8 GB Linux", TargetOs::Linux, 8_u64),
        ("16 GB macOS", TargetOs::MacOs, 16_u64),
    ];

    for (label, os, gib) in targets {
        let cfg = ChromiumFlagConfig::for_ram_gib(os, gib, false);
        let flags = build_chromium_flags(&cfg).expect("reference target must build & self-audit");

        println!("=== {label} ({} switches) ===", flags.len());
        for flag in &flags {
            println!("  {flag}");
        }

        // Common audited invariants across every platform & RAM tier.
        assert!(flags.iter().any(|f| f == "--enable-skia-graphite"));
        assert!(flags.iter().any(|f| f == "--enable-zero-copy"));
        assert!(flags.iter().any(|f| f == "--enable-gpu-rasterization"));
        assert!(
            flags
                .iter()
                .any(|f| f == "--enable-native-gpu-memory-buffers")
        );

        let enable_feat = flags
            .iter()
            .find(|f| f.starts_with("--enable-features="))
            .expect("consolidated --enable-features");
        assert!(enable_feat.contains("SkiaGraphite"));
        assert!(enable_feat.contains("BackForwardCache:cache_size/"));
        assert!(!enable_feat.contains("NetworkServiceInProcess"));

        let disable_feat = flags
            .iter()
            .find(|f| f.starts_with("--disable-features="))
            .expect("consolidated --disable-features");
        for feat in PERMANENTLY_DISABLED_FEATURES {
            assert!(
                disable_feat.contains(feat),
                "{label} missing disabled feature {feat}"
            );
        }

        // Platform & tier-specific exact assertions.
        match (os, gib) {
            (TargetOs::Windows, 4) => {
                assert_eq!(cfg.hardware_profile.ram_tier, RamTier::ExtremeLowRam);
                assert!(flags.iter().any(|f| f == "--renderer-process-limit=3"));
                assert!(!flags.iter().any(|f| f == "--site-per-process"));
                assert!(flags.iter().any(|f| f == "--use-angle=d3d11"));
                assert!(flags.iter().any(|f| {
                    f == "--js-flags=--optimize-for-size --max-semi-space-size=4 --max-old-space-size=256 --memory-reducer --memory-reducer-for-small-heaps"
                }));
                assert!(enable_feat.contains(
                    "BackForwardCache:cache_size/1/foreground_cache_size/0/TimeToLiveInBackForwardCacheInSeconds/30"
                ));
                assert!(enable_feat.contains("MediaFoundationD3D11VideoCapture"));
            }
            (TargetOs::Windows, 8) => {
                assert_eq!(cfg.hardware_profile.ram_tier, RamTier::UltraLowRam);
                assert!(flags.iter().any(|f| f == "--renderer-process-limit=4"));
                assert!(!flags.iter().any(|f| f == "--site-per-process"));
                assert!(flags.iter().any(|f| f == "--use-angle=d3d11"));
                assert!(flags.iter().any(|f| {
                    f == "--js-flags=--optimize-for-size --max-semi-space-size=8 --max-old-space-size=512 --memory-reducer --memory-reducer-for-small-heaps"
                }));
                assert!(enable_feat.contains(
                    "BackForwardCache:cache_size/1/foreground_cache_size/1/TimeToLiveInBackForwardCacheInSeconds/60"
                ));
            }
            (TargetOs::Linux, 8) => {
                assert_eq!(cfg.hardware_profile.ram_tier, RamTier::UltraLowRam);
                assert!(flags.iter().any(|f| f == "--renderer-process-limit=4"));
                assert!(!flags.iter().any(|f| f == "--site-per-process"));
                assert!(flags.iter().any(|f| f == "--ozone-platform-hint=auto"));
                assert!(flags.iter().any(|f| f == "--use-angle=vulkan"));
                assert!(enable_feat.contains("Vulkan"));
                assert!(enable_feat.contains("AcceleratedVideoDecodeLinuxGL"));
            }
            (TargetOs::MacOs, 16) => {
                assert_eq!(cfg.hardware_profile.ram_tier, RamTier::StrictIsolation);
                assert_eq!(
                    cfg.hardware_profile.isolation_mode,
                    ProcessIsolationMode::StrictSiteIsolation
                );
                assert!(flags.iter().any(|f| f == "--renderer-process-limit=10"));
                assert!(flags.iter().any(|f| f == "--site-per-process"));
                assert!(flags.iter().any(|f| f == "--use-angle=metal"));
                assert!(flags.iter().any(|f| {
                    f == "--js-flags=--optimize-for-size --max-semi-space-size=16 --max-old-space-size=1024 --memory-reducer --memory-reducer-for-small-heaps"
                }));
                assert!(enable_feat.contains(
                    "BackForwardCache:cache_size/3/foreground_cache_size/1/TimeToLiveInBackForwardCacheInSeconds/180"
                ));
                assert!(enable_feat.contains("VideoToolboxVideoDecoder"));
                assert!(!enable_feat.contains("VideoToolboxAv1Decoding"));
                assert!(!enable_feat.contains("SharedMemoryDocumentCookieVersioning"));
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn network_service_in_process_uses_real_feature_and_only_on_4gb_opt_in() {
    let opt_in_4gb = ChromiumFlagConfig::for_ram_gib(TargetOs::Windows, 4, true);
    let flags_4gb = build_chromium_flags(&opt_in_4gb).expect("4 GB opt-in must audit cleanly");
    let enable_4gb = flags_4gb
        .iter()
        .find(|f| f.starts_with("--enable-features="))
        .expect("enable-features");
    assert!(enable_4gb.contains("NetworkServiceInProcess"));
    assert!(
        !flags_4gb
            .iter()
            .any(|f| f.contains("in-process-network-service"))
    );

    // Higher RAM tiers ignore opt-in and never enable NetworkServiceInProcess.
    for gib in [8_u64, 12_u64, 16_u64] {
        let cfg = ChromiumFlagConfig::for_ram_gib(TargetOs::Windows, gib, true);
        assert!(!cfg.hardware_profile.network_service_in_process);
        let flags = build_chromium_flags(&cfg).expect("higher tier must audit cleanly");
        assert!(!flags.iter().any(|f| f.contains("NetworkServiceInProcess")));
    }
}

#[test]
fn flag_auditor_rejects_invented_duplicate_and_forbidden_switches() {
    let cfg = ChromiumFlagConfig::for_ram_gib(TargetOs::Windows, 8, false);
    let baseline = build_chromium_flags(&cfg).expect("baseline valid");

    // 1. Invented / //chrome-only silently-ignored switches MUST fail audit.
    for bogus in [
        "--in-process-network-service",
        "--enable-accelerated-video-decode",
        "--petal-max-renderers=4",
        "--disable-background-networking",
        "--disable-domain-reliability",
        "--disable-preconnect",
        "--dns-prefetch-disable",
        "--metrics-recording-only",
        "--no-pings",
        "not-a-switch",
    ] {
        let mut mutated = baseline.clone();
        mutated.push(bogus.to_owned());
        assert!(
            matches!(
                audit_chromium_flags(&mutated, &cfg),
                Err(FlagAuditError::UnknownOrInventedSwitch(_))
            ),
            "auditor must reject invented/ignored switch {bogus}"
        );
    }

    // 1b. Valueless boolean switches with attached `=<val>` MUST fail audit.
    for bad_bool_switch in [
        ("--enable-zero-copy", "--enable-zero-copy=false"),
        ("--enable-skia-graphite", "--enable-skia-graphite=0"),
    ] {
        let mut mutated = baseline.clone();
        if let Some(entry) = mutated.iter_mut().find(|f| f == &bad_bool_switch.0) {
            *entry = bad_bool_switch.1.to_owned();
        }
        assert!(
            matches!(
                audit_chromium_flags(&mutated, &cfg),
                Err(FlagAuditError::PolicyViolation(_))
            ),
            "auditor must reject valued boolean switch {}",
            bad_bool_switch.1
        );
    }

    // 2. Duplicate switches MUST fail audit.
    let mut dup = baseline.clone();
    dup.push("--enable-features=SkiaGraphite".to_owned());
    assert!(matches!(
        audit_chromium_flags(&dup, &cfg),
        Err(FlagAuditError::DuplicateSwitch(ref name)) if name == "enable-features"
    ));

    // 3. Forbidden Section 5C features in --enable-features MUST fail audit.
    let mut forbidden = baseline;
    if let Some(entry) = forbidden
        .iter_mut()
        .find(|f| f.starts_with("--enable-features="))
    {
        entry.push_str(",SpareRendererForSitePerProcess");
    }
    assert!(matches!(
        audit_chromium_flags(&forbidden, &cfg),
        Err(FlagAuditError::ForbiddenFeatureEnabled(ref feat))
            if feat == "SpareRendererForSitePerProcess"
    ));
}

#[test]
fn flag_auditor_rejects_unverified_features_and_config_mismatches() {
    let cfg = ChromiumFlagConfig::for_ram_gib(TargetOs::Windows, 8, false);
    let baseline = build_chromium_flags(&cfg).expect("baseline valid");

    // 1. Invented/unverified features in --enable-features or --disable-features MUST fail audit.
    for bogus_enabled in [
        "SharedMemoryDocumentCookieVersioning",
        "VideoToolboxAv1Decoding",
        "TotallyBogusFeature",
    ] {
        let mut bad = baseline.clone();
        if let Some(entry) = bad.iter_mut().find(|f| f.starts_with("--enable-features=")) {
            entry.push(',');
            entry.push_str(bogus_enabled);
        }
        assert!(
            matches!(
                audit_chromium_flags(&bad, &cfg),
                Err(FlagAuditError::InvalidFeatureParam(_))
            ),
            "auditor must reject unverified enabled feature {bogus_enabled}"
        );
    }
    let mut bogus_disabled = baseline.clone();
    if let Some(entry) = bogus_disabled
        .iter_mut()
        .find(|f| f.starts_with("--disable-features="))
    {
        entry.push_str(",TopicsAPI");
    }
    assert!(matches!(
        audit_chromium_flags(&bogus_disabled, &cfg),
        Err(FlagAuditError::InvalidFeatureParam(_))
    ));

    // 2. Cross-OS media feature (e.g. macOS VideoToolboxVideoDecoder on Windows) MUST fail audit.
    let mut wrong_os_feat = baseline.clone();
    if let Some(entry) = wrong_os_feat
        .iter_mut()
        .find(|f| f.starts_with("--enable-features="))
    {
        entry.push_str(",VideoToolboxVideoDecoder");
    }
    assert!(matches!(
        audit_chromium_flags(&wrong_os_feat, &cfg),
        Err(FlagAuditError::PolicyViolation(_))
    ));

    // 3. Symmetric config audit: non-UMA config rejects UMA flags, direct audit checks cache bounds.
    let mut non_uma_cfg = cfg;
    non_uma_cfg.is_uma_gpu = false;
    assert!(matches!(
        audit_chromium_flags(&baseline, &non_uma_cfg),
        Err(FlagAuditError::PolicyViolation(_))
    ));
    let mut bad_cap_cfg = cfg;
    bad_cap_cfg.memory_cache_cap_bytes = 1024;
    assert!(matches!(
        audit_chromium_flags(&baseline, &bad_cap_cfg),
        Err(FlagAuditError::InvalidMemoryCacheCap { .. })
    ));

    // 4. Overlapping feature in both --enable-features and --disable-features MUST fail audit.
    let mut overlap = baseline;
    if let Some(entry) = overlap
        .iter_mut()
        .find(|f| f.starts_with("--disable-features="))
    {
        entry.push_str(",SkiaGraphite");
    }
    assert!(matches!(
        audit_chromium_flags(&overlap, &cfg),
        Err(FlagAuditError::InvalidFeatureParam(_) | FlagAuditError::PolicyViolation(_))
    ));
}

#[test]
fn flag_auditor_rejects_malformed_js_flags_bfcache_and_cache_bounds() {
    let cfg = ChromiumFlagConfig::for_ram_gib(TargetOs::Windows, 8, false);
    let baseline = build_chromium_flags(&cfg).expect("baseline valid");

    // 1. Invalid V8 --js-flags (unknown flag, zero size, bool with value, duplicate, incomplete/wrong tier).
    for bad_js in [
        "--js-flags=--invented-v8-flag",
        "--js-flags=--max-semi-space-size=0",
        "--js-flags=--optimize-for-size=true",
        "--js-flags=--memory-reducer --memory-reducer",
        "--js-flags=--memory-reducer",
        "--js-flags=--optimize-for-size --max-semi-space-size=16 --max-old-space-size=1024 --memory-reducer --memory-reducer-for-small-heaps",
    ] {
        let mut bad = baseline.clone();
        if let Some(entry) = bad.iter_mut().find(|f| f.starts_with("--js-flags=")) {
            *entry = bad_js.to_owned();
        }
        assert!(
            matches!(
                audit_chromium_flags(&bad, &cfg),
                Err(FlagAuditError::InvalidJsFlag(_))
            ),
            "auditor must reject {bad_js}"
        );
    }

    // 2. Malformed, duplicated, or out-of-bounds BackForwardCache params.
    for bad_bfc in [
        "BackForwardCache",
        "BackForwardCache:cache_size/0/foreground_cache_size/0/TimeToLiveInBackForwardCacheInSeconds/60",
        "BackForwardCache:cache_size/1/foreground_cache_size/2/TimeToLiveInBackForwardCacheInSeconds/60",
        "BackForwardCache:cache_size/1/foreground_cache_size/1/TimeToLiveInBackForwardCacheInSeconds/999",
        "BackForwardCache:cache_size/1/unknown_key/1/TimeToLiveInBackForwardCacheInSeconds/60",
        "BackForwardCache:cache_size/999/cache_size/1/foreground_cache_size/1/TimeToLiveInBackForwardCacheInSeconds/60",
    ] {
        let mut bad = baseline.clone();
        if let Some(entry) = bad.iter_mut().find(|f| f.starts_with("--enable-features=")) {
            *entry = format!(
                "--enable-features=SkiaGraphite,{bad_bfc},MediaFoundationD3D11VideoCapture"
            );
        }
        assert!(
            matches!(
                audit_chromium_flags(&bad, &cfg),
                Err(FlagAuditError::InvalidFeatureParam(_))
            ),
            "auditor must reject {bad_bfc}"
        );
    }

    // 3. Invalid HTTP MemoryCache cap outside 8..=16 MiB.
    let mut bad_cache_low = cfg;
    bad_cache_low.memory_cache_cap_bytes = HTTP_MEMORY_CACHE_MIN_BYTES - 1;
    assert!(matches!(
        build_chromium_flags(&bad_cache_low),
        Err(FlagAuditError::InvalidMemoryCacheCap { .. })
    ));

    let mut bad_cache_high = cfg;
    bad_cache_high.memory_cache_cap_bytes = HTTP_MEMORY_CACHE_MAX_BYTES + 1;
    assert!(matches!(
        build_chromium_flags(&bad_cache_high),
        Err(FlagAuditError::InvalidMemoryCacheCap { .. })
    ));

    // Valid max cap (16 MiB) and default cap (8 MiB) succeed.
    let mut max_cache = cfg;
    max_cache.memory_cache_cap_bytes = HTTP_MEMORY_CACHE_MAX_BYTES;
    assert!(build_chromium_flags(&max_cache).is_ok());
    assert_eq!(cfg.memory_cache_cap_bytes, HTTP_MEMORY_CACHE_DEFAULT_BYTES);
}

#[test]
fn tile_memory_policy_enforces_zero_bytes_for_hidden_tabs_across_all_tiers() {
    for tier in [
        RamTier::ExtremeLowRam,
        RamTier::UltraLowRam,
        RamTier::Balanced,
        RamTier::StrictIsolation,
    ] {
        let policy = TileMemoryPolicySpec::for_ram_tier(tier);
        assert_eq!(policy.hidden_tab_bytes_limit, 0);
        assert_eq!(policy.hidden_tab_num_resources_limit, 0);
        assert!(policy.active_tab_bytes_limit >= 32 * 1024 * 1024);
        assert!(policy.active_tab_bytes_limit <= 128 * 1024 * 1024);

        let v8 = V8HeapTuning::for_ram_tier(tier);
        assert!(v8.optimize_for_size);
        assert!(v8.memory_reducer);
        assert!(v8.memory_reducer_for_small_heaps);

        let bfc = BackForwardCacheParams::for_ram_tier(tier);
        assert!(bfc.cache_size >= 1 && bfc.foreground_cache_size <= bfc.cache_size);
    }
}

// ============================================================================
// Windows EmptyWorkingSet Wrapper Tests (Mock + Live Win11)
// ============================================================================

struct MockWin32 {
    open_result: Result<usize, i32>,
    empty_result: Result<(), i32>,
    fallback_result: Result<(), i32>,
    opened_requests: Vec<(u32, u32)>,
    empty_calls: usize,
    fallback_calls: usize,
    closed_handles: Vec<usize>,
}

impl MockWin32 {
    const fn new(
        open_result: Result<usize, i32>,
        empty_result: Result<(), i32>,
        fallback_result: Result<(), i32>,
    ) -> Self {
        Self {
            open_result,
            empty_result,
            fallback_result,
            opened_requests: Vec::new(),
            empty_calls: 0,
            fallback_calls: 0,
            closed_handles: Vec::new(),
        }
    }
}

impl Win32ReclaimSyscalls for MockWin32 {
    fn open_process(&mut self, desired_access: u32, pid: u32) -> Result<usize, i32> {
        self.opened_requests.push((desired_access, pid));
        self.open_result
    }

    fn empty_working_set(&mut self, _handle: usize) -> Result<(), i32> {
        self.empty_calls += 1;
        self.empty_result
    }

    fn set_process_working_set_size_ex_trim(&mut self, _handle: usize) -> Result<(), i32> {
        self.fallback_calls += 1;
        self.fallback_result
    }

    fn close_handle(&mut self, handle: usize) -> Result<(), i32> {
        self.closed_handles.push(handle);
        Ok(())
    }
}

#[test]
fn win32_reclaim_handles_primary_and_reserved_pids() {
    // 1. Current process primary success: never calls OpenProcess or CloseHandle.
    let mut mock = MockWin32::new(Ok(0), Ok(()), Ok(()));
    let outcome = trim_current_process_working_set_with(&mut mock).expect("current trim succeeds");
    assert_eq!(outcome.platform, "windows");
    assert_eq!(outcome.strategy, ReclaimStrategy::Win32EmptyWorkingSet);
    assert!(!outcome.fallback_used);
    assert_eq!(
        outcome.operations_executed,
        vec![ReclaimOp::Win32EmptyWorkingSet {
            handle_is_current: true
        }]
    );
    assert!(mock.opened_requests.is_empty());
    assert!(mock.closed_handles.is_empty());

    // 2. Remote PID primary success: least-privilege mask + guaranteed CloseHandle.
    let mut mock = MockWin32::new(Ok(0xBEEF), Ok(()), Ok(()));
    let outcome = trim_process_working_set_with(9100, &mut mock).expect("remote trim succeeds");
    assert_eq!(
        mock.opened_requests,
        vec![(WIN32_RECLAIM_ACCESS_MASK, 9100)]
    );
    assert_eq!(mock.closed_handles, vec![0xBEEF]);
    assert_eq!(
        outcome.operations_executed,
        vec![
            ReclaimOp::Win32OpenProcess {
                pid: 9100,
                desired_access: WIN32_RECLAIM_ACCESS_MASK,
            },
            ReclaimOp::Win32EmptyWorkingSet {
                handle_is_current: false,
            },
            ReclaimOp::Win32CloseHandle,
        ]
    );

    // 3. Reserved system PIDs (0 and 4) rejected before OpenProcess.
    let mut mock = MockWin32::new(Ok(0xBEEF), Ok(()), Ok(()));
    assert_eq!(
        trim_process_working_set_with(0, &mut mock),
        Err(ReclaimError::InvalidTargetPid(0))
    );
    assert_eq!(
        trim_process_working_set_with(4, &mut mock),
        Err(ReclaimError::InvalidTargetPid(4))
    );
    assert!(mock.opened_requests.is_empty());
}

#[test]
fn win32_reclaim_handles_access_denied_fallback_and_close_handle_cleanup() {
    // 1. OpenProcess ERROR_ACCESS_DENIED (5) -> AccessDenied, no CloseHandle needed.
    let mut mock = MockWin32::new(Err(WIN32_ERROR_ACCESS_DENIED), Ok(()), Ok(()));
    assert!(matches!(
        trim_process_working_set_with(5000, &mut mock),
        Err(ReclaimError::AccessDenied {
            api: "OpenProcess",
            os_code: WIN32_ERROR_ACCESS_DENIED,
            ..
        })
    ));
    assert_eq!(mock.empty_calls, 0);
    assert!(mock.closed_handles.is_empty());

    // 2. EmptyWorkingSet ERROR_PRIVILEGE_NOT_HELD (1314) -> AccessDenied, NO futile fallback,
    //    AND remote handle is STILL closed!
    let mut mock = MockWin32::new(Ok(0xCAFE), Err(WIN32_ERROR_PRIVILEGE_NOT_HELD), Ok(()));
    assert!(matches!(
        trim_process_working_set_with(5001, &mut mock),
        Err(ReclaimError::AccessDenied {
            api: "EmptyWorkingSet",
            os_code: WIN32_ERROR_PRIVILEGE_NOT_HELD,
            ..
        })
    ));
    assert_eq!(mock.fallback_calls, 0);
    assert_eq!(mock.closed_handles, vec![0xCAFE]);

    // 3. EmptyWorkingSet non-permission failure -> SetProcessWorkingSetSizeEx fallback succeeds + CloseHandle.
    let mut mock = MockWin32::new(Ok(0xD00D), Err(WIN32_ERROR_INVALID_PARAMETER), Ok(()));
    let outcome = trim_process_working_set_with(5002, &mut mock).expect("fallback must succeed");
    assert_eq!(
        outcome.strategy,
        ReclaimStrategy::Win32SetProcessWorkingSetSizeExFallback
    );
    assert!(outcome.fallback_used);
    assert_eq!(mock.empty_calls, 1);
    assert_eq!(mock.fallback_calls, 1);
    assert_eq!(mock.closed_handles, vec![0xD00D]);
    assert_eq!(
        outcome.operations_executed,
        vec![
            ReclaimOp::Win32OpenProcess {
                pid: 5002,
                desired_access: WIN32_RECLAIM_ACCESS_MASK,
            },
            ReclaimOp::Win32EmptyWorkingSet {
                handle_is_current: false,
            },
            ReclaimOp::Win32SetProcessWorkingSetSizeExFallback {
                handle_is_current: false,
            },
            ReclaimOp::Win32CloseHandle,
        ]
    );

    // 4. Double failure (EmptyWorkingSet + SetProcessWorkingSetSizeEx both fail) -> OsError
    //    preserving primary error context + CloseHandle.
    let mut mock = MockWin32::new(
        Ok(0xF00D),
        Err(WIN32_ERROR_INVALID_PARAMETER),
        Err(8), // ERROR_NOT_ENOUGH_MEMORY
    );
    let double_err = trim_process_working_set_with(5003, &mut mock).unwrap_err();
    assert!(matches!(
        double_err,
        ReclaimError::OsError {
            api: "SetProcessWorkingSetSizeEx",
            os_code: 8,
            ref message,
        } if message.contains("87")
    ));
    assert_eq!(mock.closed_handles, vec![0xF00D]);

    // 5. ERROR_INVALID_HANDLE (6) skips futile fallback AND still closes handle.
    let mut invalid_handle_mock =
        MockWin32::new(Ok(0xDEAD), Err(WIN32_ERROR_INVALID_HANDLE), Ok(()));
    assert!(matches!(
        trim_process_working_set_with(5004, &mut invalid_handle_mock),
        Err(ReclaimError::OsError {
            api: "EmptyWorkingSet",
            os_code: WIN32_ERROR_INVALID_HANDLE,
            ..
        })
    ));
    assert_eq!(invalid_handle_mock.fallback_calls, 0);
    assert_eq!(invalid_handle_mock.closed_handles, vec![0xDEAD]);

    // 6. Null handle returned from OpenProcess is rejected before EmptyWorkingSet/CloseHandle.
    let mut null_handle_mock = MockWin32::new(Ok(0), Ok(()), Ok(()));
    assert!(matches!(
        trim_process_working_set_with(5005, &mut null_handle_mock),
        Err(ReclaimError::OsError {
            api: "OpenProcess",
            os_code: WIN32_ERROR_INVALID_HANDLE,
            ..
        })
    ));
    assert_eq!(null_handle_mock.empty_calls, 0);
    assert!(null_handle_mock.closed_handles.is_empty());
}

// ============================================================================
// Linux MADV_FREE / MADV_DONTNEED Fallback Wrapper Tests
// ============================================================================

struct MockLinux {
    madv_free_result: Result<(), i32>,
    madv_dontneed_result: Result<(), i32>,
    recorded: Vec<(usize, usize, i32)>,
}

impl LinuxMadviseSyscalls for MockLinux {
    fn madvise(&mut self, addr: usize, len: usize, advice: i32) -> Result<(), i32> {
        self.recorded.push((addr, len, advice));
        if advice == LINUX_MADV_FREE {
            self.madv_free_result
        } else {
            self.madv_dontneed_result
        }
    }
}

#[test]
fn linux_madv_free_primary_and_madv_dontneed_fallback_and_validation() {
    let region = PageRegion::new(0x100_000, 65_536, DEFAULT_PAGE_SIZE_BYTES).expect("valid region");

    // 1. Primary MADV_FREE success.
    let mut mock = MockLinux {
        madv_free_result: Ok(()),
        madv_dontneed_result: Ok(()),
        recorded: Vec::new(),
    };
    let outcome = reclaim_linux_region_with(region, &mut mock).expect("MADV_FREE succeeds");
    assert_eq!(outcome.platform, "linux");
    assert_eq!(outcome.strategy, ReclaimStrategy::LinuxMadvFree);
    assert_eq!(outcome.bytes_targeted, 65_536);
    assert!(!outcome.fallback_used);
    assert_eq!(mock.recorded, vec![(0x100_000, 65_536, LINUX_MADV_FREE)]);

    // 2. Fallback to MADV_DONTNEED on EINVAL and ENOSYS.
    for trigger_errno in [LINUX_EINVAL, LINUX_ENOSYS] {
        let mut fb_mock = MockLinux {
            madv_free_result: Err(trigger_errno),
            madv_dontneed_result: Ok(()),
            recorded: Vec::new(),
        };
        let fb = reclaim_linux_region_with(region, &mut fb_mock)
            .expect("MADV_DONTNEED fallback must succeed");
        assert_eq!(fb.strategy, ReclaimStrategy::LinuxMadvDontNeedFallback);
        assert!(fb.fallback_used);
        assert_eq!(
            fb_mock.recorded,
            vec![
                (0x100_000, 65_536, LINUX_MADV_FREE),
                (0x100_000, 65_536, LINUX_MADV_DONTNEED),
            ]
        );
    }

    // 3. EACCES / EPERM returns AccessDenied without fallback.
    for perm_errno in [LINUX_EACCES, LINUX_EPERM] {
        let mut perm_mock = MockLinux {
            madv_free_result: Err(perm_errno),
            madv_dontneed_result: Ok(()),
            recorded: Vec::new(),
        };
        assert!(matches!(
            reclaim_linux_region_with(region, &mut perm_mock),
            Err(ReclaimError::AccessDenied {
                api: "madvise",
                os_code,
                ..
            }) if os_code == perm_errno
        ));
        assert_eq!(perm_mock.recorded.len(), 1);
    }

    // 4. Region validation edge cases: null, zero, unaligned, overflow, bad page size.
    let mut noop = MockLinux {
        madv_free_result: Ok(()),
        madv_dontneed_result: Ok(()),
        recorded: Vec::new(),
    };
    for (addr, len, page_size) in [
        (0, 4096, 4096),
        (0x1000, 0, 4096),
        (0x1001, 4096, 4096),
        (0x1000, 4097, 4096),
        (0x1000, 4096, 3000),
        (usize::MAX - 4095, 8192, 4096),
    ] {
        assert!(matches!(
            reclaim_linux_range_with(addr, len, page_size, &mut noop),
            Err(ReclaimError::InvalidRegion { .. })
        ));
    }
    assert!(noop.recorded.is_empty());
}

// ============================================================================
// macOS MADV_FREE_REUSABLE -> PROT_NONE Explicit Ordering Assertions
// ============================================================================

struct RecordingMacOs {
    madvise_result: Result<(), i32>,
    mprotect_result: Result<(), i32>,
    ops: Vec<ReclaimOp>,
}

impl RecordingMacOs {
    const fn ok() -> Self {
        Self {
            madvise_result: Ok(()),
            mprotect_result: Ok(()),
            ops: Vec::new(),
        }
    }
}

impl MacOsVmSyscalls for RecordingMacOs {
    fn madvise(&mut self, addr: usize, len: usize, advice: i32) -> Result<(), i32> {
        self.ops.push(ReclaimOp::MacOsMadvise { addr, len, advice });
        self.madvise_result
    }

    fn mprotect(&mut self, addr: usize, len: usize, prot: i32) -> Result<(), i32> {
        self.ops.push(ReclaimOp::MacOsMprotect { addr, len, prot });
        self.mprotect_result
    }
}

#[test]
fn macos_decommit_proves_madv_free_reusable_strictly_precedes_prot_none() {
    let addr = 0x200_000;
    let len = MACOS_ARM64_PAGE_SIZE_BYTES * 4;
    let region =
        PageRegion::new(addr, len, MACOS_ARM64_PAGE_SIZE_BYTES).expect("16 KiB aligned region");

    // 1. Decommit sequence: index 0 MUST be MADV_FREE_REUSABLE, index 1 MUST be PROT_NONE.
    let mut rec = RecordingMacOs::ok();
    let decommit = decommit_macos_region_with(region, &mut rec).expect("macOS decommit succeeds");
    assert_eq!(decommit.platform, "macos");
    assert_eq!(
        decommit.strategy,
        ReclaimStrategy::MacOsMadvFreeReusableThenProtNone
    );
    assert_eq!(decommit.bytes_targeted, u64::try_from(len).unwrap_or(0));
    assert!(!decommit.fallback_used);
    assert_eq!(rec.ops.len(), 2);
    assert_eq!(
        rec.ops[0],
        ReclaimOp::MacOsMadvise {
            addr,
            len,
            advice: MACOS_MADV_FREE_REUSABLE,
        }
    );
    assert_eq!(
        rec.ops[1],
        ReclaimOp::MacOsMprotect {
            addr,
            len,
            prot: POSIX_PROT_NONE,
        }
    );
    assert!(verify_macos_decommit_ordering(&rec.ops).is_ok());

    // 2. Recommit sequence: index 0 MUST be PROT_READ|PROT_WRITE, index 1 MUST be MADV_FREE_REUSE.
    let mut rec_restore = RecordingMacOs::ok();
    let recommit =
        recommit_macos_region_with(region, &mut rec_restore).expect("macOS recommit succeeds");
    assert_eq!(
        recommit.strategy,
        ReclaimStrategy::MacOsProtReadWriteThenMadvFreeReuse
    );
    assert_eq!(rec_restore.ops.len(), 2);
    assert_eq!(
        rec_restore.ops[0],
        ReclaimOp::MacOsMprotect {
            addr,
            len,
            prot: POSIX_PROT_READ_WRITE,
        }
    );
    assert_eq!(
        rec_restore.ops[1],
        ReclaimOp::MacOsMadvise {
            addr,
            len,
            advice: MACOS_MADV_FREE_REUSE,
        }
    );
    assert!(verify_macos_recommit_ordering(&rec_restore.ops).is_ok());
}

#[test]
fn macos_ordering_verifier_rejects_reversed_and_mismatched_traces() {
    let addr = 0x200_000;
    let len = MACOS_ARM64_PAGE_SIZE_BYTES * 4;

    // 1. Ordering verifier MUST reject reversed decommit (PROT_NONE before MADV_FREE_REUSABLE).
    let wrong_decommit_order = vec![
        ReclaimOp::MacOsMprotect {
            addr,
            len,
            prot: POSIX_PROT_NONE,
        },
        ReclaimOp::MacOsMadvise {
            addr,
            len,
            advice: MACOS_MADV_FREE_REUSABLE,
        },
    ];
    assert!(matches!(
        verify_macos_decommit_ordering(&wrong_decommit_order),
        Err(ReclaimError::OrderingViolation(_))
    ));

    // 2. Ordering verifier MUST reject mismatched region addresses/lengths and missing steps.
    let mismatched_decommit = vec![
        ReclaimOp::MacOsMadvise {
            addr,
            len,
            advice: MACOS_MADV_FREE_REUSABLE,
        },
        ReclaimOp::MacOsMprotect {
            addr: addr + MACOS_ARM64_PAGE_SIZE_BYTES,
            len,
            prot: POSIX_PROT_NONE,
        },
    ];
    assert!(matches!(
        verify_macos_decommit_ordering(&mismatched_decommit),
        Err(ReclaimError::OrderingViolation(_))
    ));
    assert!(matches!(
        verify_macos_decommit_ordering(&mismatched_decommit[..1]),
        Err(ReclaimError::OrderingViolation(_))
    ));

    // 3. Ordering verifier MUST reject reversed recommit (MADV_FREE_REUSE before PROT_READ|PROT_WRITE).
    let wrong_restore_order = vec![
        ReclaimOp::MacOsMadvise {
            addr,
            len,
            advice: MACOS_MADV_FREE_REUSE,
        },
        ReclaimOp::MacOsMprotect {
            addr,
            len,
            prot: POSIX_PROT_READ_WRITE,
        },
    ];
    assert!(matches!(
        verify_macos_recommit_ordering(&wrong_restore_order),
        Err(ReclaimError::OrderingViolation(_))
    ));
}

#[test]
fn macos_ordering_verifier_rejects_preceding_mprotect_and_trailing_ops() {
    let addr = 0x200_000;
    let len = MACOS_ARM64_PAGE_SIZE_BYTES * 4;

    // 1. Stripping write access with mprotect(PROT_READ) before MADV_FREE_REUSABLE violates XNU invariant.
    let strip_write_before_madv = vec![
        ReclaimOp::MacOsMprotect {
            addr,
            len,
            prot: POSIX_PROT_READ,
        },
        ReclaimOp::MacOsMadvise {
            addr,
            len,
            advice: MACOS_MADV_FREE_REUSABLE,
        },
        ReclaimOp::MacOsMprotect {
            addr,
            len,
            prot: POSIX_PROT_NONE,
        },
    ];
    assert!(matches!(
        verify_macos_decommit_ordering(&strip_write_before_madv),
        Err(ReclaimError::OrderingViolation(_))
    ));

    // 2. Trailing duplicate madvise after PROT_NONE and empty trace MUST fail verification.
    let trailing_madv_after_prot_none = vec![
        ReclaimOp::MacOsMadvise {
            addr,
            len,
            advice: MACOS_MADV_FREE_REUSABLE,
        },
        ReclaimOp::MacOsMprotect {
            addr,
            len,
            prot: POSIX_PROT_NONE,
        },
        ReclaimOp::MacOsMadvise {
            addr,
            len,
            advice: MACOS_MADV_FREE_REUSABLE,
        },
    ];
    assert!(matches!(
        verify_macos_decommit_ordering(&trailing_madv_after_prot_none),
        Err(ReclaimError::OrderingViolation(_))
    ));
    assert!(matches!(
        verify_macos_decommit_ordering(&[]),
        Err(ReclaimError::OrderingViolation(_))
    ));

    // 3. Trailing extra mprotect after recommit MUST fail verification.
    let trailing_restore = vec![
        ReclaimOp::MacOsMprotect {
            addr,
            len,
            prot: POSIX_PROT_READ_WRITE,
        },
        ReclaimOp::MacOsMadvise {
            addr,
            len,
            advice: MACOS_MADV_FREE_REUSE,
        },
        ReclaimOp::MacOsMprotect {
            addr,
            len,
            prot: POSIX_PROT_NONE,
        },
    ];
    assert!(matches!(
        verify_macos_recommit_ordering(&trailing_restore),
        Err(ReclaimError::OrderingViolation(_))
    ));
}

#[test]
fn macos_error_short_circuiting_and_16k_alignment() {
    let addr = 0x200_000;
    let len = MACOS_ARM64_PAGE_SIZE_BYTES * 4;
    let region =
        PageRegion::new(addr, len, MACOS_ARM64_PAGE_SIZE_BYTES).expect("16 KiB aligned region");

    // 1. Error short-circuiting: if Step 1 fails, Step 2 MUST NOT execute.
    let mut fail_madv = RecordingMacOs {
        madvise_result: Err(DARWIN_EACCES),
        mprotect_result: Ok(()),
        ops: Vec::new(),
    };
    assert!(matches!(
        decommit_macos_region_with(region, &mut fail_madv),
        Err(ReclaimError::AccessDenied {
            api: "madvise",
            os_code: DARWIN_EACCES,
            ..
        })
    ));
    assert_eq!(
        fail_madv.ops.len(),
        1,
        "mprotect(PROT_NONE) must NOT run if madvise(MADV_FREE_REUSABLE) failed"
    );

    let mut fail_mprot = RecordingMacOs {
        madvise_result: Ok(()),
        mprotect_result: Err(DARWIN_EACCES),
        ops: Vec::new(),
    };
    assert!(matches!(
        recommit_macos_range_with(addr, len, MACOS_ARM64_PAGE_SIZE_BYTES, &mut fail_mprot),
        Err(ReclaimError::AccessDenied {
            api: "mprotect",
            os_code: DARWIN_EACCES,
            ..
        })
    ));
    assert_eq!(
        fail_mprot.ops.len(),
        1,
        "madvise(MADV_FREE_REUSE) must NOT run if mprotect(PROT_READ|PROT_WRITE) failed"
    );

    // 2. Apple Silicon 16 KiB alignment rejects 4 KiB-only addresses (0x1000).
    let mut dummy = RecordingMacOs::ok();
    assert!(matches!(
        decommit_macos_range_with(
            0x1000,
            MACOS_ARM64_PAGE_SIZE_BYTES,
            MACOS_ARM64_PAGE_SIZE_BYTES,
            &mut dummy,
        ),
        Err(ReclaimError::InvalidRegion { .. })
    ));
    assert!(dummy.ops.is_empty());
}

// ============================================================================
// Chromium //content + //partition_alloc C++ Hook Contract Verification
// ============================================================================

#[test]
fn chromium_cpp_hooks_verify_zero_mb_tiles_partition_alloc_and_zero_forks() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf();

    let reclaim_h = fs::read_to_string(repo_root.join("chromium/src/petal_memory_reclaim.h"))
        .expect("petal_memory_reclaim.h");
    let reclaim_cc = fs::read_to_string(repo_root.join("chromium/src/petal_memory_reclaim.cc"))
        .expect("petal_memory_reclaim.cc");
    let browser_client_cc =
        fs::read_to_string(repo_root.join("chromium/src/petal_content_browser_client.cc"))
            .expect("petal_content_browser_client.cc");
    let main_delegate_cc =
        fs::read_to_string(repo_root.join("chromium/src/petal_main_delegate.cc"))
            .expect("petal_main_delegate.cc");
    let build_gn =
        fs::read_to_string(repo_root.join("chromium/src/BUILD.gn")).expect("chromium/src/BUILD.gn");

    // Hidden-tab 0 MB compositor tile eviction (`cc::ManagedMemoryPolicy`).
    assert!(reclaim_h.contains("kHiddenTabTileBytesLimit = 0u"));
    assert!(reclaim_h.contains("kHiddenTabTileNumResourcesLimit = 0u"));
    assert!(reclaim_cc.contains("SelectTileMemoryPolicyForVisibility"));
    assert!(reclaim_cc.contains("gpu::MemoryAllocation::CUTOFF_ALLOW_NOTHING"));
    assert!(reclaim_cc.contains("UpdateWebContentsVisibility(content::Visibility::HIDDEN)"));
    assert!(reclaim_cc.contains("web_contents->GetVisibility() == content::Visibility::HIDDEN"));
    assert!(reclaim_cc.contains("SetPageFrozen(true)"));

    // PartitionAlloc::MemoryReclaimer::Instance()->ReclaimAll() + ReclaimNormal() via public headers.
    assert!(reclaim_cc.contains("#include \"partition_alloc/memory_reclaimer.h\""));
    assert!(reclaim_cc.contains("PA_BUILDFLAG(USE_PARTITION_ALLOC)"));
    assert!(reclaim_cc.contains("partition_alloc::MemoryReclaimer::Instance()"));
    assert!(reclaim_cc.contains("reclaimer->ReclaimAll()"));
    assert!(reclaim_cc.contains("reclaimer->ReclaimNormal()"));
    assert!(reclaim_cc.contains("base::MemoryPressureListener::NotifyMemoryPressure(level)"));
    assert!(main_delegate_cc.contains("PetalContentRendererClient"));
    assert!(
        main_delegate_cc.contains("PetalContentBrowserClient::ApplyBrowserProcessStartupSwitches")
    );

    // Browser client switches audited: zero invented or //chrome-only ignored switches remain.
    assert!(!browser_client_cc.contains("\"in-process-network-service\""));
    assert!(!browser_client_cc.contains("\"enable-accelerated-video-decode\""));
    assert!(!browser_client_cc.contains("SharedMemoryDocumentCookieVersioning"));
    assert!(!browser_client_cc.contains("VideoToolboxAv1Decoding"));
    assert!(!main_delegate_cc.contains("\"disable-background-networking\""));
    assert!(!main_delegate_cc.contains("\"disable-preconnect\""));
    assert!(!main_delegate_cc.contains("\"no-pings\""));
    assert!(browser_client_cc.contains("switches::kRendererProcessLimit"));
    assert!(browser_client_cc.contains("SpareRendererForSitePerProcess"));
    assert!(browser_client_cc.contains("SkiaGraphite"));
    assert!(browser_client_cc.contains("BackForwardCache:cache_size/"));
    assert!(browser_client_cc.contains("\"enable-zero-copy\""));
    assert!(browser_client_cc.contains("NetworkServiceInProcess"));
    assert!(browser_client_cc.contains("VideoToolboxVideoDecoder"));
    assert!(browser_client_cc.contains("prefs->hyperlink_auditing_enabled = false;"));

    // GN build file wires petal_memory_reclaim + public //cc + //partition_alloc, zero //chrome.
    assert!(build_gn.contains("\"petal_memory_reclaim.cc\""));
    assert!(build_gn.contains("\"//cc\""));
    assert!(
        build_gn.contains(
            "\"//base/allocator/partition_allocator/src/partition_alloc:partition_alloc\""
        )
    );
    let chrome_dep_prefix = concat!("\"", "//chrome");
    let expected_assert_no_deps = format!("assert_no_deps = [ {chrome_dep_prefix}/*\" ]");
    assert!(
        build_gn.contains(&expected_assert_no_deps),
        "chromium/src/BUILD.gn must enforce assert_no_deps on //chrome/*"
    );
    for line in build_gn.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') || trimmed == expected_assert_no_deps {
            continue;
        }
        assert!(
            !trimmed.contains(chrome_dep_prefix),
            "chromium/src/BUILD.gn must never depend on //chrome: {trimmed}"
        );
    }

    // Verify zero //chrome, Blink internal, or V8 internal includes across all C++ hooks.
    for (name, content) in [
        ("petal_memory_reclaim.h", &reclaim_h),
        ("petal_memory_reclaim.cc", &reclaim_cc),
        ("petal_content_browser_client.cc", &browser_client_cc),
        ("petal_main_delegate.cc", &main_delegate_cc),
    ] {
        assert!(
            !content.contains("#include \"chrome/"),
            "{name} must never include //chrome headers"
        );
        assert!(
            !content.contains("#include \"third_party/blink/renderer/"),
            "{name} must never include Blink internal headers"
        );
        assert!(
            !content.contains("#include \"v8/"),
            "{name} must never include V8 internal headers"
        );
    }

    // Confirm HardwareProfile alignment with ChromiumFlagConfig reference tiers.
    let profile_8gb = HardwareProfile::from_ram_bytes(8 * GIB, 4 * GIB, false);
    assert_eq!(profile_8gb.max_renderers, 4);
}
