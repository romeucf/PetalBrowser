---
trigger: glob
globs: "chromium/**"
description: "Chromium //content C++ and GN build integration constraints, patch hygiene, and PartitionAlloc preservation."
---

# Chromium C++ & GN Integration Rules (`chromium/**`)

These rules activate automatically whenever editing C++, header, patch, or GN build files under `chromium/**`.

## 1. Stripped `//content` Boundary Only
- Target stripped Chromium `//content` API ONLY (Blink + V8 pointer compression + Skia Graphite).
- **NEVER** add `#include "chrome/..."`, `#include <chrome/...>`, or GN dependencies on `//chrome/...`.
- **NEVER** introduce CEF (`include/cef_*`), QtWebEngine (`QWebEngine*`), or WebView2/Electron layers.

## 2. >95% Public Surface Patch Discipline
- **>95%** of all Chromium integration code MUST reside in:
  - Public `content::ContentBrowserClient` subclasses
  - Public `content::WebContentsDelegate` subclasses
  - Explicit startup flags
  - Isolated GN build files (`BUILD.gn`, `*.gni`)
- **NEVER fork Blink (`third_party/blink/`) or V8 (`v8/`) internals.** Any patch modifying Blink or V8 source trees is automatically rejected.

## 3. Allocator, Caching & Filtering Hooks
- **Preserve `PartitionAlloc` untouched** in all `//content` processes (browser C++, renderer, GPU, utility). Never set `use_partition_alloc = false` or `use_partition_alloc_as_malloc = false`, and never route Chromium allocations through Rust's global allocator.
- Keep V8 pointer compression enabled (`v8_enable_pointer_compression = true`) and Skia Graphite enabled (`skia_use_graphite = true` / `--enable-skia-graphite`).
- Configure Chromium disk HTTP Simple Cache with an **8–16 MB** `MemoryCache` cap (default 8 MB, hard ceiling 16 MB).
- Hook `adblock-rust` 0.13.x network filtering exclusively at `ContentBrowserClient::CreateURLLoaderThrottles` via the single `petal::ffi` bridge.

## 4. Section 5C Compile-Time Exclusions
- Never enable Privacy Sandbox (Topics, FLEDGE/Protected Audience, Attribution Reporting), Field Trials / Finch / UMA telemetry, background sync, speculative preloading/prerendering, Startup Boost, or WebUI Settings / Print Preview targets.
