# Petal Security Audit Pack

## Chromium CVE watch

`.github/workflows/cve-watch.yml` runs daily at 09:17 UTC and supports manual dispatch. The workflow uses a read-only token. It writes a job summary and annotates platforms with a newer Stable release than Petal's pin in `chromium/PREBUILT_MANIFEST.json`.

The monitor requests `channel=Stable&num=5` for Windows, macOS, and Linux. It compares four-component numeric version tuples and selects the maximum of each response. Chrome announces parallel desktop revisions during staged publications. A live Windows sample placed `159.0.8154.13` after `158.0.8127.38`. The offline fixture models an older first row, a higher second row, and the highest revision in the fifth row. The endpoint does not publish rollout percentages. [ChromiumDash Stable Windows history](https://chromiumdash.appspot.com/fetch_releases?channel=Stable&platform=Windows&num=100) · [Chrome Stable rollout announcement](https://chromereleases.googleblog.com/2026/11/stable-channel-update-for-desktop_01734282054.html)

Recent desktop Stable Chrome Releases posts supply public CVE IDs. The report includes announcements in the compared version range and expands abbreviated revisions such as `.100/.105`. Review each candidate against Petal's compiled Chromium surface and upstream fixes. The sampled feed may lag release publication or omit older advisories. A malformed or unavailable feed fails the job so an incomplete check remains visible.

Run the offline example with the synthetic feed or poll the public sources directly.

```shell
python scripts/ci/check_upstream_cve.py --dry-run --fixture scripts/tests/fixtures/cve_feed_sample.json
python scripts/ci/check_upstream_cve.py
```

## Parser fuzzing and Windows corpus replay

`.github/workflows/fuzz.yml` runs Mondays at 02:31 UTC with Linux nightly Rust and cargo-fuzz. Each target runs independently for up to 90 seconds against a writable copy of the checked-in synthetic corpus. The fuzz crate has its own manifest and lockfile. Stable workspace tests compile the shared parser entry points directly, so Windows replay needs neither libFuzzer nor a network connection. [cargo-fuzz setup](https://rust-fuzz.github.io/book/cargo-fuzz/setup.html)

| Target | Production parser | Offline smoke coverage |
| --- | --- | --- |
| `mv3_manifest` | Extension compatibility inspection | Valid activeTab and duplicate JSON keys |
| `url_canonicalization` | Local anti-phishing URL expressions | HTTPS normalization and rejection of a file URL |
| `prefix_database` | Local prefix database reader | Known prefix match after decoding a Rice delta and truncated binary header |
| `update_delta` | Signed updater's in-memory delta parser | Copy and insert operations and declared output length enforcement |

```shell
cargo test -p petal-core --test phase5_fuzz_corpus_smoke -- --nocapture
cargo +nightly fuzz run mv3_manifest -- -max_total_time=90 -timeout=5 -max_len=8192 -rss_limit_mb=1024
```

## Acceptance gates

```shell
cargo test -p petal-core --test phase5_bloat_and_auth_audit -- --nocapture
cargo test -p petal-core --test phase5_fuzz_corpus_smoke -- --nocapture
python scripts/ci/check_upstream_cve.py --dry-run --fixture scripts/tests/fixtures/cve_feed_sample.json
python .agents/skills/audit-zero-bloat/scripts/check_zero_bloat.py
python .agents/skills/audit-ffi-safety/scripts/check_ffi_bridge.py
python .agents/skills/verify-chromium-patch-hygiene/scripts/check_patch_surface.py
```

The Rust authorization audit covers all ten Section 5C exclusions, unsupported extension identity and OAuth2 requests, activeTab grant scoping, and rejection of unauthorized or altered updates. The FFI audit enforces core dependency and unsafe-code isolation. Native memory calls live in `petal-ffi`, and the engine composition installs a small capability table without starting any sensors. Linux and macOS native page-range calls require an explicit ownership guarantee at the FFI boundary. The native and CI patch checks share the build orchestrator's Chromium dependency allowlist.

Standalone hosts that bypass the engine adapter can call `petal_ffi::install_native_memory_backend()` before requesting Windows or macOS memory services. The pure pressure and page reclamation policies remain in `petal-core`.

## Prompt 5.2 handoff

- Use the run summary to triage patch lag. Confirm candidate CVE applicability before treating an announcement as a finding against Petal. Update the Chromium pin and publish a verified artifact through the existing build pipeline when a rebase is ready.
- Use the stable smoke test to add regression coverage for minimized parser inputs. Keep seeds synthetic and add a test assertion for the intended observable behavior.
- Scheduled Actions run from the repository's default branch after the workflow definitions land there. The fixture and stable corpus gates can run before the first scheduled job. [GitHub Actions scheduling](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#schedule)
