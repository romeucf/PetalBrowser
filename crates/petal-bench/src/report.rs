//! Statistical aggregation and benchmark report serialization.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use petal_core::{PSS_TARGETS, PssScenario};
use serde::Serialize;

use crate::types::{
    BenchmarkMode, BenchmarkRunConfig, BrowserTarget, DualMatrixMode, MemorySample, SampleSeries,
    WorkloadId,
};
use crate::workloads::workload_label;

type CellKey = (BrowserTarget, WorkloadId, DualMatrixMode);
type Trials = BTreeMap<u32, TrialMemory>;

#[derive(Debug, Clone, Copy)]
struct TrialMemory {
    pss: f64,
    uss: f64,
    private_working_set: f64,
    working_set: f64,
    gpu_uma: f64,
}

impl TrialMemory {
    fn new(samples: &[MemorySample]) -> Self {
        let within_trial = |field: fn(&MemorySample) -> u64| {
            let mut values: Vec<_> = samples.iter().map(field).collect();
            values.sort_unstable();
            f64::midpoint(
                mib(values[(values.len() - 1) / 2]),
                mib(values[values.len() / 2]),
            )
        };
        Self {
            pss: within_trial(|sample| sample.pss_bytes),
            uss: within_trial(|sample| sample.uss_bytes),
            private_working_set: within_trial(|sample| sample.private_working_set_bytes),
            working_set: within_trial(|sample| sample.working_set_bytes),
            gpu_uma: within_trial(|sample| sample.gpu_uma_bytes),
        }
    }

    fn difference(self, off: Self) -> Self {
        Self {
            pss: self.pss - off.pss,
            uss: self.uss - off.uss,
            private_working_set: self.private_working_set - off.private_working_set,
            working_set: self.working_set - off.working_set,
            gpu_uma: self.gpu_uma - off.gpu_uma,
        }
    }
}

// Native byte counts remain exact below 8 PiB. Beyond that, normal floating point
// rounding is preferable to truncation or saturation before statistical aggregation.
#[allow(clippy::cast_precision_loss)]
fn mib(bytes: u64) -> f64 {
    bytes as f64 / 1_048_576.0
}

#[derive(Debug, Clone, Copy, Serialize)]
struct ConfidenceInterval {
    lower: f64,
    upper: f64,
}

#[derive(Debug, Clone, Copy, Serialize)]
struct Statistics {
    n: usize,
    min: f64,
    max: f64,
    mean: f64,
    median: f64,
    p95: f64,
    standard_deviation: Option<f64>,
    mean_ci95: Option<ConfidenceInterval>,
}

impl Statistics {
    // Trial indices are u32, so the sample size is exactly representable as f64.
    #[allow(clippy::cast_precision_loss)]
    fn new(mut values: Vec<f64>) -> Self {
        values.sort_unstable_by(f64::total_cmp);
        let n = values.len();
        let mean = values.iter().sum::<f64>() / n as f64;
        let standard_deviation = (n > 1).then(|| {
            (values
                .iter()
                .map(|value| (value - mean).powi(2))
                .sum::<f64>()
                / (n - 1) as f64)
                .sqrt()
        });
        let mean_ci95 = standard_deviation.map(|deviation| {
            let half_width = t_critical(n - 1) * deviation / (n as f64).sqrt();
            ConfidenceInterval {
                lower: mean - half_width,
                upper: mean + half_width,
            }
        });
        Self {
            n,
            min: values[0],
            max: values[n - 1],
            mean,
            median: f64::midpoint(values[(n - 1) / 2], values[n / 2]),
            p95: p95(&values),
            standard_deviation,
            mean_ci95,
        }
    }
}

// R type 7 linear interpolation for rank (n - 1) * 0.95, calculated in
// integer twentieths so the rank has no floating-point boundary ambiguity.
#[allow(clippy::cast_precision_loss)]
fn p95(values: &[f64]) -> f64 {
    let last = values.len() - 1;
    let whole = last / 20 * 19;
    let fraction = last % 20 * 19;
    let lower = whole + fraction / 20;
    let weight = (fraction % 20) as f64 / 20.0;
    (values[(lower + 1).min(last)] - values[lower]).mul_add(weight, values[lower])
}

