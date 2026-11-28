//! Lazy, reference-counted `PDFium` dynamic loader contract.
//!
//! Ensures `libpdfium` stays unloaded (`0.0 MB` resident) at startup and drops back to
//! `0.0 MB` as soon as all PDF tabs close via [`PdfiumDynamicLoader::unload_if_idle`],
//! while forcing [`FPDF_RENDER_LIMITEDIMAGECACHE`] (`0x200`) on every page render.

use std::collections::BTreeSet;
use std::fmt;

use crate::engine::TabId;

/// `PDFium` render flag (`0x200`) disabling unbounded per-page decoded image caching.
pub const FPDF_RENDER_LIMITEDIMAGECACHE: u32 = 0x200;

/// Conservative resident memory estimate (~18 MiB) when `libpdfium` is actively loaded.
pub const PDFIUM_DEFAULT_RESIDENT_ESTIMATE_BYTES: u64 = 18 * 1024 * 1024;

/// C ABI symbols dynamically bound when `libpdfium` is loaded via `libloading`.
pub const PDFIUM_REQUIRED_SYMBOLS: &[&str] = &[
    "FPDF_InitLibrary",
    "FPDF_DestroyLibrary",
    "FPDF_LoadMemDocument",
    "FPDF_CloseDocument",
    "FPDF_GetPageCount",
    "FPDF_LoadPage",
    "FPDF_ClosePage",
    "FPDF_GetPageWidthF",
    "FPDF_GetPageHeightF",
    "FPDFBitmap_Create",
    "FPDFBitmap_Destroy",
    "FPDF_RenderPageBitmap",
];

/// Errors produced by [`PdfiumDynamicLoader`] and [`PdfiumBackend`] implementations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfiumError {
    /// `libpdfium` shared library file was not found or failed OS `dlopen`/`LoadLibrary`.
    LibraryNotFound(String),
    /// A required `FPDF_*` symbol was missing from the loaded `libpdfium` library.
    MissingSymbol(String),
    /// Input PDF bytes were invalid or failed `FPDF_LoadMemDocument`.
    InvalidDocument(String),
    /// Requested page index or bitmap dimensions were invalid.
    RenderFailed(String),
}

impl fmt::Display for PdfiumError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LibraryNotFound(msg) => write!(f, "libpdfium not found: {msg}"),
            Self::MissingSymbol(sym) => write!(f, "missing PDFium symbol `{sym}`"),
            Self::InvalidDocument(msg) => write!(f, "invalid PDF document: {msg}"),
            Self::RenderFailed(msg) => write!(f, "PDFium render failed: {msg}"),
        }
    }
}

impl std::error::Error for PdfiumError {}

/// Rendered RGBA/BGRA page output produced by [`PdfiumDynamicLoader::render_page`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedPdfPage {
    /// Zero-based page index rendered.
    pub page_index: u32,
    /// Rendered bitmap width in pixels.
    pub width_px: u32,
    /// Rendered bitmap height in pixels.
    pub height_px: u32,
    /// Effective `PDFium` render flags passed to `FPDF_RenderPageBitmap` (always includes `0x200`).
    pub render_flags: u32,
    /// Pixel buffer (`width_px * height_px * 4`).
    pub rgba_pixels: Vec<u8>,
}

/// Pluggable backend trait implemented by `petal_chrome::LibloadingPdfiumBackend` (production)
/// and [`SimulatedPdfiumBackend`] (offline tests without `pdfium.dll`/`libpdfium.so`).
pub trait PdfiumBackend {
    /// Loads `libpdfium`, resolves required symbols, and calls `FPDF_InitLibrary`.
    fn load(&mut self) -> Result<(), PdfiumError>;

    /// Calls `FPDF_DestroyLibrary` and unloads `libpdfium`, dropping footprint to `0` bytes.
    fn unload(&mut self);

    /// Returns `true` while `libpdfium` is loaded in process address space.
    fn is_loaded(&self) -> bool;

