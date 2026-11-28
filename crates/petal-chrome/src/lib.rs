//! Thin OS-native CPU-rendered browser chrome for Petal Browser.
//!
//! Architectural invariants:
//! - OS-native CPU rendering only: Win32+GDI/`Direct2D`, `AppKit`, Wayland/X11+Cairo or GTK4
//!   (`GSK_RENDERER=cairo`), optional Slint `i-slint-renderer-software` fallback.
//! - Target memory: 2–6 MB USS, 1920x72 top strip (~540 KiB), 0 redundant
//!   GPU/wgpu/Vulkan/`OpenGL`/`WebView` contexts.
//! - Native Home and Bookmarks surfaces render with 0 Blink renderers.

#![deny(unsafe_code)]

#[allow(unsafe_code)]
pub mod pdfium_loader;

pub use pdfium_loader::{LibloadingPdfiumBackend, default_pdfium_library_name};

use petal_core::{
    BookmarkRecord, CHROME_STRIP_BYTES, CHROME_STRIP_HEIGHT_PX, CHROME_STRIP_WIDTH_PX,
    CHROME_UI_USS_MAX_BYTES, CHROME_UI_USS_MIN_BYTES, ChromeSurface, ChromeView, ThreadAffine,
};

/// Permitted OS-native CPU rendering backends for Petal browser chrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromeBackend {
    /// Windows native Win32 + GDI / `Direct2D` software path.
    Win32GdiDirect2D,
    /// macOS native `AppKit` path.
    AppKit,
    /// Linux Wayland/X11 + Cairo path.
    WaylandX11Cairo,
    /// Linux GTK4 forced to CPU Cairo renderer (`GSK_RENDERER=cairo`).
    Gtk4Cairo,
    /// Optional Slint software renderer fallback (`i-slint-renderer-software`).
    SlintSoftwareFallback,
}

impl ChromeBackend {
    /// Returns the preferred native CPU backend for the current compilation target OS.
    pub const fn native_default() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::Win32GdiDirect2D
        }
        #[cfg(target_os = "macos")]
        {
            Self::AppKit
        }
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            Self::WaylandX11Cairo
        }
    }

    /// Returns a stable human-readable identifier for diagnostics and telemetry-free logs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Win32GdiDirect2D => "win32-gdi-d2d",
            Self::AppKit => "appkit",
            Self::WaylandX11Cairo => "wayland-x11-cairo",
            Self::Gtk4Cairo => "gtk4-gsk-cairo",
            Self::SlintSoftwareFallback => "slint-i-slint-renderer-software",
        }
    }
}

/// Geometry and memory contract for the CPU-rendered top chrome strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChromeStripSpec {
    /// Width in pixels (default 1920).
    pub width_px: u32,
    /// Height in pixels (default 72).
    pub height_px: u32,
    /// Minimum chrome USS budget in bytes (2 MiB).
    pub uss_min_bytes: usize,
    /// Maximum chrome USS budget in bytes (6 MiB).
    pub uss_max_bytes: usize,
}

impl Default for ChromeStripSpec {
    fn default() -> Self {
        Self {
            width_px: CHROME_STRIP_WIDTH_PX,
            height_px: CHROME_STRIP_HEIGHT_PX,
            uss_min_bytes: CHROME_UI_USS_MIN_BYTES,
            uss_max_bytes: CHROME_UI_USS_MAX_BYTES,
        }
    }
}

impl ChromeStripSpec {
    /// Backing framebuffer byte size (`width_px * height_px * 4`).
    pub const fn framebuffer_bytes(self) -> usize {
        (self.width_px as usize) * (self.height_px as usize) * 4
    }
}

/// Data model for the native Home & Bookmarks surfaces (0 Blink renderers).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct NativeSurfaceModel {
    /// Bookmarks displayed directly on the native Home/Bookmarks surface.
    pub bookmarks: Vec<BookmarkRecord>,
    /// Current address bar text.
    pub address_bar_text: String,
}

/// Thread-affine headless CPU chrome view for bootstrap, CI, and non-GUI verification.
#[derive(Debug)]
pub struct HeadlessChromeView {
    backend: ChromeBackend,
    spec: ChromeStripSpec,
    strip_pixels: ThreadAffine<Vec<u8>>,
    dirty_surfaces: Vec<ChromeSurface>,
    surface_model: NativeSurfaceModel,
}

impl Default for HeadlessChromeView {
    fn default() -> Self {
        Self::new(ChromeBackend::native_default())
    }
}

impl HeadlessChromeView {
    /// Allocates a thread-affine 1920x72 CPU strip buffer (~540 KiB) with 0 GPU contexts.
    pub fn new(backend: ChromeBackend) -> Self {
        let spec = ChromeStripSpec::default();
        debug_assert_eq!(spec.framebuffer_bytes(), CHROME_STRIP_BYTES);
        Self {
            backend,
            spec,
            strip_pixels: ThreadAffine::new(vec![0u8; spec.framebuffer_bytes()]),
            dirty_surfaces: Vec::new(),
            surface_model: NativeSurfaceModel::default(),
        }
    }

    /// Returns the native surface model rendered without any Blink renderer.
    pub const fn surface_model(&self) -> &NativeSurfaceModel {
        &self.surface_model
    }

    /// Updates bookmarks displayed on the native Home/Bookmarks surface.
    pub fn set_bookmarks(&mut self, bookmarks: Vec<BookmarkRecord>) {
        self.surface_model.bookmarks = bookmarks;
        self.invalidate_surface(ChromeSurface::Bookmarks);
        self.invalidate_surface(ChromeSurface::Home);
    }

    /// Returns the pending invalidated surfaces awaiting a CPU repaint pass.
    pub fn dirty_surfaces(&self) -> &[ChromeSurface] {
        &self.dirty_surfaces
    }
}

impl ChromeView for HeadlessChromeView {
    fn backend_name(&self) -> &'static str {
        self.backend.as_str()
    }

    fn uses_cpu_rendering_only(&self) -> bool {
        true
    }

    fn invalidate_surface(&mut self, surface: ChromeSurface) {
        if !self.dirty_surfaces.contains(&surface) {
            self.dirty_surfaces.push(surface);
        }
    }

    fn strip_framebuffer_bytes(&self) -> usize {
        self.strip_pixels.len().min(self.spec.framebuffer_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_chrome_allocates_540_kib_cpu_strip() {
        let mut view = HeadlessChromeView::default();
        assert!(view.uses_cpu_rendering_only());
        assert_eq!(view.strip_framebuffer_bytes(), 552_960);
        view.invalidate_surface(ChromeSurface::Home);
        assert_eq!(view.dirty_surfaces(), &[ChromeSurface::Home]);
    }
}
