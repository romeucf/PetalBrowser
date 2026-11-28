//! Deterministic mock samples and a bounded external browser replay session.
//!
//! The replay driver owns the browser, fresh profile, blocking configuration,
//! offline response routing, and browser teardown. The driver must keep its
//! protocol pipes private and write diagnostics to stderr. The benchmark owns
//! the driver process and samples the browser tree through `petal-metrics`.
//!
//! Each message is one UTF-8 JSON line with `"protocol":1`.
//!
//! - `prepare` carries the serialized `case` and declarative `workload`. The
//!   driver replies with `event:"ready"`, a browser root `pid` and applied
//!   `matrix` once the workload actions and blocking setup are complete.
//!   Web workloads provide an `adblock_probe_host` for checking the treatment.
//! - `observe` carries a one-based `sample` index. `event:"observation"`
//!   supplies the browser's `renderer_count`, cumulative `network_requests`
//!   since launch, and optional `chrome_ui_uss_bytes` for separately measured
//!   browser chrome. Idle trials require the network request count. The driver
//!   counts renderers because the native collector does not classify arbitrary
//!   browser process arguments.
//! - `shutdown` expects `event:"done"` after the driver has reaped its browser
//!   and cleaned up the profile. The driver must then exit successfully.
//! - `event:"error"` with a `message` may report driver failures at any step.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use petal_metrics::{TreeMemorySummary, sample_process_tree};
use serde::{Deserialize, Serialize};

use crate::types::{
    BenchmarkMode, BenchmarkRunConfig, BrowserTarget, DualMatrixMode, MemorySample, RunCase,
    SampleSeries, WorkloadId,
};
use crate::workloads::{WorkloadSpec, workload};

const PROTOCOL: u16 = 1;
const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const KIB: u64 = 1024;
const MIB: u64 = KIB * KIB;

/// Collect one trial under the requested execution backend.
///
/// Real process-tree replay is currently supported on Windows and Linux.
pub fn collect(config: &BenchmarkRunConfig, case: RunCase) -> Result<SampleSeries, String> {
    if config.samples_per_run == 0 {
        return Err("a trial requires at least one sample".to_owned());
    }
    match config.mode {
        BenchmarkMode::Mock => Ok(mock_series(config, case)),
        BenchmarkMode::Replay => collect_replay(config, case),
    }
}

fn mock_series(config: &BenchmarkRunConfig, case: RunCase) -> SampleSeries {
    let seed = config.seed
        ^ (u64::from(case.browser as u8) << 40)
        ^ (u64::from(case.workload as u8) << 32)
        ^ u64::from(case.run);
    let treatment_variation = match case.matrix {
        DualMatrixMode::AdblockOff => 0,
        DualMatrixMode::AdblockOn => mock_jitter(seed ^ 0x2db9_0fec_739e_8b49, 64),
    };
    let trial_variation = mock_jitter(seed, 384) + treatment_variation;
    let samples = (0..config.samples_per_run)
        .map(|index| {
            let variation =
                trial_variation + mock_jitter(seed.wrapping_add(u64::from(index) + 1), 128);
            let elapsed_ms = config.sample_interval_ms.saturating_mul(u64::from(index));
            mock_sample(case, elapsed_ms, variation)
        })
        .collect();
    SampleSeries { case, samples }
}

