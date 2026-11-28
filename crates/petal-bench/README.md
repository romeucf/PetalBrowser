# Petal dual-matrix memory benchmark

`petal-bench` runs the four memory workloads defined by Petal's constitutional budgets. It supports repeatable synthetic measurements for pipeline tests, a live replay-driver protocol, and a one-shot native process-tree probe.

## Commands

```shell
cargo run -p petal-bench -- --help
cargo run -p petal-bench -- --mode mock --workloads all --dual-matrix --runs 5 --json-out target/bench_mock.json --md-out target/bench_mock.md
python scripts/ci/check_ram_regression.py --current target/bench_mock.json --baseline benches/baseline_budgets.json
cargo run -p petal-bench -- --mode probe --json-out target/bench_probe.json
cargo run -p petal-bench -- --mode replay --replay-driver path-to-driver --workloads all --dual-matrix --runs 5 --json-out target/bench_live.json --md-out target/bench_live.md
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--mode mock\|replay\|probe` | `mock` | Choose synthetic trials, live replay, or native process-tree inspection |
| `--workloads` | `all` | Use all workloads or a comma-separated list |
| `--browsers` | `petal` | Choose comma-separated browser IDs from `petal`, `chrome`, `edge`, `firefox`, `brave`, and `safari` |
| `--dual-matrix` | Off | Run both blocking conditions |
| `--adblock off\|on` | `off` | Run a single condition. This is mutually exclusive with `--dual-matrix` |
| `--runs` | `5` | Independent repetitions per cell, from 1 to 100 |
| `--seed` | `2026` | Decimal seed for ordering and mock samples |
| `--warmup-ms` | `30000` | Replay settling time after readiness, up to 600000 ms |
| `--samples-per-run` | `5` | Snapshots within each trial, from 1 to 120 |
| `--sample-interval-ms` | `1000` | Time between snapshots, up to 600000 ms. Multiple samples require a positive interval |
| `--timeout-secs` | `60` | Maximum replay message wait, from 1 to 600 seconds |
| `--replay-driver` | Required for replay | Path to the protocol driver executable |
| `--replay-arg` | None | A literal driver argument. Repeat for multiple arguments |
| `--pid` | Current PID | Root PID for probe mode |
| `--json-out` | None | Write full machine-readable output to a file. Probe writes JSON to stdout by default |
| `--md-out` | Standard output | Write the benchmark Markdown report to a file |

Mock trials use the configured sample count and virtual timing. They run without sleeping, launching browsers, or sending network traffic.

## Workloads and ordering

| Workload ID | Replay |
| --- | --- |
| `idle-startup` | Open local Home and disable network requests |
| `one-active-tab` | Open and scroll one foreground web tab |
| `ten-mixed-tabs` | Open ten web tabs across up to eight synthetic origins, briefly activate two background tabs, and return to the first |
| `thirty-mixed-tabs` | Repeat the mixed-tab scenario with thirty tabs |

Both treatments receive the same workload actions and response data. The four web fixtures exercise article, dashboard, catalog, and discussion DOM profiles. Live trials should start from fresh browser processes and profiles. Keep browser versions, OS, viewport, display configuration, blocking rules, cache policy, and warm-up timing fixed across the two treatments. Each repetition contains one trial per selected browser, workload, and treatment. The seed reproduces the shuffled execution order within each repetition.

## Live replay driver

The benchmark launches the supplied executable once per trial and samples the browser tree rooted at the PID reported by that driver. A driver controls the browser, creates and removes the trial profile, serves only the fixture responses, and applies the selected blocking condition. In web workloads, treat `adblock_probe_host` as the ad fixture domain and use the browser's actual blocker for the enabled condition. Disable outbound traffic at idle. Send all diagnostics to stderr and use stdout exclusively for protocol replies.

The version 1 wire format is UTF-8 JSON Lines over stdin and stdout. Every message carries `"protocol":1`.

| Request | Required reply |
| --- | --- |
| `{"command":"prepare","case":{...},"workload":{...}}` | `{"event":"ready","pid":1234,"matrix":"adblock-off"}` after the requested state is ready |
| `{"command":"observe","sample":1}` | `{"event":"observation","renderer_count":0,"network_requests":0,"chrome_ui_uss_bytes":null}` |
| `{"command":"shutdown"}` | `{"event":"done"}` after the browser exits, followed by driver exit |