// NIST 0.975 critical values for small samples. For larger samples,
// use the critical value from a lower degrees-of-freedom anchor conservatively.
fn t_critical(degrees_of_freedom: usize) -> f64 {
    const CRITICAL: [f64; 30] = [
        12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262, 2.228, 2.201, 2.179, 2.160,
        2.145, 2.131, 2.120, 2.110, 2.101, 2.093, 2.086, 2.080, 2.074, 2.069, 2.064, 2.060, 2.056,
        2.052, 2.048, 2.045, 2.042,
    ];
    match degrees_of_freedom {
        1..=30 => CRITICAL[degrees_of_freedom - 1],
        31..=40 => 2.042,
        41..=60 => 2.022,
        61..=120 => 2.001,
        _ => 1.981,
    }
}

#[derive(Debug, Serialize)]
struct MemoryStatistics {
    #[serde(rename = "pss_mib")]
    pss: Statistics,
    #[serde(rename = "uss_mib")]
    uss: Statistics,
    #[serde(rename = "private_working_set_mib")]
    private_working_set: Statistics,
    #[serde(rename = "working_set_mib")]
    working_set: Statistics,
    #[serde(rename = "gpu_uma_mib")]
    gpu_uma: Statistics,
}

impl MemoryStatistics {
    fn new(trials: &[TrialMemory]) -> Self {
        let summarize =
            |field: fn(&TrialMemory) -> f64| Statistics::new(trials.iter().map(field).collect());
        Self {
            pss: summarize(|trial| trial.pss),
            uss: summarize(|trial| trial.uss),
            private_working_set: summarize(|trial| trial.private_working_set),
            working_set: summarize(|trial| trial.working_set),
            gpu_uma: summarize(|trial| trial.gpu_uma),
        }
    }
}

#[derive(Debug, Serialize)]
struct CellSummary {
    browser: BrowserTarget,
    workload: WorkloadId,
    matrix: DualMatrixMode,
    #[serde(flatten)]
    memory: MemoryStatistics,
}

#[derive(Debug, Serialize)]
struct PairedDifference {
    browser: BrowserTarget,
    workload: WorkloadId,
    #[serde(flatten)]
    on_minus_off: MemoryStatistics,
}

#[derive(Debug, Default, Serialize)]
struct GuardMetrics {
    #[serde(skip_serializing_if = "Option::is_none")]
    idle_pss_mb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    one_tab_pss_mb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ten_tabs_pss_mb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thirty_tabs_pss_mb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idle_uss_mb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idle_renderers: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idle_network_requests: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    chrome_ui_uss_mb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    total_gpu_uma_mb: Option<f64>,
}

impl GuardMetrics {
    fn new(cells: &[CellSummary], series: &[SampleSeries], matrix: Option<DualMatrixMode>) -> Self {
        let included = |browser, condition| {
            browser == BrowserTarget::Petal && matrix.is_none_or(|mode| mode == condition)
        };
        let petal_cells = cells
            .iter()
            .filter(|cell| included(cell.browser, cell.matrix));
        let petal_runs = series
            .iter()
            .filter(|run| included(run.case.browser, run.case.matrix));
        let samples = petal_runs.clone().flat_map(|run| run.samples.iter());
        let idle_samples = petal_runs
            .filter(|run| run.case.workload == WorkloadId::IdleStartup)
            .flat_map(|run| run.samples.iter());

        let mut metrics = Self {
            idle_uss_mb: idle_samples
                .clone()
                .map(|sample| sample.uss_bytes)
                .max()
                .map(mib),
            idle_renderers: idle_samples
                .clone()
                .map(|sample| sample.renderer_count)
                .max(),
            idle_network_requests: complete_max(idle_samples.map(|sample| sample.network_requests)),
            chrome_ui_uss_mb: complete_max(
                samples.clone().map(|sample| sample.chrome_ui_uss_bytes),
            )
            .map(mib),
            total_gpu_uma_mb: samples.map(|sample| sample.gpu_uma_bytes).max().map(mib),
            ..Self::default()
        };

        for cell in petal_cells {
            let by_workload = match cell.workload {
                WorkloadId::IdleStartup => &mut metrics.idle_pss_mb,
                WorkloadId::OneActiveTab => &mut metrics.one_tab_pss_mb,
                WorkloadId::TenMixedTabs => &mut metrics.ten_tabs_pss_mb,
                WorkloadId::ThirtyMixedTabs => &mut metrics.thirty_tabs_pss_mb,
            };
            let median = cell.memory.pss.median;
            *by_workload = Some(by_workload.map_or(median, |previous| previous.max(median)));
        }
        metrics
    }

