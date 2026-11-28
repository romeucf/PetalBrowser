//! Phase 3.4 integration verification suite for `petal-metrics` and the CI `>5%` RAM regression gate.
//!
//! Covers live Windows 11 `PROCESS_MEMORY_COUNTERS_EX2` sampling, Linux `smaps_rollup` and DRM
//! `fdinfo` UMA deduplication, macOS `task_vm_info` (`phys_footprint`) and `IOKit` UMA fixtures,
//! and end-to-end `TreeMemorySummary::to_benchmark_metric_json` compatibility with
//! `scripts/ci/check_ram_regression.py`.

#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use petal_metrics::linux::{
    SmapsRollupMetrics, aggregate_drm_fdinfo, parse_drm_fdinfo, parse_smaps_rollup,
    snapshot_from_linux_metrics,
};
use petal_metrics::macos::{
    MacOsTaskVmMetrics, build_macos_uma_snapshot, parse_macos_footprint_text,
    snapshot_from_macos_footprint,
};
use petal_metrics::win32::{
    ProcessMemoryCountersEx2, build_win32_uma_snapshot, snapshot_from_win32_ex2,
};
use petal_metrics::{
    GpuUmaSnapshot, MetricsError, ProcessKind, ProcessMemorySnapshot, TreeMemorySummary,
    bytes_to_mib,
};

const KIB: u64 = 1024;
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * 1024 * 1024;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

struct ScopedTempFile {
    path: PathBuf,
}

