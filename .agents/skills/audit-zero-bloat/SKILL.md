---
name: audit-zero-bloat
description: >-
  Audits the Petal repository against Section 5C bloat exclusions, zero-GPU chrome constraints,
  and stripped //content purity (blocking wgpu, //chrome, CEF, QtWebEngine, LLM/crypto/telemetry
  crates, and GPU Slint backends). Also invoked automatically on the Stop hook.
---

# Audit Zero Bloat (`/audit-zero-bloat`)

Enforces Petal's Section 5C bloat exclusion list and zero-GPU chrome invariants across Cargo manifests, Rust sources, and Chromium C++/GN integration files.

## Violations Detected
- Forbidden GPU/WebView/browser-wrapper Cargo crates (`wgpu`, `vulkano`, `ash`, `glow`, `glutin`, `eframe`, `egui_wgpu`, `iced_wgpu`, `tauri`, `wry`, `webview2`, `cef`, `cef-sys`, `qtwebengine`, `webkit2gtk`).
- WebView2 COM bindings are permitted only in `crates/petal-engine-webview2`; only the executable may depend on that adapter.
- Forbidden Section 5C crates (LLMs/AI sidebars, crypto/Web3, telemetry/analytics SDKs).
- GPU Slint features (`renderer-femtovg`, `renderer-skia`, `renderer-wgpu`) in `petal-chrome`.
- Forbidden `#include "chrome/..."`, `//chrome/...` GN dependencies, CEF, or `QtWebEngine` includes.
- Re-enabled Privacy Sandbox, Field Trials, or speculative prerendering flags.

## Procedure

1. Run the deterministic zero-bloat auditor:
   ```powershell
   python .agents/skills/audit-zero-bloat/scripts/check_zero_bloat.py
   ```
2. For machine-readable output, pass `--json`:
   ```powershell
   python .agents/skills/audit-zero-bloat/scripts/check_zero_bloat.py --json
   ```
3. Every violation MUST be removed before ending the turn (enforced by `.agents/hooks/petal_guard.py stop`).