The case contains `browser`, `workload`, `matrix`, and the one-based `run`. The workload has an `id`, `label`, `network`, `adblock_probe_host`, exact `responses`, and ordered `actions`. The network policy is `disabled` or `replay-only`. Each response has `url`, `content_type`, and `body`. Actions are `open-native-home`, `open-tab` with `tab_id`, `url`, and `foreground`, `await-load` and `activate-tab` with `tab_id`, and `scroll-tab` with `tab_id` and `y_px`.

`renderer_count` describes the browser processes at the observation. `network_requests` counts outbound requests from launch through the observation and is required at idle. A driver can report unavailable UI USS as `null`. A protocol error can be reported as `{"event":"error","message":"..."}`. The benchmark accepts request frames up to 1 MiB and response frames up to 64 KiB. Drivers should contain browser descendants and own their cleanup even when interrupted.

Live whole-tree collection uses `petal-metrics` on Windows and Linux. Windows reports the `PrivateWorkingSetSize` physical footprint proxy in the PSS slot. Linux uses `smaps_rollup` PSS. Compare historical runs on the same platform and with the same collector semantics. The macOS collector currently supports only the host process after native-service registration, so whole-browser-tree replay remains pending there. Browser IDs select adapters in the supplied driver. Installation and control integrations for stock browsers are supplied by that driver.

The checkout includes a replay transport fixture that starts and measures a local Python subprocess. Use it to check the protocol and native sampler without a browser installation.

```shell
cargo run -p petal-bench -- --mode replay --workloads idle-startup --runs 1 --samples-per-run 2 --warmup-ms 0 --sample-interval-ms 10 --timeout-secs 5 --replay-driver python --replay-arg crates/petal-bench/tests/replay_driver_fixture.py --json-out target/bench_replay_fixture.json
```

## Interpreting the report

The run is the independent unit. The report collapses repeated snapshots within a trial to a median, then reports the mean, median, P95, range, sample standard deviation, and two-sided 95% Student-t interval for the mean. P95 uses linear interpolation. Confidence intervals assume approximately normal trial medians or paired differences. One trial can show a measurement but cannot estimate variability. The dual-matrix difference pairs the two conditions by run index and reports enabled minus disabled. The JSON preserves trial order and raw samples in bytes. The summary and gate use MiB. [Student-t critical values](https://www.itl.nist.gov/div898/handbook/eda/section3/eda3672.htm) · [R type 7 quantile interpolation](https://stat.ethz.ch/R-manual/R-devel/library/stats/html/quantile.html)

The Python gate evaluates both Petal conditions independently against the 5% constitutional ceiling and the supplied baseline. It also checks hard idle USS, renderer and outbound request limits. The checked-in baseline is the constitutional budget, suitable for mock validation. Use comparable same-platform live artifacts for historical regressions. Mock reports are pipeline fixtures.

## Generated mock example

This Windows 11 run used seed `2026` with five trials per cell and five snapshots per trial.

| Browser | Workload | Adblock off PSS median (MiB) | Adblock on PSS median (MiB) | Paired mean change (MiB) | 95% CI (MiB) |
| --- | --- | ---: | ---: | ---: | ---: |
| petal | Idle startup | 111.13 | 113.12 | +1.99 | [+1.96, +2.03] |
| petal | 1 active tab | 182.04 | 178.99 | -3.01 | [-3.08, -2.94] |
| petal | 10 mixed tabs | 404.78 | 396.75 | -8.02 | [-8.05, -7.98] |
| petal | 30 mixed tabs | 420.09 | 408.11 | -12.00 | [-12.04, -11.96] |

## Prompt 5.3 handoff

Preserve the JSON alongside the Markdown and pin browser builds, replay adapter versions, and measurement settings for each live baseline. Run the gate separately for each supported collector. Add stock-browser driver installations and real replay captures before drawing comparative performance conclusions. The local validation exercises mock scheduling and statistics, the threshold gate, and native Windows collection.
