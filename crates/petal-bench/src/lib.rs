//! Dual-matrix browser memory benchmarking.

#![forbid(unsafe_code)]

pub mod replay;
pub mod report;
pub mod types;
pub mod workloads;

use report::BenchmarkReport;
use types::{BenchmarkMode, BenchmarkRunConfig};

/// Validate, schedule, collect and summarize a benchmark.
pub fn run(config: &BenchmarkRunConfig) -> Result<BenchmarkReport, String> {
    config.validate()?;
    let cases = workloads::plan(config);
    let mut series = Vec::with_capacity(cases.len());
    for case in cases {
        let result = replay::collect(config, case).map_err(|err| {
            format!(
                "{} / {} / {} / run {}: {err}",
                case.browser, case.workload, case.matrix, case.run
            )
        })?;
        series.push(result);
    }
    report::build(config, series)
}

impl BenchmarkRunConfig {
    /// Verify that the selected matrix has a bounded, unambiguous schedule.
    pub fn validate(&self) -> Result<(), String> {
        unique_selection(&self.workloads, "workloads")?;
        unique_selection(&self.browsers, "browsers")?;
        unique_selection(&self.matrix_modes, "matrix modes")?;
        if !(1..=100).contains(&self.runs) {
            return Err("runs must be between 1 and 100".into());
        }
        if !(1..=120).contains(&self.samples_per_run) {
            return Err("samples per run must be between 1 and 120".into());
        }
        if self.samples_per_run > 1 && self.sample_interval_ms == 0 {
            return Err("multiple samples require a positive sample interval".into());
        }
        if self.warmup_ms > 600_000 || self.sample_interval_ms > 600_000 {
            return Err("warm-up and sample interval must each be at most 600000 ms".into());
        }
        if self.mode == BenchmarkMode::Replay {
            if self.replay_driver.is_none() {
                return Err("replay mode requires a driver executable".into());
            }
            if !(1..=600).contains(&self.timeout_secs) {
                return Err("driver timeout must be between 1 and 600 seconds".into());
            }
        } else if self.replay_driver.is_some() || !self.replay_args.is_empty() {
            return Err("driver options require replay mode".into());
        }
        Ok(())
    }
}

fn unique_selection<T: Ord + Copy>(values: &[T], label: &str) -> Result<(), String> {
    let unique: std::collections::BTreeSet<_> = values.iter().copied().collect();
    if unique.is_empty() || unique.len() != values.len() {
        return Err(format!(
            "{label} must be nonempty and contain no duplicates"
        ));
    }
    Ok(())
}
