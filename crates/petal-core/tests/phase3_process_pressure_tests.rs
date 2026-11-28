//! Phase 3 end-to-end integration tests for Petal Browser's adaptive process model,
//! selective site isolation policy, and cross-platform OS memory pressure sensors.

#![forbid(unsafe_code)]

use std::fs;
use std::time::Duration;

use petal_core::engine::{MemoryPressureLevel, ProfileMode, TabId};
use petal_core::pressure::{
    DISPATCH_MEMORYPRESSURE_CRITICAL, DISPATCH_MEMORYPRESSURE_NORMAL, DISPATCH_MEMORYPRESSURE_WARN,
    GIB, HardwareProfile, LinuxMemoryPressureSensor, MemoryPressureMonitor, PressureError,
    ProcessIsolationMode, RamTier, STRICT_ISOLATION_MIN_BYTES, classify_linux_memory_pressure,
    classify_macos_memory_pressure_flags, parse_cgroup_v2_limit, parse_cgroup_v2_ratio,
    parse_proc_meminfo, parse_psi_memory,
};
use petal_core::process_model::{
    AdaptiveProcessModel, IsolationDecision, IsolationReason, OriginSecurityContext,
};

#[test]
fn scenario_b_16gb_and_hardware_reserved_select_strict_site_isolation() {
    let reserved_15_7_gib = (15 * GIB) + (716 * 1024 * 1024);
    assert!(reserved_15_7_gib >= STRICT_ISOLATION_MIN_BYTES);

    for total_bytes in [16 * GIB, reserved_15_7_gib] {
        let model = AdaptiveProcessModel::from_ram_bytes(total_bytes, 10 * GIB, false);
        let profile = model.hardware_profile();

        assert_eq!(profile.ram_tier, RamTier::StrictIsolation);
        assert_eq!(profile.max_live_tabs, 6);
        assert_eq!(profile.max_renderers, 10);
        assert_eq!(
            profile.isolation_mode,
            ProcessIsolationMode::StrictSiteIsolation
        );
        assert!(!profile.network_service_in_process);

        let switches = model.chromium_switches();
        assert!(switches.contains(&"--site-per-process".to_owned()));
        assert!(switches.contains(&"--petal-max-renderers=10".to_owned()));
        assert!(!switches.contains(&"--in-process-network-service".to_owned()));

        assert_eq!(
            model.evaluate_origin(&OriginSecurityContext::public_web("https://reuters.com")),
            IsolationDecision::DedicatedProcess {
                reason: IsolationReason::StrictSiteIsolationProfile,
            }
        );
    }
}

#[test]
fn scenario_c_4gb_extreme_low_ram_and_network_service_opt_in_safety() {
    let default_4gb = AdaptiveProcessModel::from_ram_bytes(4 * GIB, 2 * GIB, false);
    assert_eq!(
        default_4gb.hardware_profile().ram_tier,
        RamTier::ExtremeLowRam
    );
    assert_eq!(default_4gb.hardware_profile().max_renderers, 3);
    assert_eq!(default_4gb.hardware_profile().max_live_tabs, 3);
    assert_eq!(
        default_4gb.hardware_profile().isolation_mode,
        ProcessIsolationMode::SelectiveIsolation
    );
    assert!(!default_4gb.hardware_profile().network_service_in_process);
    assert!(
        !default_4gb
            .chromium_switches()
            .contains(&"--in-process-network-service".to_owned())
    );

    let opted_in_4gb = AdaptiveProcessModel::from_ram_bytes(4 * GIB, 2 * GIB, true);
    assert_eq!(
        opted_in_4gb.hardware_profile().ram_tier,
        RamTier::ExtremeLowRam
    );
    assert!(opted_in_4gb.hardware_profile().network_service_in_process);
    assert!(
        opted_in_4gb
            .chromium_switches()
            .contains(&"--in-process-network-service".to_owned())
    );
    assert!(
        !opted_in_4gb
            .chromium_switches()
            .contains(&"--site-per-process".to_owned())
    );

    // 8 GB, 12 GB, and 16 GB MUST NEVER enable NetworkServiceInProcess even when opt-in is true.
    for higher_ram in [8 * GIB, 12 * GIB, 16 * GIB] {
        let model = AdaptiveProcessModel::from_ram_bytes(higher_ram, 4 * GIB, true);
        assert!(!model.hardware_profile().network_service_in_process);
        assert!(
            !model
                .chromium_switches()
                .contains(&"--in-process-network-service".to_owned())
        );
    }
}

