//! Live Windows memory-service regression tests at the native boundary.

#![cfg(all(target_os = "windows", feature = "native-os-memory"))]

use std::time::Duration;

use petal_core::MemoryPressureLevel;
use petal_core::pressure::{
    EXTREME_LOW_RAM_MAX_BYTES, GIB, HardwareProfile, MemoryPressureMonitor, ProcessIsolationMode,
    RamTier, SystemMemoryInfo, ULTRA_LOW_RAM_MAX_BYTES, classify_win32_memory_pressure,
    detect_local_hardware_profile, query_local_system_memory, start_platform_pressure_monitor,
};
use petal_core::reclaim::{ReclaimOp, ReclaimStrategy, trim_current_process_working_set};
use petal_ffi::native_memory::Win32MemoryPressureSensor;

#[test]
fn scenario_a_live_win11_ram_detection_and_ultra_low_ram_profile() {
    petal_ffi::install_native_memory_backend();
    let info = query_local_system_memory().expect("live Windows 11 memory probe must succeed");
    let profile = detect_local_hardware_profile(false)
        .expect("local hardware profile detection must succeed");

    println!(
        "[scenario a] Live Windows 11 RAM: total={} B ({:.2} GiB), avail={} B, commit={}/{} B (ratio={:.3}), load={}%",
        info.total_physical_bytes,
        info.total_gib(),
        info.available_physical_bytes,
        info.commit_total_bytes,
        info.commit_limit_bytes,
        info.commit_ratio(),
        info.memory_load_percent,
    );
    println!(
        "[scenario a] Detected HardwareProfile: tier={:?}, isolation={:?}, max_renderers={}, max_live_tabs={}, net_in_proc={}",
        profile.ram_tier,
        profile.isolation_mode,
        profile.max_renderers,
        profile.max_live_tabs,
        profile.network_service_in_process,
    );

    assert!(info.total_physical_bytes > 0);
    assert!(info.available_physical_bytes > 0);
    assert!(info.available_physical_bytes <= info.total_physical_bytes);
    assert!(info.commit_limit_bytes >= info.commit_total_bytes && info.commit_limit_bytes > 0);
    assert!(info.memory_load_percent <= 100);
    assert!(!profile.network_service_in_process);

    if info.total_physical_bytes > EXTREME_LOW_RAM_MAX_BYTES
        && info.total_physical_bytes <= ULTRA_LOW_RAM_MAX_BYTES
    {
        assert_eq!(profile.ram_tier, RamTier::UltraLowRam);
        assert_eq!(profile.max_renderers, 4);
        assert_eq!(profile.max_live_tabs, 4);
        assert_eq!(
            profile.isolation_mode,
            ProcessIsolationMode::SelectiveIsolation
        );
    }

    // Verify ~8 GB Windows 11 usable physical memory (both exact 8 GiB and ~7.8 GiB iGPU-reserved).
    for total_bytes in [8 * GIB, (7 * GIB) + (820 * 1024 * 1024)] {
        let win11_8gb = HardwareProfile::from_ram_bytes(total_bytes, 4 * GIB, false);
        assert_eq!(win11_8gb.ram_tier, RamTier::UltraLowRam);
        assert_eq!(win11_8gb.max_renderers, 4);
        assert_eq!(win11_8gb.max_live_tabs, 4);
        assert_eq!(
            win11_8gb.isolation_mode,
            ProcessIsolationMode::SelectiveIsolation
        );
        assert!(!win11_8gb.network_service_in_process);
    }
}

#[test]
fn scenario_f_live_win32_sensor_lifecycle_and_three_consecutive_restarts() {
    petal_ffi::install_native_memory_backend();
    let mut boxed =
        start_platform_pressure_monitor().expect("platform pressure monitor must start on Win32");
    assert_eq!(boxed.backend_name(), "win32-memory-resource-notification");
    assert!(boxed.is_running());
    assert!(
        boxed
            .query_system_memory()
            .expect("boxed query")
            .total_physical_bytes
            > 0
    );
    boxed.shutdown().expect("boxed shutdown must succeed");
    assert!(!boxed.is_running());

    for round in 1_u8..=3 {
        let mut sensor =
            Win32MemoryPressureSensor::start_with_poll_interval(Duration::from_millis(20))
                .expect("Win32MemoryPressureSensor must initialize native handles");
        assert_eq!(sensor.backend_name(), "win32-memory-resource-notification");
        assert!(sensor.is_running());

        let mem: SystemMemoryInfo = sensor
            .query_system_memory()
            .expect("Win32 query_system_memory must succeed");
        assert!(mem.total_physical_bytes > 0);
        assert!(mem.commit_limit_bytes > 0);

        // Allow worker thread to run WaitForMultipleObjects + QueryMemoryResourceNotification.
        let observed = sensor.recv_timeout(Duration::from_millis(35));
        let _ = sensor.current_level();

        sensor
            .shutdown()
            .expect("first Win32 sensor shutdown must succeed via SetEvent");
        assert!(!sensor.is_running());

        sensor
            .shutdown()
            .expect("second Win32 sensor shutdown must be idempotent");
        assert!(!sensor.is_running());

        println!(
            "[scenario f] round {round}/3 complete: total_gib={:.2}, observed_event={observed:?}",
            mem.total_gib(),
        );
    }

    assert_eq!(classify_win32_memory_pressure(false, 60, 0.60), None);
    assert_eq!(
        classify_win32_memory_pressure(true, 60, 0.60),
        Some(MemoryPressureLevel::Moderate)
    );
    assert_eq!(
        classify_win32_memory_pressure(true, 93, 0.93),
        Some(MemoryPressureLevel::Critical)
    );
}

#[test]
fn live_win11_current_process_empty_working_set_succeeds() {
    petal_ffi::install_native_memory_backend();
    let outcome =
        trim_current_process_working_set().expect("live Win32 EmptyWorkingSet must succeed");
    println!("[win32 live] working-set trim outcome: {outcome:?}");
    assert_eq!(outcome.platform, "windows");
    assert!(matches!(
        outcome.strategy,
        ReclaimStrategy::Win32EmptyWorkingSet
            | ReclaimStrategy::Win32SetProcessWorkingSetSizeExFallback
    ));
    assert!(
        !outcome
            .operations_executed
            .contains(&ReclaimOp::Win32CloseHandle)
    );
}
