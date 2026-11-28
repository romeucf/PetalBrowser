---
name: verify-chromium-patch-hygiene
description: >-
  Verifies Chromium //content patch discipline: >95% integration in public ContentBrowserClient /
  WebContentsDelegate subclasses, startup flags, and isolated GN files; zero Blink or V8 forks;
  zero //chrome dependencies; PartitionAlloc, V8 pointer compression, and Skia Graphite preserved.
---

# Verify Chromium Patch Hygiene (`/verify-chromium-patch-hygiene`)

Audits `chromium/**` integration files and `.patch`/`.diff` queues so Petal remains rebasing-friendly against upstream Chromium `//content`.

## Invariants Enforced
- **>95%** of Chromium integration lines reside in public `ContentBrowserClient`/`WebContentsDelegate` subclasses, startup flags, and isolated GN files rather than core Chromium patches.
- **0** modifications or patches touching `third_party/blink/` or `v8/` (NEVER fork Blink or V8 internals).
- **0** `#include "chrome/..."` or `//chrome/...` GN dependencies.
- `PartitionAlloc`, V8 pointer compression, and Skia Graphite remain enabled in all GN configs.

## Procedure

1. Run the deterministic patch hygiene auditor:
   ```powershell
   python .agents/skills/verify-chromium-patch-hygiene/scripts/check_patch_hygiene.py
   ```
2. Inspect structured metrics (public surface ratio, patch counts) with `--json`:
   ```powershell
   python .agents/skills/verify-chromium-patch-hygiene/scripts/check_patch_hygiene.py --json
   ```
3. If the public surface ratio drops to `<= 0.95` or any Blink/V8 file is touched, refactor the change onto public `//content` delegate APIs before merging.
