//! Command-line entry point for the Petal memory benchmark.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use petal_bench::types::{
    BenchmarkMode, BenchmarkRunConfig, BrowserTarget, DualMatrixMode, WorkloadId,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliMode {
    Mock,
    Replay,
    Probe,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Adblock {
    Off,
    On,
}

#[derive(Debug, Parser)]
#[command(about = "Run a dual-matrix memory benchmark or probe the native collector")]
struct Cli {
    /// Synthetic trials, live replay, or a one-shot native process-tree sample.
    #[arg(long, value_enum, default_value_t = CliMode::Mock)]
    mode: CliMode,

    /// Comma-separated workload IDs, or all.
    #[arg(long, value_delimiter = ',', default_value = "all")]
    workloads: Vec<String>,

    /// Comma-separated browser IDs.
    #[arg(long, value_delimiter = ',', default_value = "petal")]
    browsers: Vec<String>,

    /// Run both content-blocking treatments.
    #[arg(long, conflicts_with = "adblock")]
    dual_matrix: bool,

    /// Run one content-blocking treatment. The default is off.
    #[arg(long, value_enum)]
    adblock: Option<Adblock>,

    /// Independent trials per browser, workload and treatment.
    #[arg(long, default_value_t = 5)]
    runs: u32,

    /// Reproducible trial-order and mock data seed (decimal).
    #[arg(long, default_value_t = 2026)]
    seed: u64,

    /// Milliseconds to settle after the replay driver signals readiness.
    #[arg(long, default_value_t = 30_000)]
    warmup_ms: u64,

    /// Memory snapshots per trial.
    #[arg(long, default_value_t = 5)]
    samples_per_run: u32,

    /// Time between snapshots in milliseconds.
    #[arg(long, default_value_t = 1_000)]
    sample_interval_ms: u64,

    /// Maximum time to wait for a replay-driver response in seconds.
    #[arg(long, default_value_t = 60)]
    timeout_secs: u64,

    /// Executable implementing the benchmark replay protocol.
    #[arg(long, value_name = "PATH")]
    replay_driver: Option<PathBuf>,

    /// Literal replay-driver argument. Repeat for multiple arguments.
    #[arg(long, value_name = "ARG", allow_hyphen_values = true)]
    replay_arg: Vec<String>,

    /// Root PID for probe mode. The default is the benchmark process itself.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pid: Option<u32>,

    /// Write the raw samples and summary as JSON.
    #[arg(long, value_name = "PATH")]
    json_out: Option<PathBuf>,

    /// Write the Markdown summary instead of printing it.
    #[arg(long, value_name = "PATH")]
    md_out: Option<PathBuf>,
}

impl Cli {
    fn benchmark_config(&self) -> Result<BenchmarkRunConfig, String> {
        let workloads = if self.workloads == ["all"] {
            WorkloadId::ALL.to_vec()
        } else {
            selection(
                &self.workloads,
                &WorkloadId::ALL,
                WorkloadId::id,
                "workload",
            )?
        };
        let browsers = selection(
            &self.browsers,
            &BrowserTarget::ALL,
            BrowserTarget::id,
            "browser",
        )?;
        let matrix_modes = if self.dual_matrix {
            DualMatrixMode::ALL.to_vec()
        } else {
            vec![match self.adblock.unwrap_or(Adblock::Off) {
                Adblock::Off => DualMatrixMode::AdblockOff,
                Adblock::On => DualMatrixMode::AdblockOn,
            }]
        };
        Ok(BenchmarkRunConfig {
            mode: if self.mode == CliMode::Replay {
                BenchmarkMode::Replay
            } else {
                BenchmarkMode::Mock
            },
            workloads,
            browsers,
            matrix_modes,
            runs: self.runs,
            seed: self.seed,
            warmup_ms: self.warmup_ms,
            samples_per_run: self.samples_per_run,
            sample_interval_ms: self.sample_interval_ms,
            replay_driver: self.replay_driver.clone(),
            replay_args: self.replay_arg.clone(),
            timeout_secs: self.timeout_secs,
        })
    }
}

fn selection<T: Copy>(
    labels: &[String],
    choices: &[T],
    id: impl Fn(T) -> &'static str,
    kind: &str,
) -> Result<Vec<T>, String> {
    labels
        .iter()
        .map(|label| {
            choices
                .iter()
                .copied()
                .find(|&choice| id(choice) == label)
                .ok_or_else(|| {
                    let valid = choices.iter().copied().map(&id).collect::<Vec<_>>();
                    format!("unknown {kind} {label:?}. Choose from {}", valid.join(", "))
                })
        })
        .collect()
}

fn main() -> ExitCode {
    match execute(&Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("petal-bench: {problem}");
            ExitCode::FAILURE
        }
    }
}

fn execute(cli: &Cli) -> Result<(), String> {
    if cli.mode == CliMode::Probe {
        if cli.md_out.is_some() {
            return Err("probe mode produces JSON only".into());
        }
        let json = probe_json(cli.pid.unwrap_or_else(std::process::id))?;
        return output(cli.json_out.as_deref(), &json);
    }
    if cli.pid.is_some() {
        return Err("--pid requires probe mode".into());
    }
    if cli.json_out.is_some() && cli.json_out == cli.md_out {
        return Err("JSON and Markdown output paths must differ".into());
    }
    let report = petal_bench::run(&cli.benchmark_config()?)?;
    let markdown = report.to_markdown();
    if let Some(path) = cli.json_out.as_deref() {
        let json = report.to_json().map_err(|error| error.to_string())?;
        output(Some(path), &json)?;
    }
    output(cli.md_out.as_deref(), &markdown)
}

fn output(path: Option<&Path>, content: &str) -> Result<(), String> {
    if let Some(path) = path {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
        }
        std::fs::write(path, content)
            .map_err(|error| format!("could not write {}: {error}", path.display()))?;
    } else {
        println!("{content}");
    }
    Ok(())
}

fn probe_json(pid: u32) -> Result<String, String> {
    let tree = petal_metrics::sample_process_tree(pid).map_err(|error| error.to_string())?;
    if !tree.processes.iter().any(|process| process.pid == pid) {
        return Err(format!(
            "memory collector did not return the configured root PID {pid}"
        ));
    }
    let processes = tree
        .processes
        .iter()
        .map(|process| {
            serde_json::json!({
                "pid": process.pid,
                "parent_pid": process.parent_pid,
                "collector": process.collector,
                "pss_bytes": process.pss_bytes,
                "uss_bytes": process.uss_bytes,
                "private_working_set_bytes": process.private_working_set_bytes,
                "private_commit_bytes": process.private_commit_bytes,
                "gpu_shared_bytes": process.gpu_uma.gpu_shared_uma_bytes,
                "working_set_bytes": process.working_set_bytes
            })
        })
        .collect::<Vec<_>>();
    serde_json::to_string_pretty(&serde_json::json!({
        "mode": "probe",
        "platform": std::env::consts::OS,
        "root_pid": tree.root_pid,
        "process_count": tree.process_count,
        "renderer_count": tree.renderer_count,
        "total_pss_bytes": tree.total_pss_bytes,
        "total_uss_bytes": tree.total_uss_bytes,
        "total_private_working_set_bytes": tree.total_private_working_set_bytes,
        "processes": processes
    }))
    .map_err(|error| error.to_string())
}