    /// Returns estimated or measured resident bytes attributable to `libpdfium` (`0` when unloaded).
    fn resident_bytes(&self) -> u64;

    /// Renders `page_index` from `pdf_bytes` using `flags` (which always includes `0x200`).
    fn render_page(
        &mut self,
        pdf_bytes: &[u8],
        page_index: u32,
        width_px: u32,
        height_px: u32,
        flags: u32,
    ) -> Result<RenderedPdfPage, PdfiumError>;
}

/// Deterministic zero-dependency [`PdfiumBackend`] for offline unit and integration tests.
#[derive(Debug, Default)]
pub struct SimulatedPdfiumBackend {
    loaded: bool,
    load_count: u64,
    unload_count: u64,
    last_render_flags: Option<u32>,
}

impl SimulatedPdfiumBackend {
    /// Creates an unloaded simulated backend (`0` bytes resident).
    pub const fn new() -> Self {
        Self {
            loaded: false,
            load_count: 0,
            unload_count: 0,
            last_render_flags: None,
        }
    }

    /// Returns the number of times `load()` transitioned from unloaded to loaded.
    pub const fn load_count(&self) -> u64 {
        self.load_count
    }

    /// Returns the number of times `unload()` released the library.
    pub const fn unload_count(&self) -> u64 {
        self.unload_count
    }

    /// Returns the most recent render flags observed by `render_page`.
    pub const fn last_render_flags(&self) -> Option<u32> {
        self.last_render_flags
    }
}

impl PdfiumBackend for SimulatedPdfiumBackend {
    fn load(&mut self) -> Result<(), PdfiumError> {
        if !self.loaded {
            self.loaded = true;
            self.load_count += 1;
        }
        Ok(())
    }

    fn unload(&mut self) {
        if self.loaded {
            self.loaded = false;
            self.unload_count += 1;
        }
    }

    fn is_loaded(&self) -> bool {
        self.loaded
    }

    fn resident_bytes(&self) -> u64 {
        if self.loaded {
            PDFIUM_DEFAULT_RESIDENT_ESTIMATE_BYTES
        } else {
            0
        }
    }

    fn render_page(
        &mut self,
        pdf_bytes: &[u8],
        page_index: u32,
        width_px: u32,
        height_px: u32,
        flags: u32,
    ) -> Result<RenderedPdfPage, PdfiumError> {
        if !self.loaded {
            return Err(PdfiumError::LibraryNotFound(
                "simulated libpdfium is not loaded".to_owned(),
            ));
        }
        if !pdf_bytes.starts_with(b"%PDF-") {
            return Err(PdfiumError::InvalidDocument(
                "missing %PDF- header".to_owned(),
            ));
        }
        if width_px == 0 || height_px == 0 {
            return Err(PdfiumError::RenderFailed(
                "bitmap dimensions must be positive".to_owned(),
            ));
        }
        self.last_render_flags = Some(flags);
        let pixel_len = usize::try_from(width_px)
            .unwrap_or(0)
            .saturating_mul(usize::try_from(height_px).unwrap_or(0))
            .saturating_mul(4)
            .min(4 * 1024 * 1024);
        Ok(RenderedPdfPage {
            page_index,
            width_px,
            height_px,
            render_flags: flags,
            rgba_pixels: vec![0xff_u8; pixel_len],
        })
    }
}

/// Reference-counted `PDFium` loader guaranteeing `0.0 MB` footprint when zero PDF tabs are open.
#[derive(Debug)]
pub struct PdfiumDynamicLoader<B: PdfiumBackend = SimulatedPdfiumBackend> {
    backend: B,
    active_tabs: BTreeSet<TabId>,
}

impl Default for PdfiumDynamicLoader<SimulatedPdfiumBackend> {
    fn default() -> Self {
        Self::new(SimulatedPdfiumBackend::new())
    }
}

