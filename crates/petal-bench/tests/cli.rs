//! Bench command-line acceptance, including native Windows process-tree sampling.

use std::process::Command;

const BENCH: &str = env!("CARGO_BIN_EXE_petal-bench");

#[test]
fn mock_dual_matrix_cli_prints_a_report() {
    let output = Command::new(BENCH)
        .args([
            "--mode",
            "mock",
            "--workloads",
            "all",
            "--dual-matrix",
            "--runs",
            "5",
        ])
        .output()
        .expect("start petal-bench");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let markdown = String::from_utf8(output.stdout).unwrap();
    for label in [
        "Idle startup",
        "1 active tab",
        "10 mixed tabs",
        "30 mixed tabs",
    ] {
        assert!(
            markdown.contains(label),
            "missing workload {label:?} in {markdown}"
        );
    }
}

#[test]
fn replay_requires_an_explicit_driver() {
    let output = Command::new(BENCH)
        .args(["--mode", "replay"])
        .output()
        .expect("start petal-bench");
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("requires a driver"), "{error}");
}

#[cfg(windows)]
#[test]
fn native_probe_collects_live_root_and_child_on_windows() {
    use std::process::{Child, Stdio};

    struct ChildGuard(Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let child = ChildGuard(
        Command::new("cmd.exe")
            .args(["/D", "/C", "set /p PETAL_BENCH_PROBE_INPUT="])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start a child blocked on local stdin"),
    );
    let root_pid = std::process::id();
    let probe = Command::new(BENCH)
        .args(["--mode", "probe", "--pid", &root_pid.to_string()])
        .output()
        .expect("start the native probe");
    assert!(
        probe.status.success(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    assert_eq!(report["root_pid"], root_pid);
    let processes = report["processes"].as_array().unwrap();
    for pid in [root_pid, child.0.id()] {
        let sample = processes
            .iter()
            .find(|sample| sample["pid"] == pid)
            .unwrap();
        assert_eq!(sample["collector"], "win32-ex2");
        assert!(sample["private_working_set_bytes"].as_u64().unwrap() > 0);
        assert!(
            sample["working_set_bytes"].as_u64().unwrap()
                >= sample["private_working_set_bytes"].as_u64().unwrap()
        );
    }
    assert_eq!(
        report["process_count"].as_u64().unwrap(),
        u64::try_from(processes.len()).unwrap()
    );
    println!(
        "Windows native probe collected {} processes using win32-ex2, including root {root_pid} and child {}",
        processes.len(),
        child.0.id()
    );
}