    fn pss(&self, workload: WorkloadId) -> Option<f64> {
        match workload {
            WorkloadId::IdleStartup => self.idle_pss_mb,
            WorkloadId::OneActiveTab => self.one_tab_pss_mb,
            WorkloadId::TenMixedTabs => self.ten_tabs_pss_mb,
            WorkloadId::ThirtyMixedTabs => self.thirty_tabs_pss_mb,
        }
    }
}

fn complete_max<T: Ord>(values: impl IntoIterator<Item = Option<T>>) -> Option<T> {
    let mut max = None;
    for value in values {
        let value = value?;
        max = Some(match max {
            Some(previous) => Ord::max(previous, value),
            None => value,
        });
    }
    max
}

/// Serialized benchmark report with statistics, raw samples and CI-compatible guard metrics.
#[derive(Debug, Serialize)]
pub struct BenchmarkReport {
    schema_version: u32,
    mode: BenchmarkMode,
    platform: &'static str,
    architecture: &'static str,
    pss_semantics: &'static str,
    statistics_method: &'static str,
    seed: u64,
    runs: u32,
    warmup_ms: u64,
    samples_per_run: u32,
    sample_interval_ms: u64,
    workloads: Vec<WorkloadId>,
    browsers: Vec<BrowserTarget>,
    matrix_modes: Vec<DualMatrixMode>,
    series: Vec<SampleSeries>,
    cells: Vec<CellSummary>,
    paired_differences: Vec<PairedDifference>,
    petal_by_matrix: BTreeMap<DualMatrixMode, GuardMetrics>,
    #[serde(flatten)]
    guard_metrics: GuardMetrics,
}

const STATISTICS_METHOD: &str = "Summaries use independent trial medians and retain all trials. P95 uses linear interpolation. The two-sided 95% Student-t intervals estimate the mean, assuming approximately normal trial values or paired differences. Large-sample intervals use conservative critical values.";

fn valid_selection<T: Ord>(values: &[T]) -> bool {
    !values.is_empty() && values.iter().collect::<BTreeSet<_>>().len() == values.len()
}

fn group_trials(
    config: &BenchmarkRunConfig,
    series: &[SampleSeries],
) -> Result<BTreeMap<CellKey, Trials>, String> {
    if !valid_selection(&config.workloads)
        || !valid_selection(&config.browsers)
        || !valid_selection(&config.matrix_modes)
        || config.runs == 0
        || config.samples_per_run == 0
    {
        return Err(
            "report requires unique selections and positive trial and sample counts".into(),
        );
    }
    let cells = config.workloads.len() * config.browsers.len() * config.matrix_modes.len();
    let expected = usize::try_from(config.runs)
        .ok()
        .and_then(|runs| cells.checked_mul(runs));
    if expected != Some(series.len()) {
        return Err("report does not contain the configured number of trials".into());
    }
    let mut groups: BTreeMap<CellKey, Trials> = BTreeMap::new();
    for run in series {
        let case = run.case;
        if !config.workloads.contains(&case.workload)
            || !config.browsers.contains(&case.browser)
            || !config.matrix_modes.contains(&case.matrix)
            || !(1..=config.runs).contains(&case.run)
        {
            return Err(format!("unexpected trial {case:?}"));
        }
        if u32::try_from(run.samples.len()) != Ok(config.samples_per_run) {
            return Err(format!("incorrect sample count for trial {case:?}"));
        }
        if run
            .samples
            .windows(2)
            .any(|pair| pair[0].elapsed_ms > pair[1].elapsed_ms)
        {
            return Err(format!("samples out of order for trial {case:?}"));
        }
        let previous = groups
            .entry((case.browser, case.workload, case.matrix))
            .or_default()
            .insert(case.run, TrialMemory::new(&run.samples));
        if previous.is_some() {
            return Err(format!("duplicate trial {case:?}"));
        }
    }
    Ok(groups)
}

