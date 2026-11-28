---
trigger: glob
globs: "crates/petal-chrome/**"
description: "OS-native CPU-rendered browser chrome budgets, 1920x72 strip, and zero-GPU/zero-Blink surface constraints."
---

# Thin OS-Native Chrome UI Rules (`crates/petal-chrome/**`)

These rules activate automatically when touching browser chrome code under `crates/petal-chrome/**`.

## 1. CPU-Rendered OS-Native Backends Only
- **Windows**: Win32 + GDI / Direct2D (CPU/software path).
- **macOS**: AppKit.
- **Linux**: Wayland/X11 + Cairo, or GTK4 forced to `GSK_RENDERER=cairo`.
- **Optional fallback**: Slint with `i-slint-renderer-software` ONLY (never `renderer-femtovg`, `renderer-skia`, or `renderer-wgpu`).

## 2. Hard Chrome Resource Budgets
- Chrome UI memory: **2–6 MB USS**.
- Top chrome strip framebuffer: **1920x72** (~**540 KiB** RGBA/BGRA backing store), owned inside `ThreadAffine<T>`.
- **0 redundant GPU / wgpu / Vulkan / OpenGL / WebView contexts** owned by browser chrome.
- Native Home and Bookmarks surfaces MUST render directly in `petal-chrome` with **0 Blink renderers** and **0 network requests**.
