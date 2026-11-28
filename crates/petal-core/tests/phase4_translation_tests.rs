//! Real subprocess tests for translation framing, scheduling, and reaping.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use petal_core::TestClock;
use petal_core::translation::{
    FORCE_EXIT_AFTER, GemmPrecision, IDLE_EXIT_AFTER, MAX_TRANSLATION_BYTES, ModelLayout, Priority,
    SubmitError, TranslationError, TranslationResult, TranslationSupervisor,
};

fn wait_for<T>(mut condition: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(value) = condition() {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "translation subprocess did not reach expected state"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn fixture_dir() -> &'static Path {
    static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
    DIRECTORY.get_or_init(|| {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("petal-translation-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        path
    })
}

fn command(mode: &str, marker: Option<&Path>) -> Command {
    static MOCK: OnceLock<PathBuf> = OnceLock::new();
    let utility = MOCK.get_or_init(|| {
        let path = fixture_dir().join(format!(
            "petal_translate_mock{}",
            std::env::consts::EXE_SUFFIX
        ));
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/petal_translate_mock.rs");
        let output = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .args(["--edition", "2024", "-D", "warnings"])
            .arg(fixture)
            .arg("-o")
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        path
    });
    let mut command = Command::new(utility);
    command.arg(mode);
    if let Some(marker) = marker {
        command.arg(marker);
    }
    command
}

fn expect_gone(pid: u32) {
    #[cfg(windows)]
    {
        let output = Command::new("tasklist.exe")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(!String::from_utf8_lossy(&output.stdout).contains(&format!(",\"{pid}\",")));
    }
    #[cfg(not(windows))]
    let _ = pid;
}

#[test]
fn lazy_spawn_prioritizes_the_viewport_and_sends_one_block_at_a_time() {
    let marker = fixture_dir().join("priority-gate");
    let mut supervisor =
        TranslationSupervisor::with_clock(command("priority", Some(&marker)), TestClock::new())
            .unwrap();
    assert_eq!(supervisor.pid(), None);
    assert_eq!(
        supervisor.submit(Priority::Visible, &"x".repeat(MAX_TRANSLATION_BYTES + 1)),
        Err(SubmitError::TooLarge)
    );
    assert_eq!(supervisor.pid(), None);

    let offscreen = supervisor.submit(Priority::Offscreen, "offscreen").unwrap();
    let pid = wait_for(|| supervisor.pid());
    let promoted = supervisor.submit(Priority::Offscreen, "promoted").unwrap();
    let visible = supervisor
        .submit(Priority::Visible, "ação\nvisible")
        .unwrap();
    supervisor
        .set_priority(promoted, Priority::Visible)
        .unwrap();
    std::fs::write(marker, b"open").unwrap();

    for (id, text) in [
        (promoted, "promoted"),
        (visible, "ação\nvisible"),
        (offscreen, "offscreen"),
    ] {
        assert_eq!(
            wait_for(|| supervisor.try_result()),
            TranslationResult {
                id,
                result: Ok(format!("[mock] {text}"))
            }
        );
    }
    drop(supervisor);
    expect_gone(pid);
    println!("PID {pid}: real subprocess, viewport priority, batch size 1, and reaped on drop");
}

#[test]
fn closes_stdin_after_fifteen_idle_seconds_and_reaps_cooperative_child() {
    let clock = TestClock::new();
    let mut supervisor =
        TranslationSupervisor::with_clock(command("clean", None), clock.clone()).unwrap();
    supervisor.submit(Priority::Visible, "first").unwrap();
    assert!(wait_for(|| supervisor.try_result()).result.is_ok());
    let pid = supervisor.pid().unwrap();
    clock.advance(IDLE_EXIT_AFTER.saturating_sub(Duration::from_millis(1)));
    thread::sleep(Duration::from_millis(35));
    assert_eq!(supervisor.pid(), Some(pid));
    clock.advance_millis(1);
    let exit = wait_for(|| supervisor.last_exit());
    assert_eq!(exit.pid, pid);
    assert!(exit.status.success());
    assert!(!exit.forced);
    assert_eq!(supervisor.pid(), None);
    expect_gone(pid);
    println!("PID {pid}: EOF at 15 s, exited successfully and reaped");
    supervisor.submit(Priority::Visible, "restart").unwrap();
    assert!(wait_for(|| supervisor.try_result()).result.is_ok());
}

#[test]
fn kills_hung_utility_at_seventeen_seconds_and_reaps_the_process() {
    let clock = TestClock::new();
    let mut supervisor =
        TranslationSupervisor::with_clock(command("hang-on-eof", None), clock.clone()).unwrap();
    supervisor.submit(Priority::Visible, "first").unwrap();
    assert!(wait_for(|| supervisor.try_result()).result.is_ok());
    let pid = supervisor.pid().unwrap();
    clock.advance(FORCE_EXIT_AFTER.saturating_sub(Duration::from_millis(1)));
    thread::sleep(Duration::from_millis(35));
    assert_eq!(supervisor.pid(), Some(pid));

    clock.advance_millis(1);
    let exit = wait_for(|| supervisor.last_exit());
    assert_eq!(exit.pid, pid);
    assert!(!exit.status.success());
    assert!(exit.forced);
    assert_eq!(supervisor.pid(), None);
    expect_gone(pid);
    println!("PID {pid}: ignored EOF, forcibly terminated at 17 s and reaped");
}

#[test]
fn a_blocked_inference_cannot_prevent_forced_reaping() {
    let marker = fixture_dir().join("inference-started");
    let clock = TestClock::new();
    let mut supervisor =
        TranslationSupervisor::with_clock(command("hang-request", Some(&marker)), clock.clone())
            .unwrap();
    let id = supervisor.submit(Priority::Visible, "hang").unwrap();
    wait_for(|| marker.exists().then_some(()));
    let pid = supervisor.pid().unwrap();
    clock.advance(FORCE_EXIT_AFTER);
    assert_eq!(
        wait_for(|| supervisor.try_result()),
        TranslationResult {
            id,
            result: Err(TranslationError::Timeout)
        }
    );
    let exit = wait_for(|| supervisor.last_exit());
    assert_eq!(exit.pid, pid);
    assert!(exit.forced);
    expect_gone(pid);
}

#[test]
fn rejects_oversized_reply_before_allocation_and_reaps_bad_utility() {
    let mut supervisor = TranslationSupervisor::new(command("malformed", None)).unwrap();
    let id = supervisor.submit(Priority::Visible, "request").unwrap();
    assert_eq!(
        wait_for(|| supervisor.try_result()),
        TranslationResult {
            id,
            result: Err(TranslationError::Protocol)
        }
    );
    let exit = wait_for(|| supervisor.last_exit());
    assert!(exit.forced);
    expect_gone(exit.pid);
}

#[test]
fn mozilla_model_layout_detects_split_joint_and_precision() {
    let directory = fixture_dir().join("registry-models");
    std::fs::create_dir(&directory).unwrap();
    for name in [
        "model.enja.intgemm.alphas.bin",
        "srcvocab.enja.spm",
        "trgvocab.enja.spm",
        "lex.50.50.enja.s2t.bin",
        "model.enes.intgemm8.bin",
        "vocab.enes.spm",
        "lex.50.50.enes.s2t.bin",
    ] {
        std::fs::write(directory.join(name), b"filename fixture").unwrap();
    }
    let split = ModelLayout::discover(&directory, "enja").unwrap();
    assert_ne!(split.source_vocabulary, split.target_vocabulary);
    assert_eq!(split.precision, GemmPrecision::Int8ShiftAlphaAll);
    assert_eq!(split.precision.as_str(), "int8shiftAlphaAll");
    let joint = ModelLayout::discover(&directory, "enes").unwrap();
    assert_eq!(joint.source_vocabulary, joint.target_vocabulary);
    assert_eq!(joint.precision, GemmPrecision::Int8ShiftAll);
    assert_eq!(joint.precision.as_str(), "int8shiftAll");
    assert!(ModelLayout::discover(&directory, "../es").is_err());
    std::fs::remove_file(directory.join("trgvocab.enja.spm")).unwrap();
    assert!(ModelLayout::discover(&directory, "enja").is_err());
}
