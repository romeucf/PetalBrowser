//! Linux PSI (`/proc/pressure/memory`) and cgroups v2 memory pressure sensor.
//!
//! Uses 100% safe Rust and polls kernel/cgroup files at [`LINUX_POLL_INTERVAL`],
//! emitting [`MemoryPressureLevel`] transitions on a bounded channel.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::engine::MemoryPressureLevel;
use crate::pressure::contract::{
    MemoryPressureMonitor, PRESSURE_CHANNEL_CAPACITY, PressureError, SystemMemoryInfo,
};

/// Default polling interval for [`LinuxMemoryPressureSensor`] (`2` seconds).
pub const LINUX_POLL_INTERVAL: Duration = Duration::from_secs(2);

const LEVEL_NONE: u8 = 0;
const LEVEL_MODERATE: u8 = 1;
const LEVEL_CRITICAL: u8 = 2;

const PSI_SOME_MODERATE_AVG10: f64 = 10.0;
const PSI_SOME_CRITICAL_AVG10: f64 = 40.0;
const PSI_FULL_MODERATE_AVG10: f64 = 2.0;
const PSI_FULL_CRITICAL_AVG10: f64 = 10.0;
const CGROUP_MODERATE_RATIO: f64 = 0.80;
const CGROUP_CRITICAL_RATIO: f64 = 0.90;

/// Parsed metrics for a single line (`some` or `full`) from `/proc/pressure/memory`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PsiMetricLine {
    /// 10-second moving average percentage (`0.0..=100.0`).
    pub avg10: f64,
    /// 60-second moving average percentage (`0.0..=100.0`).
    pub avg60: f64,
    /// 300-second moving average percentage (`0.0..=100.0`).
    pub avg300: f64,
    /// Cumulative stall time in microseconds.
    pub total_us: u64,
}

/// Combined `some` and `full` PSI memory stall metrics from `/proc/pressure/memory`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PsiMemoryMetrics {
    /// Stall metrics where at least one task was delayed on memory.
    pub some: PsiMetricLine,
    /// Stall metrics where all non-idle tasks were stalled on memory.
    pub full: PsiMetricLine,
}

/// Parses a single `/proc/pressure/memory` line into [`PsiMetricLine`].
fn parse_psi_line(tokens: &[&str], kind: &str) -> Result<PsiMetricLine, PressureError> {
    let mut avg10: Option<f64> = None;
    let mut avg60: Option<f64> = None;
    let mut avg300: Option<f64> = None;
    let mut total_us: Option<u64> = None;

    for token in tokens {
        let Some((key, val)) = token.split_once('=') else {
            return Err(PressureError::ParseError(format!(
                "malformed PSI token in `{kind}` line: {token}"
            )));
        };
        match key {
            "avg10" => avg10 = Some(parse_f64_field(val, kind, "avg10")?),
            "avg60" => avg60 = Some(parse_f64_field(val, kind, "avg60")?),
            "avg300" => avg300 = Some(parse_f64_field(val, kind, "avg300")?),
            "total" => {
                total_us = Some(val.parse::<u64>().map_err(|err| {
                    PressureError::ParseError(format!(
                        "invalid `total` in PSI `{kind}` line: {err}"
                    ))
                })?);
            }
            _ => {}
        }
    }

    Ok(PsiMetricLine {
        avg10: avg10.ok_or_else(|| missing_psi_field(kind, "avg10"))?,
        avg60: avg60.ok_or_else(|| missing_psi_field(kind, "avg60"))?,
        avg300: avg300.ok_or_else(|| missing_psi_field(kind, "avg300"))?,
        total_us: total_us.ok_or_else(|| missing_psi_field(kind, "total"))?,
    })
}

fn parse_f64_field(val: &str, kind: &str, field: &str) -> Result<f64, PressureError> {
    let parsed = val.parse::<f64>().map_err(|err| {
        PressureError::ParseError(format!("invalid `{field}` in PSI `{kind}` line: {err}"))
    })?;
    if !parsed.is_finite() || parsed < 0.0 {
        return Err(PressureError::ParseError(format!(
            "non-finite or negative `{field}` in PSI `{kind}` line: {val}"
        )));
    }
    Ok(parsed)
}

fn missing_psi_field(kind: &str, field: &str) -> PressureError {
    PressureError::ParseError(format!("missing `{field}` in PSI `{kind}` line"))
}