impl ScopedTempFile {
    fn write_json(tag: &str, payload: &str) -> Self {
        let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let filename = format!("petal_metrics_{tag}_{pid}_{seq}.json");
        let path = env::temp_dir().join(filename);
        fs::write(&path, payload).expect("write temporary JSON report");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScopedTempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn assert_approx_eq(actual: f64, expected: f64) {
    let diff = (actual - expected).abs();
    assert!(
        diff < 1e-4,
        "expected {expected:.6}, observed {actual:.6} (diff {diff:.6})"
    );
}

#[cfg(target_os = "windows")]
#[test]
fn live_windows_11_sampling_and_tree_verification() {
    use petal_metrics::{sample_current_process, sample_process, sample_process_tree};

    let pid = std::process::id();
    let current = sample_current_process().expect("live Windows 11 current-process sample");
    assert_eq!(current.pid, pid);
    assert_eq!(current.kind, ProcessKind::Browser);
    assert!(
        matches!(current.collector, "win32-ex2" | "win32-ex-fallback"),
        "unexpected Windows collector tag: {}",
        current.collector
    );
    assert_eq!(current.collector, "win32-ex2");
    assert!(current.private_working_set_bytes > 0);
    assert!(current.working_set_bytes >= current.private_working_set_bytes);
    assert!(current.private_commit_bytes > 0);
    assert_eq!(current.uss_bytes, current.private_working_set_bytes);
    assert_eq!(current.pss_bytes, current.private_working_set_bytes);

    let by_pid = sample_process(pid).expect("live Windows 11 sample_process(self)");
    assert_eq!(by_pid.pid, pid);
    assert!(by_pid.private_working_set_bytes > 0);

    let tree = sample_process_tree(pid).expect("live Windows 11 process-tree sample");
    assert_eq!(tree.root_pid, pid);
    assert!(tree.process_count >= 1);
    let root_in_tree = tree
        .processes
        .iter()
        .find(|proc_snap| proc_snap.pid == pid)
        .expect("root process PID must appear in TreeMemorySummary::processes");
    assert!(root_in_tree.private_working_set_bytes > 0);
    assert!(tree.total_private_working_set_bytes >= root_in_tree.private_working_set_bytes);
    assert!(tree.total_working_set_bytes >= tree.total_private_working_set_bytes);

    assert_eq!(
        petal_metrics::linux::sample_current_process_linux(),
        Err(MetricsError::UnsupportedPlatform("linux"))
    );
    assert_eq!(
        petal_metrics::macos::sample_current_process_macos(),
        Err(MetricsError::UnsupportedPlatform("macos"))
    );

    println!(
        "[phase3_metrics_tests] Windows 11 live harness PID={pid}: \
         PrivateWorkingSetSize={} bytes ({:.2} MiB), WorkingSetSize={} bytes ({:.2} MiB), \
         PrivateUsage={} bytes ({:.2} MiB), collector={}, tree_processes={}",
        current.private_working_set_bytes,
        current.private_working_set_mib(),
        current.working_set_bytes,
        bytes_to_mib(current.working_set_bytes),
        current.private_commit_bytes,
        bytes_to_mib(current.private_commit_bytes),
        current.collector,
        tree.process_count,
    );
}

#[test]
fn win32_ex2_fixture_and_uma_threshold_mapping() {
    let counters = ProcessMemoryCountersEx2 {
        cb: 96,
        page_fault_count: 512,
        peak_working_set_size: 96 * 1024 * 1024,
        working_set_size: 72 * 1024 * 1024,
        quota_peak_paged_pool_usage: 0,
        quota_paged_pool_usage: 0,
        quota_peak_non_paged_pool_usage: 0,
        quota_non_paged_pool_usage: 0,
        pagefile_usage: 54 * 1024 * 1024,
        peak_pagefile_usage: 60 * 1024 * 1024,
        private_usage: 54 * 1024 * 1024,
        private_working_set_size: 48 * 1024 * 1024,
        shared_commit_usage: 8 * 1024 * 1024,
    };
    let uma = build_win32_uma_snapshot(2048, 256 * MIB, 8 * GIB, 14 * MIB, 2 * MIB);
    assert!(uma.is_unified_memory);
    assert_eq!(uma.backend, "win32-uma-counters");
    assert_eq!(uma.physical_ram_impact_bytes(), 14 * MIB);

    let discrete = build_win32_uma_snapshot(2049, 8 * GIB, 16 * GIB, 4 * MIB, 0);
    assert!(!discrete.is_unified_memory);

    let snap = snapshot_from_win32_ex2(
        2048,
        Some(1024),
        ProcessKind::Renderer,
        "Tab: Example",
        &counters,
        uma,
    );
    assert_eq!(snap.collector, "win32-ex2");
    assert_eq!(snap.private_working_set_bytes, 48 * MIB);
    assert_eq!(snap.working_set_bytes, 72 * MIB);
    assert_eq!(snap.pss_bytes, 48 * MIB);
    assert_eq!(snap.uss_bytes, 48 * MIB);
    assert_eq!(snap.private_commit_bytes, 54 * MIB);
    assert_eq!(snap.shared_bytes, 24 * MIB);
    assert_eq!(snap.total_ram_plus_uma_bytes(), 62 * MIB);
}

#[test]
fn linux_smaps_rollup_fixture_and_snapshot_mapping() {
    let fixture = "\
55a1c0000000-7ffff7fff000 ---p 00000000 00:00 0                          [rollup]
Rss:               92160 kB
Pss:               45056 kB
Pss_Anon:          30720 kB
Pss_File:          12288 kB
Pss_Shmem:          2048 kB
Shared_Clean:      43008 kB
Shared_Dirty:       8192 kB
Private_Clean:      6144 kB
Private_Dirty:     34816 kB
Swap:               2048 kB
SwapPss:             768 kB
";
    let smaps: SmapsRollupMetrics = parse_smaps_rollup(fixture).expect("parse valid smaps_rollup");
    assert_eq!(smaps.rss_bytes, 92_160 * KIB);
    assert_eq!(smaps.pss_bytes, 45_056 * KIB);
    assert_eq!(smaps.pss_anon_bytes, 30_720 * KIB);
    assert_eq!(smaps.pss_file_bytes, 12_288 * KIB);
    assert_eq!(smaps.pss_shmem_bytes, 2_048 * KIB);
    assert_eq!(smaps.private_clean_bytes, 6_144 * KIB);
    assert_eq!(smaps.private_dirty_bytes, 34_816 * KIB);
    assert_eq!(smaps.swap_bytes, 2_048 * KIB);
    assert_eq!(smaps.swap_pss_bytes, 768 * KIB);
    assert_eq!(smaps.uss_bytes(), (6_144 + 34_816) * KIB);

    let uma = GpuUmaSnapshot {
        pid: 9001,
        backend: "linux-drm-fdinfo",
        is_unified_memory: true,
        gpu_dedicated_bytes: 0,
        gpu_shared_uma_bytes: 8 * MIB,
        gpu_purgeable_bytes: MIB,
    };
    let snap = snapshot_from_linux_metrics(
        9001,
        Some(9000),
        ProcessKind::Renderer,
        "Tab Renderer",
        &smaps,
        uma,
    );
    assert_eq!(snap.collector, "linux-smaps-rollup");
    assert_eq!(snap.pss_bytes, 45_056 * KIB);
    assert_eq!(snap.uss_bytes, 40_960 * KIB);
    assert_eq!(snap.private_working_set_bytes, 40_960 * KIB);
    assert_eq!(snap.working_set_bytes, 92_160 * KIB);
    assert_eq!(snap.private_commit_bytes, (34_816 + 2_048) * KIB);
    assert_eq!(snap.shared_bytes, (43_008 + 8_192) * KIB);
    assert_eq!(snap.effective_physical_bytes(), 45_056 * KIB);
    assert_eq!(snap.total_ram_plus_uma_bytes(), 45_056 * KIB + 8 * MIB);
}

#[test]
fn linux_smaps_rollup_rejects_malformed_inputs() {
    let invalid_cases = [
        "",
        "   \n\t  ",
        "Rss: 4096 kB\nPrivate_Dirty: 1024 kB\n",
        "Pss: 2048 kB\nPrivate_Dirty: 1024 kB\n",
        "Rss: not_a_number kB\nPss: 2048 kB\n",
        "Rss: -512 kB\nPss: 2048 kB\n",
        "Rss: 4096 PB\nPss: 2048 kB\n",
        "Rss: 4096 kB trailing\nPss: 2048 kB\n",
    ];

    for case in invalid_cases {
        let err = parse_smaps_rollup(case).expect_err("malformed smaps_rollup must fail");
        assert!(
            matches!(err, MetricsError::ParseError(_)),
            "expected ParseError for {case:?}, got {err:?}"
        );
    }
}

#[test]
fn linux_drm_fdinfo_uma_drivers_and_duplicate_client_deduplication() {
    let i915_fd_a = "\
pos:\t0
flags:\t02000002
drm-driver:\ti915
drm-client-id:\t17
drm-memory-system:\t12288 KiB
drm-purgeable-memory:\t2048 KiB
";
    // Duplicate fd pointing to the exact same i915 DRM client 17 (e.g. dup2 / shared handle).
    let i915_fd_dup = "\
pos:\t0
drm-driver:\ti915
drm-client-id:\t17
drm-memory-system:\t12288 KiB
drm-purgeable-memory:\t2048 KiB
";
    let xe_fd = "\
drm-driver:\txe
drm-client-id:\t23
drm-resident-system:\t16 MiB
drm-resident-gtt:\t4096 B
drm-purgeable-memory:\t1 MiB
";
    let amdgpu_apu_fd = "\
drm-driver:\tamdgpu
drm-client-id:\t17
drm-memory-gtt:\t20 MiB
drm-total-memory:\t24 MiB
drm-shared-memory:\t4096 kB
drm-purgeable-memory:\t512 KiB
";

    let parsed_i915_a = parse_drm_fdinfo(i915_fd_a).expect("parse i915 fd a");
    let parsed_i915_dup = parse_drm_fdinfo(i915_fd_dup).expect("parse i915 duplicate fd");
    let parsed_xe = parse_drm_fdinfo(xe_fd).expect("parse xe fd");
    let parsed_amd = parse_drm_fdinfo(amdgpu_apu_fd).expect("parse amdgpu fd");

    assert!(parsed_i915_a.is_unified_memory);
    assert!(parsed_xe.is_unified_memory);
    assert!(parsed_amd.is_unified_memory);
    assert_eq!(parsed_amd.total_memory_bytes, 24 * MIB);
    assert_eq!(parsed_amd.shared_memory_bytes, 4_096 * KIB);

    let discrete = parse_drm_fdinfo("drm-driver: nouveau\ndrm-client-id: 3\n").expect("nouveau");
    assert!(!discrete.is_unified_memory);

    let aggregated = aggregate_drm_fdinfo(
        3300,
        &[parsed_i915_a, parsed_i915_dup, parsed_xe, parsed_amd],
    );
    assert_eq!(aggregated.pid, 3300);
    assert_eq!(aggregated.backend, "linux-drm-fdinfo");
    assert!(aggregated.is_unified_memory);
    assert_eq!(aggregated.gpu_dedicated_bytes, 0);

    // Expected UMA sum counts i915 client 17 ONCE (12 MiB) + xe client 23 (16 MiB + 4096 B)
    // + amdgpu client 17 (different driver, so distinct client: 20 MiB) = 48 MiB + 4096 B.
    let expected_uma = 12 * MIB + (16 * MIB + 4_096) + 20 * MIB;
    let expected_purgeable = 2 * MIB + MIB + 512 * KIB;
    assert_eq!(aggregated.gpu_shared_uma_bytes, expected_uma);
    assert_eq!(aggregated.gpu_purgeable_bytes, expected_purgeable);

    for bad_fdinfo in [
        "",
        "pos: 0\nflags: 02\n",
        "drm-driver:\n",
        "drm-driver: xe\ndrm-client-id: -1\n",
        "drm-driver: amdgpu\ndrm-memory-gtt: 12 TiB\n",
    ] {
        assert!(matches!(
            parse_drm_fdinfo(bad_fdinfo),
            Err(MetricsError::ParseError(_))
        ));
    }
}

#[test]
fn macos_task_vm_info_footprint_and_iokit_uma_fixtures() {
    let fixture = "\
phys_footprint: 100663296 B
resident_size: 128 MiB
internal: 73728 KiB
external: 24576 kB
compressed: 8 MiB
reusable: 4096
";
    let vm: MacOsTaskVmMetrics =
        parse_macos_footprint_text(fixture).expect("parse valid macOS task_vm_info fixture");
    assert_eq!(vm.phys_footprint_bytes, 96 * MIB);
    assert_eq!(vm.resident_size_bytes, 128 * MIB);
    assert_eq!(vm.internal_bytes, 72 * MIB);
    assert_eq!(vm.external_bytes, 24 * MIB);
    assert_eq!(vm.compressed_bytes, 8 * MIB);
    assert_eq!(vm.reusable_bytes, 4_096);

    let uma = build_macos_uma_snapshot(5050, 18 * MIB, 3 * MIB);
    assert_eq!(uma.pid, 5050);
    assert_eq!(uma.backend, "macos-iokit-uma");
    assert!(uma.is_unified_memory);
    assert_eq!(uma.gpu_dedicated_bytes, 0);
    assert_eq!(uma.gpu_shared_uma_bytes, 18 * MIB);
    assert_eq!(uma.gpu_purgeable_bytes, 3 * MIB);

    let snap =
        snapshot_from_macos_footprint(5050, Some(1), ProcessKind::Gpu, "GPU Process", &vm, uma);
    assert_eq!(snap.collector, "macos-task-vm-info");
    assert_eq!(snap.private_working_set_bytes, 96 * MIB);
    assert_eq!(snap.pss_bytes, 96 * MIB);
    assert_eq!(snap.uss_bytes, 96 * MIB);
    assert_eq!(snap.working_set_bytes, 128 * MIB);
    assert_eq!(snap.private_commit_bytes, 80 * MIB);
    assert_eq!(snap.shared_bytes, 24 * MIB);
    assert_eq!(snap.total_ram_plus_uma_bytes(), 114 * MIB);

    for bad in [
        "",
        "resident_size: 64 MiB\ninternal: 32 MiB\n",
        "phys_footprint: nan\n",
        "phys_footprint: 64 EB\n",
        "phys_footprint: 64 MiB extra\n",
    ] {
        assert!(matches!(
            parse_macos_footprint_text(bad),
            Err(MetricsError::ParseError(_))
        ));
    }
}

fn synthetic_process(
    pid: u32,
    kind: ProcessKind,
    pss_mib: u64,
    uss_mib: u64,
    uma_mib: u64,
) -> ProcessMemorySnapshot {
    assert_eq!(kind == ProcessKind::Browser, !kind.is_killable());
    ProcessMemorySnapshot {
        pid,
        parent_pid: (pid != 100).then_some(100),
        kind,
        label: kind.label().to_owned(),
        private_working_set_bytes: uss_mib * MIB,
        working_set_bytes: (pss_mib + 8) * MIB,
        pss_bytes: pss_mib * MIB,
        uss_bytes: uss_mib * MIB,
        private_commit_bytes: uss_mib * MIB,
        shared_bytes: 8 * MIB,
        gpu_uma: GpuUmaSnapshot {
            pid,
            backend: "test-uma",
            is_unified_memory: uma_mib > 0,
            gpu_dedicated_bytes: 0,
            gpu_shared_uma_bytes: uma_mib * MIB,
            gpu_purgeable_bytes: 0,
        },
        cpu_percent_tenths: 10,
        sampled_at_ms: 100,
        collector: "test-fixture",
    }
}

#[test]
fn tree_summary_sorting_and_ci_regression_gate_end_to_end() {
    let multi_tab_tree = TreeMemorySummary::from_snapshots(
        100,
        vec![
            synthetic_process(302, ProcessKind::Renderer, 60, 50, 2),
            synthetic_process(100, ProcessKind::Browser, 58, 48, 0),
            synthetic_process(301, ProcessKind::Renderer, 64, 54, 4),
            synthetic_process(200, ProcessKind::Network, 10, 8, 0),
        ],
    );
    let sorted_pids: Vec<u32> = multi_tab_tree.processes.iter().map(|p| p.pid).collect();
    assert_eq!(sorted_pids, vec![100, 200, 301, 302]);
    assert_eq!(multi_tab_tree.process_count, 4);
    assert_eq!(multi_tab_tree.renderer_count, 2);
    assert_approx_eq(multi_tab_tree.total_pss_mb(), 192.0);
    assert_approx_eq(multi_tab_tree.total_uss_mb(), 160.0);
    assert_approx_eq(multi_tab_tree.total_gpu_uma_mb(), 6.0);

    let one_tab_json = multi_tab_tree.to_benchmark_metric_json("one_tab_pss_mb", None, None);
    assert!(one_tab_json.contains("\"one_tab_pss_mb\":192.00"));
    assert!(one_tab_json.contains("\"renderer_count\":2"));
    assert!(one_tab_json.contains("\"total_gpu_uma_mb\":6.00"));

    // Idle startup tree within constitutional budget (110 MB <= 116 MB target, 56 MB <= 64 MB USS,
    // 0 renderers, 0 network requests, 4 MB chrome UI USS <= 6 MB).
    let idle_ok_tree = TreeMemorySummary::from_snapshots(
        100,
        vec![
            synthetic_process(100, ProcessKind::Browser, 92, 44, 0),
            synthetic_process(200, ProcessKind::Network, 18, 12, 0),
        ],
    );
    let idle_ok_json = idle_ok_tree.to_benchmark_metric_json("idle_pss_mb", Some(0), Some(4 * MIB));
    assert!(idle_ok_json.contains("\"idle_pss_mb\":110.00"));
    assert!(idle_ok_json.contains("\"idle_uss_mb\":56.00"));
    assert!(idle_ok_json.contains("\"idle_renderers\":0"));
    assert!(idle_ok_json.contains("\"idle_network_requests\":0"));
    assert!(idle_ok_json.contains("\"chrome_ui_uss_mb\":4.00"));

    // Regressed idle startup tree (125 MB > 121.8 MB +5% constitutional ceiling).
    let idle_regressed_tree = TreeMemorySummary::from_snapshots(
        100,
        vec![synthetic_process(100, ProcessKind::Browser, 125, 58, 0)],
    );
    let idle_bad_json =
        idle_regressed_tree.to_benchmark_metric_json("idle_pss_mb", Some(0), Some(4 * MIB));

    verify_with_ci_python_gate(&idle_ok_json, &idle_bad_json);
}

fn verify_with_ci_python_gate(passing_json: &str, failing_json: &str) {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .ancestors()
        .nth(2)
        .expect("resolve workspace root from CARGO_MANIFEST_DIR");
    let script_path = workspace_root.join("scripts/ci/check_ram_regression.py");
    assert!(
        script_path.is_file(),
        "missing CI regression gate script at {}",
        script_path.display()
    );

    let ok_file = ScopedTempFile::write_json("idle_ok", passing_json);
    let bad_file = ScopedTempFile::write_json("idle_bad", failing_json);

    let ok_output = run_python_gate(&script_path, ok_file.path());
    let ok_stdout = String::from_utf8_lossy(&ok_output.stdout);
    assert!(
        ok_output.status.success(),
        "expected passing JSON to exit 0, stdout={ok_stdout}"
    );
    assert!(ok_stdout.contains("\"ok\": true"));

    let bad_output = run_python_gate(&script_path, bad_file.path());
    let bad_stdout = String::from_utf8_lossy(&bad_output.stdout);
    assert!(
        !bad_output.status.success(),
        "expected >5% regressed JSON to fail CI gate, stdout={bad_stdout}"
    );
    assert!(bad_stdout.contains("\"ok\": false"));
}

fn run_python_gate(script_path: &Path, report_path: &Path) -> std::process::Output {
    for candidate in ["python", "python3"] {
        match Command::new(candidate)
            .arg(script_path)
            .arg("--report")
            .arg(report_path)
            .arg("--json")
            .output()
        {
            Ok(out) => return out,
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => panic!("failed invoking {candidate}: {err}"),
        }
    }
    panic!("neither `python` nor `python3` was found on PATH to run check_ram_regression.py");
}
