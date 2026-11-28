//! Dynamic `libloading`-based `PDFium` loader implementing [`petal_core::PdfiumBackend`].
//!
//! Resolves `FPDF_*` symbols lazily on first PDF tab acquisition, always ORs
//! [`FPDF_RENDER_LIMITEDIMAGECACHE`] (`0x200`) into `FPDF_RenderPageBitmap`, and drops
//! the `libloading::Library` handle on [`LibloadingPdfiumBackend::unload`] so `libpdfium`
//! returns to `0.0 MB` resident memory once all PDF tabs close.

use std::ffi::{c_int, c_void};
use std::path::{Path, PathBuf};

use libloading::Library;
use petal_core::{
    FPDF_RENDER_LIMITEDIMAGECACHE, PDFIUM_DEFAULT_RESIDENT_ESTIMATE_BYTES, PdfiumBackend,
    PdfiumError, RenderedPdfPage,
};

type FpdfInitLibraryFn = unsafe extern "C" fn();
type FpdfDestroyLibraryFn = unsafe extern "C" fn();
type FpdfLoadMemDocumentFn =
    unsafe extern "C" fn(data_buf: *const c_void, size: c_int, password: *const i8) -> *mut c_void;
type FpdfCloseDocumentFn = unsafe extern "C" fn(document: *mut c_void);
type FpdfGetPageCountFn = unsafe extern "C" fn(document: *mut c_void) -> c_int;
type FpdfLoadPageFn = unsafe extern "C" fn(document: *mut c_void, page_index: c_int) -> *mut c_void;
type FpdfClosePageFn = unsafe extern "C" fn(page: *mut c_void);
type FpdfBitmapCreateFn =
    unsafe extern "C" fn(width: c_int, height: c_int, alpha: c_int) -> *mut c_void;
type FpdfBitmapDestroyFn = unsafe extern "C" fn(bitmap: *mut c_void);
type FpdfBitmapFillRectFn = unsafe extern "C" fn(
    bitmap: *mut c_void,
    left: c_int,
    top: c_int,
    width: c_int,
    height: c_int,
    color: u32,
);
type FpdfBitmapGetBufferFn = unsafe extern "C" fn(bitmap: *mut c_void) -> *const c_void;
type FpdfBitmapGetStrideFn = unsafe extern "C" fn(bitmap: *mut c_void) -> c_int;
type FpdfRenderPageBitmapFn = unsafe extern "C" fn(
    bitmap: *mut c_void,
    page: *mut c_void,
    start_x: c_int,
    start_y: c_int,
    size_x: c_int,
    size_y: c_int,
    rotate: c_int,
    flags: c_int,
);

struct BoundPdfiumSymbols {
    init_library: FpdfInitLibraryFn,
    destroy_library: FpdfDestroyLibraryFn,
    load_mem_document: FpdfLoadMemDocumentFn,
    close_document: FpdfCloseDocumentFn,
    get_page_count: FpdfGetPageCountFn,
    load_page: FpdfLoadPageFn,
    close_page: FpdfClosePageFn,
    bitmap_create: FpdfBitmapCreateFn,
    bitmap_destroy: FpdfBitmapDestroyFn,
    bitmap_fill_rect: Option<FpdfBitmapFillRectFn>,
    bitmap_get_buffer: FpdfBitmapGetBufferFn,
    bitmap_get_stride: FpdfBitmapGetStrideFn,
    render_page_bitmap: FpdfRenderPageBitmapFn,
}

impl BoundPdfiumSymbols {
    /// # Safety
    /// Caller guarantees `library` is a valid `libpdfium` dynamic library.
    unsafe fn bind(library: &Library) -> Result<Self, PdfiumError> {
        unsafe {
            Ok(Self {
                init_library: *load_sym(library, b"FPDF_InitLibrary\0")?,
                destroy_library: *load_sym(library, b"FPDF_DestroyLibrary\0")?,
                load_mem_document: *load_sym(library, b"FPDF_LoadMemDocument\0")?,
                close_document: *load_sym(library, b"FPDF_CloseDocument\0")?,
                get_page_count: *load_sym(library, b"FPDF_GetPageCount\0")?,
                load_page: *load_sym(library, b"FPDF_LoadPage\0")?,
                close_page: *load_sym(library, b"FPDF_ClosePage\0")?,
                bitmap_create: *load_sym(library, b"FPDFBitmap_Create\0")?,
                bitmap_destroy: *load_sym(library, b"FPDFBitmap_Destroy\0")?,
                bitmap_fill_rect: library
                    .get::<FpdfBitmapFillRectFn>(b"FPDFBitmap_FillRect\0")
                    .ok()
                    .map(|s| *s),
                bitmap_get_buffer: *load_sym(library, b"FPDFBitmap_GetBuffer\0")?,
                bitmap_get_stride: *load_sym(library, b"FPDFBitmap_GetStride\0")?,
                render_page_bitmap: *load_sym(library, b"FPDF_RenderPageBitmap\0")?,
            })
        }
    }
}