/// Parses standard Linux `/proc/pressure/memory` content into [`PsiMemoryMetrics`].
///
/// Expects both `some` and `full` lines containing `avg10`, `avg60`, `avg300`, and `total` fields.
pub fn parse_psi_memory(content: &str) -> Result<PsiMemoryMetrics, PressureError> {
    let mut some: Option<PsiMetricLine> = None;
    let mut full: Option<PsiMetricLine> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(kind) = parts.next() else {
            continue;
        };
        let rest: Vec<&str> = parts.collect();
        match kind {
            "some" => some = Some(parse_psi_line(&rest, "some")?),
            "full" => full = Some(parse_psi_line(&rest, "full")?),
            _ => {}
        }
    }

    Ok(PsiMemoryMetrics {
        some: some.ok_or_else(|| {
            PressureError::ParseError("missing `some` line in PSI memory output".to_owned())
        })?,
        full: full.ok_or_else(|| {
            PressureError::ParseError("missing `full` line in PSI memory output".to_owned())
        })?,
    })
}

#[allow(clippy::cast_precision_loss)]
const fn u64_to_f64(value: u64) -> f64 {
    value as f64
}

/// Computes the cgroups v2 memory usage ratio (`current / limit`), returning `None` if `limit == 0`.
pub fn parse_cgroup_v2_ratio(current: u64, limit: u64) -> Option<f64> {
    if limit == 0 {
        return None;
    }
    Some((u64_to_f64(current) / u64_to_f64(limit)).clamp(0.0, 1.0))
}

/// Parses a cgroups v2 `memory.max` file value (`"max"` or integer byte limit).
///
/// Returns `Ok(None)` when the cgroup limit is `"max"` (unlimited).
pub fn parse_cgroup_v2_limit(raw: &str) -> Result<Option<u64>, PressureError> {
    let trimmed = raw.trim();
    if trimmed == "max" {
        return Ok(None);
    }
    let bytes = trimmed.parse::<u64>().map_err(|err| {
        PressureError::ParseError(format!("invalid cgroup v2 memory.max `{trimmed}`: {err}"))
    })?;
    Ok(Some(bytes))
}

/// Parses `/proc/meminfo` text (`MemTotal:` and `MemAvailable:` in KiB) into [`SystemMemoryInfo`].
pub fn parse_proc_meminfo(content: &str) -> Result<SystemMemoryInfo, PressureError> {
    let mut mem_total_kib: Option<u64> = None;
    let mut mem_available_kib: Option<u64> = None;

    for line in content.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let value_kib = || {
            let num_str = rest.split_whitespace().next().ok_or_else(|| {
                PressureError::ParseError(format!("missing value for `{key}` in /proc/meminfo"))
            })?;
            num_str.parse::<u64>().map_err(|err| {
                PressureError::ParseError(format!("invalid `{key}` value `{num_str}`: {err}"))
            })
        };
        match key.trim() {
            "MemTotal" => mem_total_kib = Some(value_kib()?),
            "MemAvailable" => mem_available_kib = Some(value_kib()?),
            _ => {}
        }
    }

    let total_kib = mem_total_kib.ok_or_else(|| {
        PressureError::ParseError("missing `MemTotal` in /proc/meminfo".to_owned())
    })?;
    let available_kib = mem_available_kib.ok_or_else(|| {
        PressureError::ParseError("missing `MemAvailable` in /proc/meminfo".to_owned())
    })?;

    let total_physical_bytes = total_kib.saturating_mul(1024);
    let available_physical_bytes = available_kib.saturating_mul(1024);
    let memory_load_percent = if total_kib == 0 {
        0
    } else {
        let used_kib = total_kib.saturating_sub(available_kib.min(total_kib));
        let pct = used_kib.saturating_mul(100) / total_kib;
        u32::try_from(pct.min(100)).unwrap_or(100)
    };

    Ok(SystemMemoryInfo {
        total_physical_bytes,
        available_physical_bytes,
        commit_total_bytes: 0,
        commit_limit_bytes: 0,
        memory_load_percent,
    })
}

/// Classifies Linux memory pressure from optional PSI metrics and cgroups v2 usage ratio.
///
/// - `Critical`: `full.avg10 >= 10.0` || `some.avg10 >= 40.0` || `cgroup_ratio >= 0.90`
/// - `Moderate`: `some.avg10 >= 10.0` || `full.avg10 >= 2.0` || `cgroup_ratio >= 0.80`
/// - `None`: otherwise.
pub fn classify_linux_memory_pressure(
    psi: Option<&PsiMemoryMetrics>,
    cgroup_ratio: Option<f64>,
) -> Option<MemoryPressureLevel> {
    let is_critical_psi = psi.is_some_and(|m| {
        m.full.avg10 >= PSI_FULL_CRITICAL_AVG10 || m.some.avg10 >= PSI_SOME_CRITICAL_AVG10
    });
    let is_critical_cgroup = cgroup_ratio.is_some_and(|r| r >= CGROUP_CRITICAL_RATIO);
    if is_critical_psi || is_critical_cgroup {
        return Some(MemoryPressureLevel::Critical);
    }

    let is_moderate_psi = psi.is_some_and(|m| {
        m.some.avg10 >= PSI_SOME_MODERATE_AVG10 || m.full.avg10 >= PSI_FULL_MODERATE_AVG10
    });
    let is_moderate_cgroup = cgroup_ratio.is_some_and(|r| r >= CGROUP_MODERATE_RATIO);
    if is_moderate_psi || is_moderate_cgroup {
        return Some(MemoryPressureLevel::Moderate);
    }

    None
}