fn paired_differences(groups: &BTreeMap<CellKey, Trials>) -> Vec<PairedDifference> {
    groups
        .iter()
        .filter_map(|(&(browser, workload, matrix), off)| {
            if matrix != DualMatrixMode::AdblockOff {
                return None;
            }
            let on = groups.get(&(browser, workload, DualMatrixMode::AdblockOn))?;
            // Input validation ensures both groups contain every one-based trial index.
            let differences: Vec<_> = off
                .values()
                .zip(on.values())
                .map(|(&off, &on)| on.difference(off))
                .collect();
            Some(PairedDifference {
                browser,
                workload,
                on_minus_off: MemoryStatistics::new(&differences),
            })
        })
        .collect()
}

/// Validate complete trial coverage and aggregate the requested matrix.
pub fn build(
    config: &BenchmarkRunConfig,
    series: Vec<SampleSeries>,
) -> Result<BenchmarkReport, String> {
    let groups = group_trials(config, &series)?;
    let paired_differences = paired_differences(&groups);
    let cells: Vec<_> = groups
        .into_iter()
        .map(|((browser, workload, matrix), trials)| CellSummary {
            browser,
            workload,
            matrix,
            memory: MemoryStatistics::new(&trials.into_values().collect::<Vec<_>>()),
        })
        .collect();
    let petal_by_matrix = config
        .matrix_modes
        .iter()
        .copied()
        .filter(|_| config.browsers.contains(&BrowserTarget::Petal))
        .map(|matrix| (matrix, GuardMetrics::new(&cells, &series, Some(matrix))))
        .collect();
    let guard_metrics = GuardMetrics::new(&cells, &series, None);
    let pss_semantics = match (config.mode, std::env::consts::OS) {
        (BenchmarkMode::Mock, _) => "Synthetic process-tree PSS",
        (_, "windows") => "Windows private physical working set proxy",
        (_, "linux") => "Linux proportional set size",
        (_, "macos") => "macOS physical footprint proxy",
        _ => "Platform physical memory measurement",
    };
    Ok(BenchmarkReport {
        schema_version: 1,
        mode: config.mode,
        platform: std::env::consts::OS,
        architecture: std::env::consts::ARCH,
        pss_semantics,
        statistics_method: STATISTICS_METHOD,
        seed: config.seed,
        runs: config.runs,
        warmup_ms: config.warmup_ms,
        samples_per_run: config.samples_per_run,
        sample_interval_ms: config.sample_interval_ms,
        workloads: config.workloads.clone(),
        browsers: config.browsers.clone(),
        matrix_modes: config.matrix_modes.clone(),
        series,
        cells,
        paired_differences,
        petal_by_matrix,
        guard_metrics,
    })
}

impl BenchmarkReport {
    /// Serialize report data and flat Petal metrics for the Python gate.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Format the paired comparison, individual summaries and PSS budget checks.
    pub fn to_markdown(&self) -> String {
        let mut out = "# Petal memory benchmark\n\n".to_owned();
        let mode = match self.mode {
            BenchmarkMode::Mock => "mock",
            BenchmarkMode::Replay => "replay",
        };
        let _ = writeln!(
            out,
            "Mode `{mode}` on `{}-{}` with seed `{}`, {} trials per cell and {} samples per trial.\n",
            self.platform, self.architecture, self.seed, self.runs, self.samples_per_run
        );
        let _ = writeln!(
            out,
            "{}. Memory statistics use MiB. {}\n",
            self.pss_semantics, self.statistics_method
        );
        self.write_paired_markdown(&mut out);
        self.write_cell_markdown(&mut out);
        self.write_budget_markdown(&mut out);
        out
    }

    fn write_paired_markdown(&self, out: &mut String) {
        if self.paired_differences.is_empty() {
            return;
        }
        out.push_str(concat!(
            "## Dual matrix results\n\n",
            "| Browser | Workload | Adblock off PSS median (MiB) | Adblock on PSS median (MiB) | Paired mean change (MiB) | 95% CI (MiB) |\n",
            "| --- | --- | ---: | ---: | ---: | ---: |\n",
        ));
        let cells: BTreeMap<_, _> = self
            .cells
            .iter()
            .map(|cell| {
                (
                    (cell.browser, cell.workload, cell.matrix),
                    cell.memory.pss.median,
                )
            })
            .collect();
        for pair in &self.paired_differences {
            let browser = pair.browser;
            let workload = pair.workload;
            let off = cells[&(browser, workload, DualMatrixMode::AdblockOff)];
            let on = cells[&(browser, workload, DualMatrixMode::AdblockOn)];
            let label = workload_label(workload);
            let stats = pair.on_minus_off.pss;
            let interval = stats.mean_ci95.map_or_else(
                || "n/a".into(),
                |ci| format!("[{:+.2}, {:+.2}]", ci.lower, ci.upper),
            );
            let _ = writeln!(
                out,
                "| {browser} | {label} | {off:.2} | {on:.2} | {:+.2} | {interval} |",
                stats.mean
            );
        }
        out.push_str(
            "\nPaired changes use adblock on minus adblock off for matching trial indices.\n\n",
        );
    }