/// # Safety
/// Caller ensures `T` matches the exact C ABI signature of `symbol_nul`.
unsafe fn load_sym<'lib, T>(
    library: &'lib Library,
    symbol_nul: &[u8],
) -> Result<libloading::Symbol<'lib, T>, PdfiumError> {
    let label = String::from_utf8_lossy(&symbol_nul[..symbol_nul.len().saturating_sub(1)]);
    unsafe { library.get::<T>(symbol_nul) }
        .map_err(|err| PdfiumError::MissingSymbol(format!("{label}: {err}")))
}

/// Returns the platform-conventional shared library filename for `PDFium`.
pub const fn default_pdfium_library_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "pdfium.dll"
    }
    #[cfg(target_os = "macos")]
    {
        "libpdfium.dylib"
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        "libpdfium.so"
    }
}

struct LoadedPdfium {
    symbols: BoundPdfiumSymbols,
    // Drop `library` AFTER calling `FPDF_DestroyLibrary`.
    library: Library,
}

impl std::fmt::Debug for LoadedPdfium {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedPdfium").finish_non_exhaustive()
    }
}

/// Production [`PdfiumBackend`] dynamically loading `libpdfium` via `libloading`.
#[derive(Debug)]
pub struct LibloadingPdfiumBackend {
    library_path: PathBuf,
    loaded: Option<LoadedPdfium>,
}

impl Default for LibloadingPdfiumBackend {
    fn default() -> Self {
        Self::new(default_pdfium_library_name())
    }
}

impl LibloadingPdfiumBackend {
    /// Creates a new unloaded backend targeting `library_path` (0 bytes resident until `load`).
    pub fn new(library_path: impl AsRef<Path>) -> Self {
        Self {
            library_path: library_path.as_ref().to_path_buf(),
            loaded: None,
        }
    }

    /// Returns the configured shared library path.
    pub fn library_path(&self) -> &Path {
        &self.library_path
    }
}

impl Drop for LibloadingPdfiumBackend {
    fn drop(&mut self) {
        self.unload();
    }
}

impl PdfiumBackend for LibloadingPdfiumBackend {
    fn load(&mut self) -> Result<(), PdfiumError> {
        if self.loaded.is_some() {
            return Ok(());
        }
        // SAFETY: Loading a configured PDFium shared library and resolving its C ABI symbols.
        let library = unsafe { Library::new(&self.library_path) }.map_err(|err| {
            PdfiumError::LibraryNotFound(format!("{}: {err}", self.library_path.display()))
        })?;
        let symbols = unsafe { BoundPdfiumSymbols::bind(&library) }?;
        unsafe {
            (symbols.init_library)();
        }
        self.loaded = Some(LoadedPdfium { symbols, library });
        Ok(())
    }

    fn unload(&mut self) {
        if let Some(state) = self.loaded.take() {
            // SAFETY: `FPDF_DestroyLibrary` must run before `Library` is unloaded (`dlclose`/`FreeLibrary`).
            unsafe {
                (state.symbols.destroy_library)();
            }
            drop(state.library);
        }
    }

    fn is_loaded(&self) -> bool {
        self.loaded.is_some()
    }