const fn encode_level(level: Option<MemoryPressureLevel>) -> u8 {
    match level {
        None => LEVEL_NONE,
        Some(MemoryPressureLevel::Moderate) => LEVEL_MODERATE,
        Some(MemoryPressureLevel::Critical) => LEVEL_CRITICAL,
    }
}

const fn decode_level(raw: u8) -> Option<MemoryPressureLevel> {
    match raw {
        LEVEL_MODERATE => Some(MemoryPressureLevel::Moderate),
        LEVEL_CRITICAL => Some(MemoryPressureLevel::Critical),
        _ => None,
    }
}

fn sample_paths(
    psi_path: &Path,
    cgroup_current_path: &Path,
    cgroup_max_path: &Path,
) -> Option<MemoryPressureLevel> {
    let psi = fs::read_to_string(psi_path)
        .ok()
        .and_then(|s| parse_psi_memory(&s).ok());

    let cgroup_ratio = fs::read_to_string(cgroup_current_path)
        .ok()
        .and_then(|cur_raw| cur_raw.trim().parse::<u64>().ok())
        .zip(
            fs::read_to_string(cgroup_max_path)
                .ok()
                .and_then(|max_raw| parse_cgroup_v2_limit(&max_raw).ok())
                .flatten(),
        )
        .and_then(|(current, limit)| parse_cgroup_v2_ratio(current, limit));

    classify_linux_memory_pressure(psi.as_ref(), cgroup_ratio)
}

struct SensorShared {
    running: AtomicBool,
    current_level: AtomicU8,
    stop_signal: (Mutex<bool>, Condvar),
}

/// Linux PSI (`/proc/pressure/memory`) and cgroups v2 memory pressure monitor.
pub struct LinuxMemoryPressureSensor {
    shared: Arc<SensorShared>,
    rx: mpsc::Receiver<MemoryPressureLevel>,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for LinuxMemoryPressureSensor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinuxMemoryPressureSensor")
            .field("running", &self.is_running())
            .field("current_level", &self.current_level())
            .finish_non_exhaustive()
    }
}

impl LinuxMemoryPressureSensor {
    /// Starts the Linux PSI/cgroups v2 memory pressure sensor using standard kernel paths.
    ///
    /// Returns [`PressureError::UnsupportedPlatform`] on non-Linux hosts.
    pub fn start() -> Result<Self, PressureError> {
        #[cfg(target_os = "linux")]
        {
            Self::start_with_paths(
                PathBuf::from("/proc/pressure/memory"),
                PathBuf::from("/sys/fs/cgroup/memory.current"),
                PathBuf::from("/sys/fs/cgroup/memory.max"),
                LINUX_POLL_INTERVAL,
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err(PressureError::UnsupportedPlatform("linux"))
        }
    }

    /// Starts the polling sensor against explicit filesystem paths (enables deterministic fixture tests).
    pub fn start_with_paths(
        psi_path: PathBuf,
        cgroup_current_path: PathBuf,
        cgroup_max_path: PathBuf,
        poll_interval: Duration,
    ) -> Result<Self, PressureError> {
        let (tx, rx) = mpsc::sync_channel::<MemoryPressureLevel>(PRESSURE_CHANNEL_CAPACITY);
        let shared = Arc::new(SensorShared {
            running: AtomicBool::new(true),
            current_level: AtomicU8::new(LEVEL_NONE),
            stop_signal: (Mutex::new(false), Condvar::new()),
        });

        let thread_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("petal-linux-pressure".to_owned())
            .spawn(move || {
                poll_loop(
                    &thread_shared,
                    &tx,
                    &psi_path,
                    &cgroup_current_path,
                    &cgroup_max_path,
                    poll_interval,
                );
            })
            .map_err(|err| {
                PressureError::OsError(format!("failed to spawn Linux sensor: {err}"))
            })?;

        Ok(Self {
            shared,
            rx,
            worker: Some(worker),
        })
    }
}

fn poll_loop(
    shared: &SensorShared,
    tx: &mpsc::SyncSender<MemoryPressureLevel>,
    psi_path: &Path,
    cgroup_current_path: &Path,
    cgroup_max_path: &Path,
    poll_interval: Duration,
) {
    let mut prev_level: Option<MemoryPressureLevel> = None;
    let (lock, cvar) = &shared.stop_signal;

    loop {
        let level = sample_paths(psi_path, cgroup_current_path, cgroup_max_path);
        shared
            .current_level
            .store(encode_level(level), Ordering::Release);

        if level != prev_level {
            if let Some(active) = level {
                let _ = tx.try_send(active);
            }
            prev_level = level;
        }

        let guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *guard {
            break;
        }
        let (guard, _) = cvar
            .wait_timeout(guard, poll_interval)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *guard {
            break;
        }
    }

    shared.running.store(false, Ordering::Release);
}

impl MemoryPressureMonitor for LinuxMemoryPressureSensor {
    fn backend_name(&self) -> &'static str {
        "linux-psi-cgroupv2"
    }