fn mock_jitter(seed: u64, radius_kib: i64) -> i64 {
    // SplitMix64 with an explicit seed keeps runs reproducible across hosts.
    let mut bits = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    bits = (bits ^ (bits >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    bits = (bits ^ (bits >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    bits ^= bits >> 31;
    let span = (2 * radius_kib + 1).unsigned_abs();
    let kib = i64::try_from(bits % span).unwrap_or_default() - radius_kib;
    kib * 1024
}

fn mock_sample(case: RunCase, elapsed_ms: u64, variation: i64) -> MemorySample {
    let (base, enabled_delta, private_mib, renderers, requests) = match case.workload {
        WorkloadId::IdleStartup => (111, 2, 56, 0, 0),
        WorkloadId::OneActiveTab => (182, -3, 116, 1, 8),
        WorkloadId::TenMixedTabs => (405, -8, 255, 4, 80),
        WorkloadId::ThirtyMixedTabs => (420, -12, 273, 6, 240),
    };
    let browser_extra = match case.browser {
        BrowserTarget::Petal => 0,
        BrowserTarget::Chrome => 45,
        BrowserTarget::Edge => 52,
        BrowserTarget::Firefox => 33,
        BrowserTarget::Brave => 39,
        BrowserTarget::Safari => 27,
    };
    let enabled = case.matrix == DualMatrixMode::AdblockOn;
    let blocking_delta = if enabled { enabled_delta } else { 0 };
    let idle = case.workload == WorkloadId::IdleStartup;
    let renderer_count = renderers + u32::from(case.browser != BrowserTarget::Petal);
    let pss_bytes = ((base + browser_extra) * MIB)
        .saturating_add_signed(blocking_delta * 1024 * 1024 + variation);
    let uss_bytes = ((private_mib + browser_extra / 2) * MIB)
        .saturating_add_signed(blocking_delta * 512 * 1024 + variation / 2);
    MemorySample {
        elapsed_ms,
        pss_bytes,
        uss_bytes,
        private_working_set_bytes: uss_bytes,
        working_set_bytes: pss_bytes + 18 * MIB,
        gpu_uma_bytes: if idle {
            0
        } else {
            u64::from(renderer_count) * MIB
        },
        process_count: renderer_count + if idle { 2 } else { 4 },
        renderer_count,
        network_requests: Some(if enabled { requests / 2 } else { requests }),
        chrome_ui_uss_bytes: (case.browser == BrowserTarget::Petal).then_some(4 * MIB + 512 * KIB),
        collector: "mock".to_owned(),
    }
}

#[derive(Serialize)]
struct Request {
    protocol: u16,
    #[serde(flatten)]
    command: DriverCommand,
}

#[derive(Serialize)]
#[serde(tag = "command", rename_all = "kebab-case")]
enum DriverCommand {
    Prepare {
        case: RunCase,
        workload: WorkloadSpec,
    },
    Observe {
        sample: u32,
    },
    Shutdown,
}

#[derive(Debug, Deserialize)]
struct Response {
    protocol: u16,
    #[serde(flatten)]
    reply: DriverReply,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
enum DriverReply {
    Ready {
        pid: u32,
        matrix: DualMatrixMode,
    },
    Observation {
        renderer_count: u32,
        network_requests: Option<u32>,
        chrome_ui_uss_bytes: Option<u64>,
    },
    Done,
    Error {
        message: String,
    },
}

fn collect_replay(config: &BenchmarkRunConfig, case: RunCase) -> Result<SampleSeries, String> {
    if !cfg!(any(target_os = "windows", target_os = "linux")) {
        return Err(format!(
            "external browser process-tree sampling is unavailable on {}",
            std::env::consts::OS
        ));
    }
    let mut driver = ReplayDriver::start(config)?;
    let result = run_replay(config, case, &mut driver);
    match result {
        Ok(series) => {
            driver.finish()?;
            Ok(series)
        }
        Err(error) => {
            if driver.healthy {
                let _ = driver.finish();
            }
            Err(error)
        }
    }
}

fn run_replay(
    config: &BenchmarkRunConfig,
    case: RunCase,
    driver: &mut ReplayDriver,
) -> Result<SampleSeries, String> {
    let reply = driver.exchange(DriverCommand::Prepare {
        case,
        workload: workload(case.workload),
    })?;
    let DriverReply::Ready { pid, matrix } = reply else {
        return Err(format!("expected driver ready event, received {reply:?}"));
    };
    if pid == 0 {
        return Err("replay driver returned browser PID 0".to_owned());
    }
    if matrix != case.matrix {
        return Err(format!(
            "driver applied {matrix} for a {} trial",
            case.matrix
        ));
    }
    thread::sleep(Duration::from_millis(config.warmup_ms));
    let started_at = Instant::now();
    let mut samples = Vec::new();
    let mut previous_requests = None;
    for index in 0..config.samples_per_run {
        let scheduled =
            Duration::from_millis(config.sample_interval_ms.saturating_mul(u64::from(index)));
        thread::sleep(scheduled.saturating_sub(started_at.elapsed()));
        let reply = driver.exchange(DriverCommand::Observe { sample: index + 1 })?;
        let DriverReply::Observation {
            renderer_count,
            network_requests,
            chrome_ui_uss_bytes,
        } = reply
        else {
            return Err(format!(
                "expected driver observation event, received {reply:?}"
            ));
        };
        if case.workload == WorkloadId::IdleStartup && network_requests.is_none() {
            return Err("idle replay requires a measured network request count".to_owned());
        }
        if let Some(requests) = network_requests {
            if previous_requests.is_some_and(|previous| requests < previous) {
                return Err("driver network request count decreased during a trial".to_owned());
            }
            previous_requests = Some(requests);
        }
        let elapsed_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let tree = sample_process_tree(pid).map_err(|error| {
            format!("cannot sample browser process tree rooted at {pid}: {error}")
        })?;
        samples.push(browser_sample(
            &tree,
            elapsed_ms,
            renderer_count,
            network_requests,
            chrome_ui_uss_bytes,
        )?);
    }
    Ok(SampleSeries { case, samples })
}

fn browser_sample(
    tree: &TreeMemorySummary,
    elapsed_ms: u64,
    renderer_count: u32,
    network_requests: Option<u32>,
    chrome_ui_uss_bytes: Option<u64>,
) -> Result<MemorySample, String> {
    let process_count = u32::try_from(tree.process_count)
        .map_err(|_| "browser sample process tree is too large".to_owned())?;
    if !tree
        .processes
        .iter()
        .any(|process| process.pid == tree.root_pid)
    {
        return Err(format!(
            "browser root PID {} was missing from its process tree",
            tree.root_pid
        ));
    }
    if renderer_count >= process_count {
        return Err(format!(
            "driver reported {renderer_count} renderers in a browser tree with {process_count} sampled processes"
        ));
    }
    let collector = if cfg!(target_os = "windows") {
        if tree
            .processes
            .iter()
            .all(|process| process.collector == "win32-ex2")
        {
            "win32-ex2-private-working-set-pss-proxy"
        } else {
            "win32-private-working-set-pss-proxy-with-estimates"
        }
    } else {
        "linux-smaps-rollup-pss"
    };
    Ok(MemorySample {
        elapsed_ms,
        pss_bytes: tree.total_pss_bytes,
        uss_bytes: tree.total_uss_bytes,
        private_working_set_bytes: tree.total_private_working_set_bytes,
        working_set_bytes: tree.total_working_set_bytes,
        gpu_uma_bytes: tree.total_gpu_uma_bytes,
        process_count,
        renderer_count,
        network_requests,
        chrome_ui_uss_bytes,
        collector: collector.to_owned(),
    })
}

struct ReplayDriver {
    child: Child,
    requests: Option<SyncSender<Vec<u8>>>,
    replies: Receiver<Result<DriverReply, String>>,
    timeout: Duration,
    healthy: bool,
}

impl ReplayDriver {
    fn start(config: &BenchmarkRunConfig) -> Result<Self, String> {
        let executable = config
            .replay_driver
            .as_ref()
            .ok_or_else(|| "replay requires an explicit driver executable".to_owned())?;
        if config.timeout_secs == 0 {
            return Err("replay driver timeout must be positive".to_owned());
        }
        let child = Command::new(executable)
            .args(&config.replay_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| {
                format!(
                    "cannot start replay driver {}: {error}",
                    executable.display()
                )
            })?;
        let (request_tx, request_rx) = mpsc::sync_channel(1);
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let mut driver = Self {
            child,
            requests: Some(request_tx),
            replies: reply_rx,
            timeout: Duration::from_secs(config.timeout_secs),
            healthy: true,
        };
        let stdin = driver
            .child
            .stdin
            .take()
            .ok_or_else(|| "replay driver stdin pipe is unavailable".to_owned())?;
        let stdout = driver
            .child
            .stdout
            .take()
            .ok_or_else(|| "replay driver stdout pipe is unavailable".to_owned())?;
        // Bound both pipe operations using one worker. Dropping the request
        // channel closes it on normal exit. We never join a stuck pipe worker.
        thread::Builder::new()
            .name("petal-bench-replay-stdio".to_owned())
            .spawn(move || driver_io(stdin, stdout, &request_rx, &reply_tx))
            .map_err(|error| format!("cannot start replay driver pipe worker: {error}"))?;
        Ok(driver)
    }

    fn exchange(&mut self, command: DriverCommand) -> Result<DriverReply, String> {
        let request = Request {
            protocol: PROTOCOL,
            command,
        };
        let mut frame = serde_json::to_vec(&request)
            .map_err(|error| format!("cannot encode replay driver request: {error}"))?;
        if frame.len() >= MAX_REQUEST_BYTES {
            return Err("replay driver request exceeds the frame size limit".to_owned());
        }
        frame.push(b'\n');
        let transport = self.send_frame(frame);
        if transport.is_err() {
            self.healthy = false;
        }
        match transport? {
            DriverReply::Error { message } => Err(format!("replay driver error: {message}")),
            reply => Ok(reply),
        }
    }

    fn send_frame(&self, frame: Vec<u8>) -> Result<DriverReply, String> {
        self.requests
            .as_ref()
            .ok_or_else(|| "replay driver request pipe is closed".to_owned())?
            .try_send(frame)
            .map_err(|error| format!("cannot send request to replay driver pipe: {error}"))?;
        self.replies
            .recv_timeout(self.timeout)
            .map_err(|error| match error {
                RecvTimeoutError::Timeout => "replay driver response timed out".to_owned(),
                RecvTimeoutError::Disconnected => "replay driver reply pipe is closed".to_owned(),
            })?
    }

    fn finish(mut self) -> Result<(), String> {
        let reply = self.exchange(DriverCommand::Shutdown)?;
        if !matches!(reply, DriverReply::Done) {
            return Err(format!("expected driver done event, received {reply:?}"));
        }
        drop(self.requests.take());
        let start = Instant::now();
        loop {
            if let Some(status) = self
                .child
                .try_wait()
                .map_err(|error| format!("cannot check replay driver exit: {error}"))?
            {
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!("replay driver exited with {status}"))
                };
            }
            let remaining = self.timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return Err("replay driver did not exit after shutdown".to_owned());
            }
            thread::sleep(Duration::from_millis(10).min(remaining));
        }
    }
}

impl Drop for ReplayDriver {
    fn drop(&mut self) {
        drop(self.requests.take());
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            if self.child.kill().is_ok() {
                let _ = self.child.wait();
            } else {
                let _ = self.child.try_wait();
            }
        }
    }
}

fn driver_io(
    mut stdin: ChildStdin,
    stdout: ChildStdout,
    requests: &Receiver<Vec<u8>>,
    replies: &SyncSender<Result<DriverReply, String>>,
) {
    let mut stdout = BufReader::new(stdout);
    while let Ok(request) = requests.recv() {
        let result = stdin
            .write_all(&request)
            .and_then(|()| stdin.flush())
            .map_err(|error| format!("cannot write replay driver request: {error}"))
            .and_then(|()| read_response(&mut stdout));
        let failed = result.is_err();
        if replies.send(result).is_err() || failed {
            break;
        }
    }
}

fn read_response(reader: &mut impl BufRead) -> Result<DriverReply, String> {
    let mut raw = Vec::new();
    reader
        .take(MAX_RESPONSE_BYTES as u64 + 1)
        .read_until(b'\n', &mut raw)
        .map_err(|error| format!("cannot read replay driver response: {error}"))?;
    if raw.len() > MAX_RESPONSE_BYTES {
        return Err("replay driver response exceeds the frame size limit".to_owned());
    }
    if raw.last() != Some(&b'\n') {
        return Err("replay driver closed stdout before a complete response".to_owned());
    }
    let response: Response = serde_json::from_slice(&raw)
        .map_err(|error| format!("invalid replay driver response JSON: {error}"))?;
    if response.protocol != PROTOCOL {
        return Err(format!(
            "unsupported replay driver protocol {}",
            response.protocol
        ));
    }
    Ok(response.reply)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use petal_core::PSS_TARGETS;

    use super::*;

    fn mock_config() -> BenchmarkRunConfig {
        BenchmarkRunConfig {
            mode: BenchmarkMode::Mock,
            workloads: WorkloadId::ALL.to_vec(),
            browsers: vec![BrowserTarget::Petal],
            matrix_modes: DualMatrixMode::ALL.to_vec(),
            runs: 5,
            seed: 17,
            warmup_ms: 0,
            samples_per_run: 3,
            sample_interval_ms: 21,
            replay_driver: None,
            replay_args: Vec::new(),
            timeout_secs: 1,
        }
    }

    #[test]
    fn mock_samples_are_repeatable_bounded_and_vary_by_condition() {
        let config = mock_config();
        for (workload, budget) in WorkloadId::ALL.into_iter().zip(PSS_TARGETS) {
            let mut case = RunCase {
                workload,
                browser: BrowserTarget::Petal,
                matrix: DualMatrixMode::AdblockOff,
                run: 1,
            };
            let off = collect(&config, case).unwrap();
            assert_eq!(off, collect(&config, case).unwrap());
            case.matrix = DualMatrixMode::AdblockOn;
            let on = collect(&config, case).unwrap();
            assert_eq!(
                on.samples
                    .iter()
                    .map(|sample| sample.elapsed_ms)
                    .collect::<Vec<_>>(),
                [0, 21, 42]
            );
            assert_ne!(on.samples[0].pss_bytes, off.samples[0].pss_bytes);
            case.run = 2;
            let on_second = collect(&config, case).unwrap();
            assert_ne!(on.samples, on_second.samples);
            case.matrix = DualMatrixMode::AdblockOff;
            let off_second = collect(&config, case).unwrap();
            let difference = |on: &SampleSeries, off: &SampleSeries| {
                i128::from(on.samples[0].pss_bytes) - i128::from(off.samples[0].pss_bytes)
            };
            assert_ne!(difference(&on, &off), difference(&on_second, &off_second));
            for sample in off.samples.iter().chain(&on.samples) {
                assert_eq!(sample.collector, "mock");
                assert!(budget.passes_ci_pss(petal_metrics::bytes_to_mib(sample.pss_bytes)));
                if workload == WorkloadId::IdleStartup {
                    assert_eq!(sample.renderer_count, 0);
                    assert_eq!(sample.network_requests, Some(0));
                    assert!(sample.uss_bytes <= 64 * MIB);
                }
            }
        }
    }

    #[test]
    fn response_framing_rejects_wrong_version_and_incomplete_or_oversized_reply() {
        let mut valid = Cursor::new(
            b"{\"protocol\":1,\"event\":\"ready\",\"pid\":42,\"matrix\":\"adblock-off\"}\r\n",
        );
        assert!(matches!(
            read_response(&mut valid),
            Ok(DriverReply::Ready {
                pid: 42,
                matrix: DualMatrixMode::AdblockOff
            })
        ));
        let wrong_version = b"{\"protocol\":2,\"event\":\"done\"}\n";
        assert!(
            read_response(&mut Cursor::new(wrong_version))
                .unwrap_err()
                .contains("protocol 2")
        );
        let incomplete = b"{\"protocol\":1,\"event\":\"done\"}";
        assert!(
            read_response(&mut Cursor::new(incomplete))
                .unwrap_err()
                .contains("complete response")
        );
        let oversized = vec![b' '; MAX_RESPONSE_BYTES + 1];
        assert!(
            read_response(&mut Cursor::new(oversized))
                .unwrap_err()
                .contains("frame size")
        );
    }
}