    fn resident_bytes(&self) -> u64 {
        if self.loaded.is_some() {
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
        let Some(state) = self.loaded.as_ref() else {
            return Err(PdfiumError::LibraryNotFound(
                "libpdfium is not loaded".to_owned(),
            ));
        };
        let doc_len = c_int::try_from(pdf_bytes.len()).map_err(|_| {
            PdfiumError::InvalidDocument("PDF buffer exceeds c_int length".to_owned())
        })?;
        let page_idx = c_int::try_from(page_index)
            .map_err(|_| PdfiumError::RenderFailed("page_index overflow".to_owned()))?;
        let width_i = c_int::try_from(width_px)
            .map_err(|_| PdfiumError::RenderFailed("width_px overflow".to_owned()))?;
        let height_i = c_int::try_from(height_px)
            .map_err(|_| PdfiumError::RenderFailed("height_px overflow".to_owned()))?;
        if width_i <= 0 || height_i <= 0 {
            return Err(PdfiumError::RenderFailed(
                "bitmap dimensions must be positive".to_owned(),
            ));
        }

        let effective_flags = flags | FPDF_RENDER_LIMITEDIMAGECACHE;
        let flags_i = c_int::try_from(effective_flags)
            .map_err(|_| PdfiumError::RenderFailed("render flags overflow".to_owned()))?;

        let syms = &state.symbols;
        // SAFETY: All pointers are checked non-null and scoped strictly within this call frame.
        unsafe {
            let doc = (syms.load_mem_document)(
                pdf_bytes.as_ptr().cast::<c_void>(),
                doc_len,
                std::ptr::null(),
            );
            if doc.is_null() {
                return Err(PdfiumError::InvalidDocument(
                    "FPDF_LoadMemDocument returned null".to_owned(),
                ));
            }
            let page_count = (syms.get_page_count)(doc);
            if page_idx < 0 || page_idx >= page_count {
                (syms.close_document)(doc);
                return Err(PdfiumError::RenderFailed(format!(
                    "page_index {page_index} out of range (count={page_count})"
                )));
            }

            let page = (syms.load_page)(doc, page_idx);
            if page.is_null() {
                (syms.close_document)(doc);
                return Err(PdfiumError::RenderFailed(
                    "FPDF_LoadPage returned null".to_owned(),
                ));
            }

            let bitmap = (syms.bitmap_create)(width_i, height_i, 1);
            if bitmap.is_null() {
                (syms.close_page)(page);
                (syms.close_document)(doc);
                return Err(PdfiumError::RenderFailed(
                    "FPDFBitmap_Create returned null".to_owned(),
                ));
            }

            if let Some(fill_rect) = syms.bitmap_fill_rect {
                fill_rect(bitmap, 0, 0, width_i, height_i, 0xffff_ffff);
            }
            (syms.render_page_bitmap)(bitmap, page, 0, 0, width_i, height_i, 0, flags_i);

            let stride = usize::try_from((syms.bitmap_get_stride)(bitmap)).unwrap_or(0);
            let row_bytes = usize::try_from(width_px).unwrap_or(0).saturating_mul(4);
            let rows = usize::try_from(height_px).unwrap_or(0);
            let buf_ptr = (syms.bitmap_get_buffer)(bitmap).cast::<u8>();

            let mut pixels = Vec::with_capacity(row_bytes.saturating_mul(rows));
            if !buf_ptr.is_null() && stride >= row_bytes {
                for y in 0..rows {
                    let row_ptr = buf_ptr.add(y * stride);
                    pixels.extend_from_slice(std::slice::from_raw_parts(row_ptr, row_bytes));
                }
            }

            (syms.bitmap_destroy)(bitmap);
            (syms.close_page)(page);
            (syms.close_document)(doc);

            Ok(RenderedPdfPage {
                page_index,
                width_px,
                height_px,
                render_flags: effective_flags,
                rgba_pixels: pixels,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use petal_core::{PdfiumDynamicLoader, TabId};

    #[test]
    fn missing_pdfium_library_fails_gracefully_with_zero_resident_bytes() {
        let backend = LibloadingPdfiumBackend::new("nonexistent_petal_pdfium_lib_path.dll");
        let mut loader = PdfiumDynamicLoader::new(backend);
        assert!(!loader.is_loaded());
        assert_eq!(loader.resident_bytes(), 0);

        let err = loader
            .acquire_for_tab(TabId::new(1))
            .expect_err("missing dll must fail gracefully");
        assert!(matches!(err, PdfiumError::LibraryNotFound(_)));
        assert!(!loader.is_loaded());
        assert_eq!(loader.resident_bytes(), 0);
        assert!(!loader.unload_if_idle());
    }
}