#[test]
fn scenario_d_selective_isolation_classifies_sensitive_and_news_origins() {
    let model = AdaptiveProcessModel::from_ram_bytes(8 * GIB, 4 * GIB, false);
    assert_eq!(
        model.hardware_profile().isolation_mode,
        ProcessIsolationMode::SelectiveIsolation
    );

    for banking_url in [
        "https://online.chase.com",
        "https://mybank.example.com",
        "https://app.nubank.com.br",
    ] {
        assert_eq!(
            model.evaluate_origin(&OriginSecurityContext::public_web(banking_url)),
            IsolationDecision::DedicatedProcess {
                reason: IsolationReason::BankingOrFinanceOrigin,
            }
        );
    }

    assert_eq!(
        model.evaluate_origin(&OriginSecurityContext::with_coop(
            "https://coop.example.com"
        )),
        IsolationDecision::DedicatedProcess {
            reason: IsolationReason::CrossOriginOpenerPolicy,
        }
    );
    for ext_url in ["petal-extension://adblock", "chrome-extension://id"] {
        assert_eq!(
            model.evaluate_origin(&OriginSecurityContext::public_web(ext_url)),
            IsolationDecision::DedicatedProcess {
                reason: IsolationReason::ExtensionOrigin,
            }
        );
    }
    assert_eq!(
        model.evaluate_origin(&OriginSecurityContext::authenticated(
            "https://login.example.com/session"
        )),
        IsolationDecision::DedicatedProcess {
            reason: IsolationReason::AuthenticatedOrLoginOrigin,
        }
    );
    assert_eq!(
        model.evaluate_origin(&OriginSecurityContext::incognito("https://reuters.com")),
        IsolationDecision::DedicatedProcess {
            reason: IsolationReason::IncognitoProfile,
        }
    );

    for news_url in [
        "https://reuters.com",
        "https://apnews.com",
        "https://bbc.com",
        "https://news.ycombinator.com",
    ] {
        assert_eq!(
            model.evaluate_origin(&OriginSecurityContext::public_web(news_url)),
            IsolationDecision::SharedPublicPool
        );
    }
}

#[test]
fn scenario_d_selective_isolation_pools_news_slots_within_max_renderers() {
    let mut model = AdaptiveProcessModel::from_ram_bytes(8 * GIB, 4 * GIB, false);
    assert_eq!(model.hardware_profile().max_renderers, 4);

    let news_urls = [
        "https://reuters.com",
        "https://apnews.com",
        "https://bbc.com",
        "https://news.ycombinator.com",
    ];
    let first_news = model.assign_process_slot(
        TabId::new(1),
        &OriginSecurityContext::public_web(news_urls[0]),
    );
    assert_eq!(first_news.decision, IsolationDecision::SharedPublicPool);

    for (idx, url) in news_urls[1..].iter().enumerate() {
        let tab_id = TabId::new(u64::try_from(idx + 2).unwrap_or(2));
        let assigned = model.assign_process_slot(tab_id, &OriginSecurityContext::public_web(*url));
        assert_eq!(assigned.slot_id, first_news.slot_id);
        assert!(assigned.reused_existing_slot);
    }

    let incognito = model.assign_process_slot(
        TabId::new(5),
        &OriginSecurityContext::incognito("https://reuters.com"),
    );
    assert_eq!(incognito.profile, ProfileMode::Incognito);
    assert!(incognito.decision.is_dedicated());
    assert_ne!(incognito.slot_id, first_news.slot_id);

    let isolated_contexts = [
        OriginSecurityContext::public_web("https://online.chase.com"),
        OriginSecurityContext::public_web("https://mybank.example.com"),
        OriginSecurityContext::public_web("https://app.nubank.com.br"),
        OriginSecurityContext::with_coop("https://coop.example.com"),
        OriginSecurityContext::public_web("petal-extension://adblock"),
        OriginSecurityContext::public_web("chrome-extension://id"),
        OriginSecurityContext::authenticated("https://login.example.com"),
    ];
    for (offset, ctx) in isolated_contexts.iter().enumerate() {
        let tab_id = TabId::new(u64::try_from(10 + offset).unwrap_or(10));
        let assigned = model.assign_process_slot(tab_id, ctx);
        assert!(assigned.decision.is_dedicated());
        assert_ne!(assigned.slot_id, first_news.slot_id);
        assert_ne!(assigned.slot_id, incognito.slot_id);
    }

    assert!(model.active_slot_count() <= model.hardware_profile().max_renderers);
}