    fn write_cell_markdown(&self, out: &mut String) {
        out.push_str(concat!(
            "## Per-cell summaries\n\n",
            "| Browser | Workload | Condition | Trials | PSS median | PSS mean | Mean PSS 95% CI | PSS SD | PSS P95 | USS median | Private WS median | Shared UMA median |\n",
            "| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n",
        ));
        for cell in &self.cells {
            let pss = cell.memory.pss;
            let spread = pss
                .standard_deviation
                .map_or_else(|| "n/a".into(), |value| format!("{value:.2}"));
            let interval = pss.mean_ci95.map_or_else(
                || "n/a".into(),
                |ci| format!("[{:.2}, {:.2}]", ci.lower, ci.upper),
            );
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {:.2} | {:.2} | {interval} | {spread} | {:.2} | {:.2} | {:.2} | {:.2} |",
                cell.browser,
                workload_label(cell.workload),
                cell.matrix,
                pss.n,
                pss.median,
                pss.mean,
                pss.p95,
                cell.memory.uss.median,
                cell.memory.private_working_set.median,
                cell.memory.gpu_uma.median,
            );
        }
        out.push('\n');
    }

    fn write_budget_markdown(&self, out: &mut String) {
        if self.petal_by_matrix.is_empty() {
            return;
        }
        out.push_str(concat!(
            "## Petal PSS budgets\n\n",
            "| Workload | Highest condition median (MiB) | CI ceiling (MiB) | Status |\n",
            "| --- | ---: | ---: | --- |\n",
        ));
        for budget in PSS_TARGETS {
            let workload = match budget.scenario {
                PssScenario::IdleStartup => WorkloadId::IdleStartup,
                PssScenario::OneActiveTab => WorkloadId::OneActiveTab,
                PssScenario::TenMixedTabs => WorkloadId::TenMixedTabs,
                PssScenario::ThirtyMixedTabs => WorkloadId::ThirtyMixedTabs,
            };
            if let Some(pss) = self.guard_metrics.pss(workload) {
                let ceiling = budget.ci_max_pss_mb();
                let status = if budget.passes_ci_pss(pss) {
                    "PASS"
                } else {
                    "FAIL"
                };
                let label = workload_label(workload);
                let _ = writeln!(out, "| {label} | {pss:.2} | {ceiling:.2} | {status} |");
            }
        }
        out.push_str(
            "\nHistorical comparisons and hard idle limits are evaluated by the RAM regression gate.\n",
        );
    }
}

#[cfg(test)]
mod tests {
    use crate::types::RunCase;

    use super::*;

    fn config() -> BenchmarkRunConfig {
        BenchmarkRunConfig {
            mode: BenchmarkMode::Mock,
            workloads: vec![WorkloadId::IdleStartup],
            browsers: vec![BrowserTarget::Petal],
            matrix_modes: DualMatrixMode::ALL.to_vec(),
            runs: 2,
            seed: 42,
            warmup_ms: 0,
            samples_per_run: 3,
            sample_interval_ms: 1,
            replay_driver: None,
            replay_args: vec![],
            timeout_secs: 10,
        }
    }

    fn trial(
        browser: BrowserTarget,
        matrix: DualMatrixMode,
        run: u32,
        values: &[u64],
    ) -> SampleSeries {
        const MIB: u64 = 1024 * 1024;
        SampleSeries {
            case: RunCase {
                workload: WorkloadId::IdleStartup,
                browser,
                matrix,
                run,
            },
            samples: values
                .iter()
                .enumerate()
                .map(|(index, &value)| MemorySample {
                    elapsed_ms: u64::try_from(index).unwrap(),
                    pss_bytes: value * MIB,
                    uss_bytes: value * MIB / 2,
                    private_working_set_bytes: value * MIB / 2,
                    working_set_bytes: value * MIB,
                    gpu_uma_bytes: 0,
                    process_count: 1,
                    renderer_count: 0,
                    network_requests: Some(0),
                    chrome_ui_uss_bytes: Some(3 * MIB),
                    collector: "mock".into(),
                })
                .collect(),
        }
    }

