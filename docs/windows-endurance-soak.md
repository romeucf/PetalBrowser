# Four-hour Windows 11 endurance validation

Build the interactive release, native sampler, and fixture compiler. Run on the physical Windows 11 x64 test PC with an interactive desktop, a fresh profile, and no simultaneous benchmark run. Keep power and display settings fixed. The driver owns its temporary profile and fixture proxy.

    cargo build --release --locked -p petal-browser -p petal-bench -p petal-adblock

## Replay matrix

    .\target\release\petal-bench.exe --mode replay --workloads all --dual-matrix --runs 5 --warmup-ms 30000 --samples-per-run 5 --sample-interval-ms 1000 --timeout-secs 120 --replay-driver python --replay-arg scripts/release/replay_windows.py --replay-arg=--browser --replay-arg target/release/petal-browser.exe --replay-arg=--sampler --replay-arg target/release/petal-bench.exe --replay-arg=--compiler --replay-arg target/release/petal-adblock-compile.exe --json-out target/replay-live.json --md-out target/replay-live.md
    python scripts/ci/check_ram_regression.py --current target/replay-live.json --baseline benches/baseline_budgets.json

The replay runs actual Win32 controls, HTTP fixture pages on isolated test origins, and both Shields conditions. The proxy counts requests it sees and rejects unlisted requests. Independently verify host-level idle egress with a process-correlated Windows network trace. Windows private working set is the footprint proxy used for PSS in the report.

## Endurance run

    python scripts/release/replay_windows.py --browser target/release/petal-browser.exe --sampler target/release/petal-bench.exe --compiler target/release/petal-adblock-compile.exe --soak-output target/w-soak.jsonl

The default duration is four hours. Each cycle samples memory, WAL size, system commit, and GPU process counters, then activates, reloads, and churns tabs. The driver emits a final completion event only after shutdown. Use a fresh output file for each run.

Compare equivalent workload phases on the same machine and collector. Investigate sustained growth in private commit, working set, shared GPU memory, or the WAL. Confirm idle and discard transitions and verify that all observed browser descendants exit after close. An absent GPU counter needs independent confirmation before it supports a GPU conclusion. Keep the raw samples, driver log, runtime version, hardware description, and binary hash with the result.