impl<B: PdfiumBackend> PdfiumDynamicLoader<B> {
    /// Wraps `backend` in an unloaded (`0` active tabs) [`PdfiumDynamicLoader`].
    pub const fn new(backend: B) -> Self {
        Self {
            backend,
            active_tabs: BTreeSet::new(),
        }
    }

    /// Registers `tab_id` as an active PDF viewer and dynamically loads `libpdfium` on first ref.
    pub fn acquire_for_tab(&mut self, tab_id: TabId) -> Result<(), PdfiumError> {
        let was_empty = self.active_tabs.is_empty();
        if was_empty && !self.backend.is_loaded() {
            self.backend.load()?;
        }
        self.active_tabs.insert(tab_id);
        Ok(())
    }

    /// Renders a PDF page for an acquired `tab_id`, unconditionally enforcing
    /// [`FPDF_RENDER_LIMITEDIMAGECACHE`] (`0x200`).
    pub fn render_page(
        &mut self,
        tab_id: TabId,
        pdf_bytes: &[u8],
        page_index: u32,
        width_px: u32,
        height_px: u32,
        extra_flags: u32,
    ) -> Result<RenderedPdfPage, PdfiumError> {
        if !self.active_tabs.contains(&tab_id) {
            return Err(PdfiumError::RenderFailed(format!(
                "tab {} has not acquired PDFium",
                tab_id.get()
            )));
        }
        let effective_flags = extra_flags | FPDF_RENDER_LIMITEDIMAGECACHE;
        self.backend
            .render_page(pdf_bytes, page_index, width_px, height_px, effective_flags)
    }

    /// Releases `tab_id`'s `PDFium` reference (returning `true` if it was held).
    ///
    /// Call [`Self::unload_if_idle`] afterwards to drop `libpdfium` when refcount reaches `0`.
    pub fn release_for_tab(&mut self, tab_id: TabId) -> bool {
        self.active_tabs.remove(&tab_id)
    }

    /// Unloads `libpdfium` when active PDF tab count is `0`, returning `true` if unloaded.
    pub fn unload_if_idle(&mut self) -> bool {
        if self.active_tabs.is_empty() && self.backend.is_loaded() {
            self.backend.unload();
            return true;
        }
        false
    }

    /// Returns the number of tabs currently holding a `PDFium` reference.
    pub fn active_tab_count(&self) -> usize {
        self.active_tabs.len()
    }

    /// Returns `true` when `libpdfium` is currently loaded.
    pub fn is_loaded(&self) -> bool {
        self.backend.is_loaded()
    }

    /// Returns estimated or measured `libpdfium` resident bytes (`0` when unloaded).
    pub fn resident_bytes(&self) -> u64 {
        self.backend.resident_bytes()
    }

    /// Borrows the underlying [`PdfiumBackend`].
    pub const fn backend(&self) -> &B {
        &self.backend
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulated_loader_enforces_limited_image_cache_and_unloads_when_idle() {
        let mut loader = PdfiumDynamicLoader::default();
        assert!(!loader.is_loaded());
        assert_eq!(loader.resident_bytes(), 0);

        let t1 = TabId::new(1);
        let t2 = TabId::new(2);
        loader.acquire_for_tab(t1).expect("acquire t1");
        loader.acquire_for_tab(t2).expect("acquire t2");
        assert!(loader.is_loaded());
        assert!(loader.resident_bytes() > 0);

        let page = loader
            .render_page(t1, b"%PDF-1.4\n%%EOF\n", 0, 16, 16, 0)
            .expect("render page");
        assert_ne!(page.render_flags & FPDF_RENDER_LIMITEDIMAGECACHE, 0);
        assert_eq!(FPDF_RENDER_LIMITEDIMAGECACHE, 0x200);

        assert!(loader.release_for_tab(t1));
        assert!(!loader.unload_if_idle());
        assert!(loader.is_loaded());

        assert!(loader.release_for_tab(t2));
        assert!(loader.unload_if_idle());
        assert!(!loader.is_loaded());
        assert_eq!(loader.resident_bytes(), 0);
    }
}