    #[test]
    fn pairs_independent_trials_and_keeps_the_input_order() {
        let [off, on] = DualMatrixMode::ALL;
        let petal = BrowserTarget::Petal;
        let config = config();
        let series = vec![
            trial(petal, on, 2, &[6, 108, 110]),
            trial(petal, off, 1, &[96, 100, 300]),
            trial(petal, on, 1, &[0, 95, 1000]),
            trial(petal, off, 2, &[2, 105, 110]),
        ];
        let report = build(&config, series).unwrap();
        let pairs = report.paired_differences[0].on_minus_off.pss;
        assert_eq!(pairs.n, 2);
        assert!((pairs.mean + 1.0).abs() < f64::EPSILON);
        assert!((pairs.p95 - 2.6).abs() < 1e-12);
        let ci = pairs.mean_ci95.unwrap();
        assert!((ci.lower + 51.824).abs() < 1e-9);
        assert!((ci.upper - 49.824).abs() < 1e-9);
        let markdown = report.to_markdown();
        assert!(
            markdown
                .contains("| petal | Idle startup | 102.50 | 101.50 | -1.00 | [-51.82, +49.82] |")
        );
        let json: serde_json::Value = serde_json::from_str(&report.to_json().unwrap()).unwrap();
        assert_eq!(json["series"][0]["case"]["matrix"], "adblock-on");
        assert_eq!(json["series"][0]["case"]["run"], 2);
        assert_eq!(
            json["series"][2]["samples"][2]["pss_bytes"],
            1_048_576_000_u64
        );
    }

    #[test]
    fn only_petal_contributes_to_gate_and_idle_uses_worst_sample() {
        let [off, on] = DualMatrixMode::ALL;
        let petal = BrowserTarget::Petal;
        let chrome = BrowserTarget::Chrome;
        let config = BenchmarkRunConfig {
            browsers: vec![petal, chrome],
            runs: 1,
            ..config()
        };
        let mut petal_on = trial(petal, on, 1, &[102, 105, 110]);
        petal_on.samples[2].network_requests = None;
        let mut petal_off = trial(petal, off, 1, &[90, 100, 131]);
        petal_off.samples[2].renderer_count = 1;
        petal_off.samples[2].network_requests = Some(3);
        let series = vec![
            trial(chrome, on, 1, &[1500, 2000, 3000]),
            petal_on,
            trial(chrome, off, 1, &[1000, 1500, 2000]),
            petal_off,
        ];
        let report = build(&config, series).unwrap();
        let json: serde_json::Value = serde_json::from_str(&report.to_json().unwrap()).unwrap();
        assert_eq!(json["idle_pss_mb"], 105.0);
        assert_eq!(json["idle_uss_mb"], 65.5);
        assert_eq!(json["idle_renderers"], 1);
        assert!(json.get("idle_network_requests").is_none());
        assert_eq!(
            json["petal_by_matrix"]["adblock-off"]["idle_network_requests"],
            3
        );
        assert!(
            json["petal_by_matrix"]["adblock-on"]
                .get("idle_network_requests")
                .is_none()
        );
        assert!(json.get("one_tab_pss_mb").is_none());
        assert!(
            report.paired_differences[0]
                .on_minus_off
                .pss
                .mean_ci95
                .is_none()
        );
    }

    #[test]
    fn refuses_duplicate_missing_and_nonmonotonic_data() {
        let [off, on] = DualMatrixMode::ALL;
        let petal = BrowserTarget::Petal;
        let config = BenchmarkRunConfig {
            runs: 1,
            ..config()
        };
        let off_trial = trial(petal, off, 1, &[90, 100, 115]);
        assert!(build(&config, vec![off_trial.clone()]).is_err());
        assert!(build(&config, vec![off_trial.clone(), off_trial.clone()]).is_err());
        let mut on_trial = trial(petal, on, 1, &[80, 90, 105]);
        on_trial.samples.swap(0, 2);
        assert!(build(&config, vec![on_trial, off_trial]).is_err());
    }
}