#[test]
fn scenario_e_linux_psi_and_cgroup_v2_parsers_classify_all_levels() {
    let psi_nominal = parse_psi_memory(
        "some avg10=1.50 avg60=0.80 avg300=0.20 total=1200\n\
         full avg10=0.20 avg60=0.10 avg300=0.00 total=100\n",
    )
    .expect("nominal PSI fixture must parse");
    let ratio_nominal = parse_cgroup_v2_ratio(4 * GIB, 8 * GIB).expect("valid cgroup ratio");
    assert_eq!(
        classify_linux_memory_pressure(Some(&psi_nominal), Some(ratio_nominal)),
        None
    );

    let psi_moderate = parse_psi_memory(
        "some avg10=14.25 avg60=6.00 avg300=2.00 total=9500\n\
         full avg10=1.00 avg60=0.50 avg300=0.10 total=400\n",
    )
    .expect("moderate PSI fixture must parse");
    assert_eq!(
        classify_linux_memory_pressure(Some(&psi_moderate), None),
        Some(MemoryPressureLevel::Moderate)
    );
    let ratio_moderate = parse_cgroup_v2_ratio(820, 1000).expect("moderate cgroup ratio");
    assert_eq!(
        classify_linux_memory_pressure(Some(&psi_nominal), Some(ratio_moderate)),
        Some(MemoryPressureLevel::Moderate)
    );

    let psi_critical = parse_psi_memory(
        "some avg10=45.00 avg60=20.00 avg300=5.00 total=50000\n\
         full avg10=12.50 avg60=4.00 avg300=1.00 total=12000\n",
    )
    .expect("critical PSI fixture must parse");
    assert_eq!(
        classify_linux_memory_pressure(Some(&psi_critical), None),
        Some(MemoryPressureLevel::Critical)
    );
    let ratio_critical = parse_cgroup_v2_ratio(950, 1000).expect("critical cgroup ratio");
    assert_eq!(
        classify_linux_memory_pressure(Some(&psi_nominal), Some(ratio_critical)),
        Some(MemoryPressureLevel::Critical)
    );

    assert_eq!(parse_cgroup_v2_ratio(512, 0), None);
    assert_eq!(parse_cgroup_v2_limit("max\n").expect("max limit"), None);
    assert_eq!(
        parse_cgroup_v2_limit("8589934592\n").expect("8 GiB limit"),
        Some(8 * GIB)
    );

    let meminfo = parse_proc_meminfo("MemTotal: 8388608 kB\nMemAvailable: 4194304 kB\n")
        .expect("proc meminfo must parse");
    assert_eq!(
        HardwareProfile::from_system_memory(meminfo, false).ram_tier,
        RamTier::UltraLowRam
    );
}

#[test]
fn scenario_e_linux_fixture_sensor_and_macos_flags() {
    let dir =
        std::env::temp_dir().join(format!("petal_phase3_linux_sensor_{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    let psi_path = dir.join("pressure_memory");
    let cur_path = dir.join("memory.current");
    let max_path = dir.join("memory.max");

    fs::write(
        &psi_path,
        "some avg10=16.00 avg60=4.00 avg300=1.00 total=2500\n\
         full avg10=0.50 avg60=0.10 avg300=0.00 total=80\n",
    )
    .expect("write moderate PSI fixture");
    fs::write(&cur_path, "500\n").expect("write cgroup current");
    fs::write(&max_path, "1000\n").expect("write cgroup max");

    let mut sensor = LinuxMemoryPressureSensor::start_with_paths(
        psi_path,
        cur_path.clone(),
        max_path,
        Duration::from_millis(20),
    )
    .expect("Linux fixture sensor must start");

    assert_eq!(sensor.backend_name(), "linux-psi-cgroupv2");
    assert!(sensor.is_running());
    assert_eq!(
        sensor.recv_timeout(Duration::from_secs(2)),
        Some(MemoryPressureLevel::Moderate)
    );

    fs::write(&cur_path, "950\n").expect("escalate cgroup current to critical");
    assert_eq!(
        sensor.recv_timeout(Duration::from_secs(2)),
        Some(MemoryPressureLevel::Critical)
    );
    assert_eq!(sensor.current_level(), Some(MemoryPressureLevel::Critical));

    sensor.shutdown().expect("Linux fixture sensor shutdown");
    assert!(!sensor.is_running());
    assert_eq!(sensor.shutdown(), Err(PressureError::AlreadyStopped));
    let _ = fs::remove_dir_all(&dir);

    assert_eq!(
        classify_macos_memory_pressure_flags(DISPATCH_MEMORYPRESSURE_NORMAL),
        None
    );
    assert_eq!(
        classify_macos_memory_pressure_flags(DISPATCH_MEMORYPRESSURE_WARN),
        Some(MemoryPressureLevel::Moderate)
    );
    assert_eq!(
        classify_macos_memory_pressure_flags(DISPATCH_MEMORYPRESSURE_CRITICAL),
        Some(MemoryPressureLevel::Critical)
    );
}
