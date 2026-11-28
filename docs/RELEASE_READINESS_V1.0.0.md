# Petal v1.0.0 Release Readiness Report

**Status** — Local Windows 11 sign-off passed for the bootstrap candidate. Production browser integration, platform signing, native install and uninstall testing, and the tagged GitHub Actions run remain pending.

## Release executable

| Field | Verified value |
| --- | --- |
| Target | Windows x64 |
| Build | `cargo build --release -p petal-browser` |
| Executable | `target/release/petal-browser.exe` |
| Version | `1.0.0` |
| Exact size | **1,995,776 bytes** |
| SHA-256 | `ec03bb093a5544aa31323c51080fd28985ff73328b46cd51c8f1421313af9e5e` |

The executable completed its bootstrap session with zero renderers and a zero-byte filter mapping. The local result covers the current command-line bootstrap entry point. Idle optional-feature USS for a fully integrated browser remains unmeasured.

## Required verification

All nine commands ran on Windows 11 against the local worktree.

| # | Command | Exit | Verified result |
| --- | --- | ---: | --- |
| 1 | `cargo fmt --all -- --check` | 0 | Workspace formatted |
| 2 | `cargo clippy --workspace --all-targets -- -D warnings` | 0 | Clippy passed |
| 3 | `cargo test --workspace` | 0 | 293 tests passed |
| 4 | `cargo build --release -p petal-browser` | 0 | Optimized v1.0.0 executable built |
| 5 | `python scripts/release/build_signed_delta.py --self-test` | 0 | Deterministic PTDP round trip, Ed25519 and SHA-256 verified, tampering rejected |
| 6 | `python .agents/skills/audit-memory-budget/scripts/check_memory_invariants.py` | 0 | Memory budgets, SQLite PRAGMA, bounded write batching and FTS invariants passed |
| 7 | `python .agents/skills/audit-ffi-safety/scripts/check_ffi_bridge.py` | 0 | Single bridge and allocator and thread boundaries verified |
| 8 | `python .agents/skills/audit-zero-bloat/scripts/check_zero_bloat.py` | 0 | Zero forbidden dependencies and Section 5C violations |
| 9 | `python .agents/skills/verify-chromium-patch-hygiene/scripts/check_patch_surface.py` | 0 | 100% public surface, zero core patch lines and zero `//chrome` dependencies |

## Installer and integrity evidence

- All three installer layouts passed the offline staging self-test on Windows 11. The closed file lists excluded startup agents, telemetry daemons, translation utilities and Bergamot models.
- The real Windows executable passed the package dry run, persistent stage and independent stage verification. Delta dry run, stage and verification reconstructed the same 1,995,776 bytes from a synthetic base and matched the executable SHA-256.
- WiX 5.0.2 built a 925,696-byte MSI. A read-only Windows Installer database query confirmed exactly three installed files and no service, registry, shortcut or custom-action tables. The installer and detached inventory were verified with a disposable local Ed25519 key.
- Linux DEB and macOS PKG staging passed with synthetic headers. Native builds and installation tests on those operating systems remain pending. Workflow validation and Bash syntax checks passed locally.

## Tag the bootstrap draft

Commit the verified source and configure the production release key as described in the packaging guide. The push starts the Windows sign-off, the native installer jobs and detached-signature verification before opening a GitHub draft. [Packaging guide](RELEASE_PACKAGING.md)

```powershell
git tag -a v1.0.0 -m "Petal Browser Bootstrap v1.0.0"
git push origin refs/tags/v1.0.0
```

Public browser release review still needs the live Chromium bundle, full browser startup validation, production-key verification, and applicable platform signing and notarization.
