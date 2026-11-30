# Petal Browser 1.0 release readiness

**Status: blocked for public release.** This candidate targets the interactive Windows 11 x64 browser and was engineered on the Dell 15 DC15250 with 8 GB and Intel UHD Graphics, Windows build 26300, and WebView2 Evergreen 158.0.4370.45. Windows with 4 GB and Linux/macOS distribution are outside this release. No tag or release has been published.

## Evidence

- The unsigned Windows release built with Cargo's locked dependency graph. Its size is 2,884,096 bytes. SHA-256 is a2587b9243b7def33d270588a1f794e727c91d9c055a7571213fb954b420dbb4.
- Rust formatting, workspace check, strict Clippy, and workspace tests passed. The test suite reported 320 passes and two ignored Evergreen tests. Running both explicitly passed, including protection against background suspension and discard for an observed WebRTC peer connection.
- Python reported 32 passes. Workflow validation, FFI, memory invariants, zero-bloat and Chromium patch audits passed. Installer and signed-delta self-tests passed.
- WiX built an unsigned engineering MSI. Windows Installer administrative extraction passed and the extracted executable matched the release SHA-256 and reported version 1.0.0. The test Ed25519 inventory verified independently.
- The Win32 replay completed 40 trials with five samples per trial and 15 seconds of warm-up. The RAM script returned PASS against the constitutional baseline. Highest treatment medians were 2.81, 96.22, 74.41, and 113.27 MiB for idle, one, ten, and thirty tabs using the Windows private-working-set proxy. Idle trials contained one process and zero proxy requests. Host-level idle egress still needs independent verification.
- A 30-tab point sample recorded 233,361,408 bytes of GPU shared usage in one process associated with the browser tree, 466,939,904 bytes of combined process-tree private commit, and 17,165,627,392 bytes of system-wide commit. These are individual observations.
- A matched three-run allocator comparison measured median idle private commit of 3,190,784 bytes with the system allocator and 11,374,592 bytes with the default mimalloc. The comparison isolates about 7.8 MiB of extra private commit to the allocator configuration on this machine.
- HTTPS navigation to the public smoke fixture and its persisted title passed. A simulated missing Evergreen runtime displayed recovery guidance and returned exit code 1.
- The short endurance rehearsal completed one churn cycle and collected native GPU, WAL, and system commit observations. The live matrix probe counted the entire descendant tree but did not classify WebView2 renderer command lines. The driver now checks those roles independently through Windows process metadata. The idle samples had no descendants. The independent role check observed 0, 1, and 6 renderers in the idle, one-tab, and thirty-tab scenarios.

Raw local evidence is under target/release-1.0-validation. The four-hour run began at 18:26 BRT on November 29, 2026, with the unsigned candidate hash above. Its samples, completion event, and diagnostics are written to soak-4h.jsonl, soak-4h.stdout.log, and soak-4h.stderr.log. That run ended early with a timeout while reloading tab 3. It did not pass the endurance gate.

## Windows branding preview

The later branding build embeds the Windows icon and paints the logo on the native Home surface. Its unsigned executable is 2,994,688 bytes, with SHA-256 cab904ec1dd63cb450768a0a4e45a50ba9465b3270106c5eaf6ea5425dbdad3b. The checks verified the executable icon group, both native window icons, the Home rendering, and the MSI product icon metadata. Those results apply to target/branding-validation. The memory matrix above applies to the earlier hash.

## Open gates

- Investigate intermittent first-load and shutdown timeouts observed in separate replay attempts. The passing matrix does not resolve those failures. Complete and analyze the four-hour endurance run. Collect process-correlated idle egress and compare steady-state GPU and commit usage during endurance. Individual point samples are preliminary.
- Finish release coverage for media capture, active downloads, WebRTC and discard protection, plus privacy and installer lifecycle on the release artifact.
- Supply the trusted Authenticode certificate and matching Ed25519 production signing material through the signing environment. Verify and install, upgrade and uninstall the exact signed release MSI before approval.

See the [packaging runbook](RELEASE_PACKAGING.md) and [endurance runbook](windows-endurance-soak.md).