    fn is_running(&self) -> bool {
        self.shared.running.load(Ordering::Acquire)
    }

    fn current_level(&self) -> Option<MemoryPressureLevel> {
        decode_level(self.shared.current_level.load(Ordering::Acquire))
    }

    fn try_recv(&self) -> Option<MemoryPressureLevel> {
        self.rx.try_recv().ok()
    }

    fn recv_timeout(&self, timeout: Duration) -> Option<MemoryPressureLevel> {
        self.rx.recv_timeout(timeout).ok()
    }

    fn query_system_memory(&self) -> Result<SystemMemoryInfo, PressureError> {
        #[cfg(target_os = "linux")]
        {
            let content = fs::read_to_string("/proc/meminfo").map_err(|err| {
                PressureError::OsError(format!("failed to read /proc/meminfo: {err}"))
            })?;
            parse_proc_meminfo(&content)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err(PressureError::UnsupportedPlatform("linux"))
        }
    }

    fn shutdown(&mut self) -> Result<(), PressureError> {
        let Some(handle) = self.worker.take() else {
            return Err(PressureError::AlreadyStopped);
        };

        let (lock, cvar) = &self.shared.stop_signal;
        {
            let mut stop = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *stop = true;
        }
        cvar.notify_all();

        let _ = handle.join();
        self.shared.running.store(false, Ordering::Release);
        Ok(())
    }
}

impl Drop for LinuxMemoryPressureSensor {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_psi_memory() {
        let sample = "\
some avg10=12.50 avg60=8.20 avg300=4.10 total=123456
full avg10=1.25 avg60=0.80 avg300=0.40 total=45678
";
        let metrics = parse_psi_memory(sample).expect("valid PSI output should parse");
        assert!((metrics.some.avg10 - 12.50).abs() < f64::EPSILON);
        assert!((metrics.some.avg60 - 8.20).abs() < f64::EPSILON);
        assert!((metrics.some.avg300 - 4.10).abs() < f64::EPSILON);
        assert_eq!(metrics.some.total_us, 123_456);

        assert!((metrics.full.avg10 - 1.25).abs() < f64::EPSILON);
        assert!((metrics.full.avg60 - 0.80).abs() < f64::EPSILON);
        assert!((metrics.full.avg300 - 0.40).abs() < f64::EPSILON);
        assert_eq!(metrics.full.total_us, 45_678);
    }

    #[test]
    fn rejects_malformed_or_missing_psi_memory() {
        let missing_full = "some avg10=1.00 avg60=1.00 avg300=1.00 total=10\n";
        assert!(matches!(
            parse_psi_memory(missing_full),
            Err(PressureError::ParseError(_))
        ));

        let bad_number = "\
some avg10=notanumber avg60=1.00 avg300=1.00 total=10
full avg10=0.00 avg60=0.00 avg300=0.00 total=0
";
        assert!(matches!(
            parse_psi_memory(bad_number),
            Err(PressureError::ParseError(_))
        ));
    }

    #[test]
    fn computes_cgroup_v2_ratio_and_limit() {
        assert_eq!(parse_cgroup_v2_ratio(500, 0), None);
        let ratio = parse_cgroup_v2_ratio(900, 1000).expect("non-zero limit yields ratio");
        assert!((ratio - 0.90).abs() < 1e-12);

        assert_eq!(parse_cgroup_v2_limit("max\n").expect("max"), None);
        assert_eq!(
            parse_cgroup_v2_limit("1073741824\n").expect("bytes"),
            Some(1_073_741_824)
        );
        assert!(matches!(
            parse_cgroup_v2_limit("invalid"),
            Err(PressureError::ParseError(_))
        ));
    }

    #[test]
    fn parses_proc_meminfo() {
        let meminfo = "\
MemTotal:       16384000 kB
MemFree:         2048000 kB
MemAvailable:    8192000 kB
Buffers:          512000 kB
";
        let info = parse_proc_meminfo(meminfo).expect("valid meminfo");
        assert_eq!(info.total_physical_bytes, 16_384_000 * 1024);
        assert_eq!(info.available_physical_bytes, 8_192_000 * 1024);
        assert_eq!(info.memory_load_percent, 50);
    }

    #[test]
    fn classifies_linux_memory_pressure_thresholds() {
        let nominal = PsiMemoryMetrics {
            some: PsiMetricLine {
                avg10: 5.0,
                avg60: 2.0,
                avg300: 1.0,
                total_us: 100,
            },
            full: PsiMetricLine {
                avg10: 0.5,
                avg60: 0.2,
                avg300: 0.1,
                total_us: 10,
            },
        };
        assert_eq!(
            classify_linux_memory_pressure(Some(&nominal), Some(0.50)),
            None
        );

        // Moderate via cgroup >= 0.80
        assert_eq!(
            classify_linux_memory_pressure(Some(&nominal), Some(0.80)),
            Some(MemoryPressureLevel::Moderate)
        );

        // Critical via cgroup >= 0.90
        assert_eq!(
            classify_linux_memory_pressure(Some(&nominal), Some(0.90)),
            Some(MemoryPressureLevel::Critical)
        );

        // Moderate via some.avg10 >= 10.0
        let mod_some = PsiMemoryMetrics {
            some: PsiMetricLine {
                avg10: 10.0,
                ..nominal.some
            },
            ..nominal
        };
        assert_eq!(
            classify_linux_memory_pressure(Some(&mod_some), None),
            Some(MemoryPressureLevel::Moderate)
        );

        // Moderate via full.avg10 >= 2.0
        let mod_full = PsiMemoryMetrics {
            full: PsiMetricLine {
                avg10: 2.0,
                ..nominal.full
            },
            ..nominal
        };
        assert_eq!(
            classify_linux_memory_pressure(Some(&mod_full), None),
            Some(MemoryPressureLevel::Moderate)
        );

        // Critical via some.avg10 >= 40.0
        let crit_some = PsiMemoryMetrics {
            some: PsiMetricLine {
                avg10: 40.0,
                ..nominal.some
            },
            ..nominal
        };
        assert_eq!(
            classify_linux_memory_pressure(Some(&crit_some), None),
            Some(MemoryPressureLevel::Critical)
        );

        // Critical via full.avg10 >= 10.0
        let crit_full = PsiMemoryMetrics {
            full: PsiMetricLine {
                avg10: 10.0,
                ..nominal.full
            },
            ..nominal
        };
        assert_eq!(
            classify_linux_memory_pressure(Some(&crit_full), None),
            Some(MemoryPressureLevel::Critical)
        );
    }

    #[test]
    fn fixture_sensor_emits_pressure_and_shuts_down_immediately() {
        let dir =
            std::env::temp_dir().join(format!("petal_linux_pressure_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let psi_path = dir.join("psi_memory");
        let cur_path = dir.join("memory.current");
        let max_path = dir.join("memory.max");

        fs::write(
            &psi_path,
            "some avg10=15.00 avg60=5.00 avg300=1.00 total=500\n\
             full avg10=0.50 avg60=0.10 avg300=0.00 total=10\n",
        )
        .expect("write psi");
        fs::write(&cur_path, "500\n").expect("write cur");
        fs::write(&max_path, "1000\n").expect("write max");

        let mut sensor = LinuxMemoryPressureSensor::start_with_paths(
            psi_path,
            cur_path,
            max_path,
            Duration::from_secs(30),
        )
        .expect("fixture sensor starts");

        assert_eq!(sensor.backend_name(), "linux-psi-cgroupv2");
        let evt = sensor
            .recv_timeout(Duration::from_secs(2))
            .expect("should emit Moderate from fixture");
        assert_eq!(evt, MemoryPressureLevel::Moderate);
        assert_eq!(sensor.current_level(), Some(MemoryPressureLevel::Moderate));

        sensor.shutdown().expect("first shutdown succeeds");
        assert!(!sensor.is_running());
        assert_eq!(sensor.shutdown(), Err(PressureError::AlreadyStopped));

        let _ = fs::remove_dir_all(&dir);
    }
}
