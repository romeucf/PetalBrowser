//! macOS `AppKit` + `CoreGraphics` CPU-only browser chrome backend.
//!
//! Renders the top `72` px chrome strip (`98` px with bookmarks bar) using a CPU-backed
//! `CoreGraphics` `CGBitmapContext` (`BGRA8` premultiplied) inside a native `NSView`
//! (`drawRect:`). Explicitly owns zero `CAMetalLayer`, Metal, `OpenGL`, `wgpu`, or `WebView`
//! contexts, and exposes a child `NSView` embedder container via
//! [`NativeSurfaceHandle::AppKitNsView`].

use std::collections::VecDeque;

use petal_core::ThreadAffinityGuard;

use crate::accessibility::HostedAccessibility;
use crate::focus::{FocusKey, FocusMove, FocusTarget};
use crate::model::{
    CHROME_STRIP_HEIGHT_PX, CHROME_WITH_BOOKMARKS_HEIGHT_PX, ChromeViewModel, NativeSurfaceHandle,
    UiCommand, UiError,
};
use crate::tab_strip::{TabStripLayout, VirtualizedTabStrip};
use crate::{NativeWindowChrome, strip_framebuffer_len};

/// CoreGraphics `CGRect`-compatible bounds in logical/physical points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AppKitRect {
    /// Horizontal origin.
    pub x: f64,
    /// Vertical origin (top-left flipped coordinate space for `NSView` embedder alignment).
    pub y: f64,
    /// Rectangle width.
    pub width: f64,
    /// Rectangle height.
    pub height: f64,
}

/// CPU-only `CoreGraphics` `CGBitmapContext` backing store for the `NSView` chrome header.
///
/// Uses `BGRA8` premultiplied little-endian pixel format (`4` bytes per pixel) with zero
/// `CAMetalLayer`, Metal, or `OpenGL` attachments.
#[derive(Debug)]
pub struct CoreGraphicsBitmapContext {
    width_px: u32,
    height_px: u32,
    bytes_per_row: usize,
    pixels: Vec<u8>,
}

impl CoreGraphicsBitmapContext {
    /// Allocates a zero-initialized CPU bitmap buffer for the chrome strip.
    pub fn new(width_px: u32) -> Result<Self, UiError> {
        let len = strip_framebuffer_len(width_px)?;
        let bytes_per_row = (width_px as usize)
            .checked_mul(4)
            .ok_or_else(|| UiError::InvalidGeometry("bitmap stride overflow".to_owned()))?;
        Ok(Self {
            width_px,
            height_px: CHROME_STRIP_HEIGHT_PX,
            bytes_per_row,
            pixels: vec![0_u8; len],
        })
    }

    /// Resizes the CPU bitmap buffer to match a new viewport width.
    pub fn resize(&mut self, width_px: u32) -> Result<(), UiError> {
        let len = strip_framebuffer_len(width_px)?;
        let bytes_per_row = (width_px as usize)
            .checked_mul(4)
            .ok_or_else(|| UiError::InvalidGeometry("bitmap stride overflow".to_owned()))?;
        self.width_px = width_px;
        self.bytes_per_row = bytes_per_row;
        self.pixels.resize(len, 0);
        Ok(())
    }

    /// Paints the chrome strip (`drawRect:` CPU path) from the current [`ChromeViewModel`] and
    /// computed [`TabStripLayout`].
    pub fn draw_rect(&mut self, model: &ChromeViewModel, layout: &TabStripLayout) {
        // Clear strip background to light neutral chrome tone (BGRA premultiplied).
        for px in self.pixels.chunks_exact_mut(4) {
            px[0] = 0xF3;
            px[1] = 0xF4;
            px[2] = 0xF6;
            px[3] = 0xFF;
        }

        // Paint visible tab slot indicators into the top tab row (y in 0..36).
        let row_height = 36_u32.min(self.height_px);
        for slot in &layout.visible_tabs {
            let color: [u8; 4] = if slot.is_active {
                [0xFF, 0xFF, 0xFF, 0xFF]
            } else {
                [0xE5, 0xE7, 0xEB, 0xFF]
            };
            self.fill_rect(slot.x_px, 0, slot.width_px, row_height, color);
        }

        // Paint subtle toolbar separator line at the bottom of the 72 px strip.
        let separator_y = self.height_px.saturating_sub(1);
        let separator_color = if model.is_loading {
            [0xF6, 0x82, 0x3B, 0xFF]
        } else {
            [0xD1, 0xD5, 0xDB, 0xFF]
        };
        self.fill_rect(0, separator_y, self.width_px, 1, separator_color);
    }

    /// Returns the CPU bitmap stride in bytes (`width_px * 4`).
    pub const fn bytes_per_row(&self) -> usize {
        self.bytes_per_row
    }

    /// Returns the raw `BGRA8` backing buffer slice.
    pub fn bytes(&self) -> &[u8] {
        &self.pixels
    }

    /// Releases the backing pixel buffer.
    fn release(&mut self) {
        self.pixels.clear();
        self.pixels.shrink_to_fit();
    }

    fn fill_rect(&mut self, x: u32, y: u32, w: u32, h: u32, bgra: [u8; 4]) {
        let x_end = x.saturating_add(w).min(self.width_px);
        let y_end = y.saturating_add(h).min(self.height_px);
        for row in y..y_end {
            let row_offset = (row as usize).saturating_mul(self.bytes_per_row);
            for col in x..x_end {
                let idx = row_offset.saturating_add((col as usize).saturating_mul(4));
                if let Some(dst) = self.pixels.get_mut(idx..idx + 4) {
                    dst.copy_from_slice(&bgra);
                }
            }
        }
    }
}

/// Thin macOS `AppKit` + `CoreGraphics` CPU-rendered [`NativeWindowChrome`] implementation.
///
/// Wraps an `NSWindow`, a CPU-drawn header `NSView` (`drawRect:` -> `CGContext`), and a child
/// `NSView` embedder container positioned cleanly below the `72` px (or `98` px) chrome strip.
#[derive(Debug)]
pub struct AppKitChromeWindow {
    guard: ThreadAffinityGuard,
    ns_window_ptr: usize,
    chrome_ns_view_ptr: usize,
    embedder_ns_view_ptr: usize,
    width_px: u32,
    height_px: u32,
    is_fullscreen: bool,
    cg_bitmap: CoreGraphicsBitmapContext,
    last_embedder_frame: AppKitRect,
    commands: VecDeque<UiCommand>,
    last_layout: Option<TabStripLayout>,
    accessibility: HostedAccessibility,
    window_focused: bool,
}

impl AppKitChromeWindow {
    /// Creates a new [`AppKitChromeWindow`] bound to the current AppKit main thread.
    pub fn new(
        ns_window_ptr: usize,
        chrome_ns_view_ptr: usize,
        embedder_ns_view_ptr: usize,
        width_px: u32,
        height_px: u32,
    ) -> Result<Self, UiError> {
        if ns_window_ptr == 0 || chrome_ns_view_ptr == 0 || embedder_ns_view_ptr == 0 {
            return Err(UiError::WindowCreationFailed(
                "AppKit NSWindow/NSView pointers must be non-null".to_owned(),
            ));
        }
        validate_viewport(width_px, height_px)?;

        let cg_bitmap = CoreGraphicsBitmapContext::new(width_px)?;
        let last_embedder_frame = compute_embedder_rect(width_px, height_px, false, false);

        Ok(Self {
            guard: ThreadAffinityGuard::current(),
            ns_window_ptr,
            chrome_ns_view_ptr,
            embedder_ns_view_ptr,
            width_px,
            height_px,
            is_fullscreen: false,
            cg_bitmap,
            last_embedder_frame,
            commands: VecDeque::new(),
            last_layout: None,
            window_focused: false,
            accessibility: HostedAccessibility::new(width_px, height_px),
        })
    }

    /// Returns the wrapped `NSWindow` pointer value.
    pub fn ns_window_ptr(&self) -> usize {
        self.guard.assert_same_thread();
        self.ns_window_ptr
    }

    /// Returns the CPU-drawn header `NSView` pointer value.
    pub fn chrome_ns_view_ptr(&self) -> usize {
        self.guard.assert_same_thread();
        self.chrome_ns_view_ptr
    }

    /// Returns the `CoreGraphics` bounds for the top chrome strip (`72` px or `98` px).
    pub fn chrome_strip_cg_rect(&self, show_bookmarks_bar: bool) -> AppKitRect {
        self.guard.assert_same_thread();
        let chrome_h = if show_bookmarks_bar {
            CHROME_WITH_BOOKMARKS_HEIGHT_PX
        } else {
            CHROME_STRIP_HEIGHT_PX
        };
        AppKitRect {
            x: 0.0,
            y: 0.0,
            width: f64::from(self.width_px),
            height: f64::from(chrome_h),
        }
    }

    /// Returns the `CoreGraphics` bounds for the child `NSView` embedder container positioned
    /// directly below the chrome strip.
    pub fn embedder_frame_cg_rect(&self, show_bookmarks_bar: bool) -> AppKitRect {
        self.guard.assert_same_thread();
        compute_embedder_rect(
            self.width_px,
            self.height_px,
            show_bookmarks_bar,
            self.is_fullscreen,
        )
    }

    /// Returns the most recently applied child `NSView` embedder frame.
    pub fn last_embedder_frame(&self) -> AppKitRect {
        self.guard.assert_same_thread();
        self.last_embedder_frame
    }

    /// Returns the raw `CoreGraphics` CPU bitmap buffer for inspection in tests.
    pub fn cg_bitmap_buffer(&self) -> &[u8] {
        self.guard.assert_same_thread();
        self.cg_bitmap.bytes()
    }

    /// Enqueues a [`UiCommand`] from an AppKit responder/action callback.
    pub fn push_command(&mut self, command: UiCommand) {
        self.guard.assert_same_thread();
        self.commands.push_back(command);
    }

    /// Handle an accessibility-children request from the native header view.
    ///
    /// # Safety
    ///
    /// The chrome view supplied at construction must be a live `NSView` on the
    /// AppKit main thread. The returned pointer follows `NSAccessibility`'s
    /// conventions for the view's accessibility children.
    pub unsafe fn accessibility_children(&mut self) -> *mut std::ffi::c_void {
        self.guard.assert_same_thread();
        // SAFETY: AppKit owns the view on this thread and called its accessibility hook.
        unsafe {
            self.accessibility.bridge.install_macos(
                self.chrome_ns_view_ptr as *mut std::ffi::c_void,
                self.window_focused,
                self.accessibility.snapshot,
            );
        }
        self.accessibility.sync(&mut self.commands);
        self.accessibility.bridge.macos_children()
    }

    /// Drop the native accessibility adapter and release the current web request.
    pub fn deactivate_accessibility(&mut self) {
        self.guard.assert_same_thread();
        self.accessibility.bridge.deactivate();
        self.accessibility.sync(&mut self.commands);
    }

    /// Forward AppKit focus notifications to the adapter.
    pub fn set_window_focused(&mut self, focused: bool) {
        self.guard.assert_same_thread();
        self.window_focused = focused;
        if let Some(events) = self.accessibility.bridge.macos_focus(focused) {
            events.raise();
        }
    }

    /// Number of published accessibility nodes.
    pub fn accessibility_node_count(&self) -> usize {
        self.accessibility.bridge.node_count()
    }

    /// Handle Tab, Shift+Tab or F6 from the native input callback.
    pub fn handle_focus_key(&mut self, key: FocusKey) -> Option<FocusTarget> {
        self.guard.assert_same_thread();
        let movement = self.accessibility.snapshot.ring.navigate(key)?;
        self.apply_focus(movement);
        Some(movement.target)
    }

    fn apply_focus(&mut self, movement: FocusMove) {
        movement.enqueue(self.accessibility.web_tab, &mut self.commands);
        self.accessibility.sync(&mut self.commands);
    }

    /// Returns the most recently rendered [`TabStripLayout`], if any.
    pub fn last_layout(&self) -> Option<&TabStripLayout> {
        self.guard.assert_same_thread();
        self.last_layout.as_ref()
    }
}

impl Drop for AppKitChromeWindow {
    fn drop(&mut self) {
        // AppKit/CoreGraphics resources must be torn down on the originating main thread.
        self.guard.assert_same_thread();
        self.cg_bitmap.release();
    }
}

impl NativeWindowChrome for AppKitChromeWindow {
    fn surface_handle(&self) -> NativeSurfaceHandle {
        self.guard.assert_same_thread();
        NativeSurfaceHandle::AppKitNsView(self.embedder_ns_view_ptr)
    }

    fn backend_name(&self) -> &'static str {
        "appkit-coregraphics-cpu"
    }

    fn uses_cpu_rendering_only(&self) -> bool {
        true
    }

    fn set_viewport_size(&mut self, width_px: u32, height_px: u32) -> Result<(), UiError> {
        self.guard.assert_same_thread();
        validate_viewport(width_px, height_px)?;
        self.cg_bitmap.resize(width_px)?;
        self.width_px = width_px;
        self.height_px = height_px;
        self.last_embedder_frame =
            compute_embedder_rect(width_px, height_px, false, self.is_fullscreen);
        Ok(())
    }

    fn render(&mut self, model: &ChromeViewModel) -> Result<TabStripLayout, UiError> {
        self.guard.assert_same_thread();
        let layout = VirtualizedTabStrip::compute_layout(
            self.width_px,
            model.scroll_offset_px,
            &model.tabs,
            &model.groups,
        );
        self.cg_bitmap.draw_rect(model, &layout);
        self.last_embedder_frame = compute_embedder_rect(
            self.width_px,
            self.height_px,
            model.show_bookmarks_bar,
            self.is_fullscreen,
        );
        self.accessibility
            .update_model(model, self.width_px, self.height_px);
        self.accessibility.sync(&mut self.commands);
        self.last_layout = Some(layout.clone());
        Ok(layout)
    }

    fn handle_web_focus_request(&mut self, tab: petal_core::TabId, reverse: Option<bool>) {
        self.guard.assert_same_thread();
        if self.accessibility.web_tab != Some(tab) {
            return;
        }
        let ring = &mut self.accessibility.snapshot.ring;
        let movement = if let Some(reverse) = reverse {
            Some(ring.return_from_web(reverse))
        } else {
            ring.focus(FocusTarget::Address)
        };
        if let Some(movement) = movement {
            self.apply_focus(movement);
        }
    }

    fn drain_commands(&mut self) -> Vec<UiCommand> {
        self.guard.assert_same_thread();
        if let Some(movement) = self
            .accessibility
            .bridge
            .take_focus_request()
            .and_then(|target| self.accessibility.snapshot.ring.focus(target))
        {
            self.apply_focus(movement);
        }
        self.commands.drain(..).collect()
    }

    fn content_bounds_px(&self, show_bookmarks_bar: bool) -> (u32, u32, u32, u32) {
        self.guard.assert_same_thread();
        if self.is_fullscreen {
            return (0, 0, self.width_px, self.height_px);
        }
        let chrome_h = if show_bookmarks_bar {
            CHROME_WITH_BOOKMARKS_HEIGHT_PX
        } else {
            CHROME_STRIP_HEIGHT_PX
        };
        (
            0,
            chrome_h,
            self.width_px,
            self.height_px.saturating_sub(chrome_h),
        )
    }

    fn set_fullscreen(&mut self, fullscreen: bool) -> Result<(), UiError> {
        self.guard.assert_same_thread();
        self.is_fullscreen = fullscreen;
        let show_bm =
            (self.last_embedder_frame.y - f64::from(CHROME_WITH_BOOKMARKS_HEIGHT_PX)).abs() < 0.5;
        self.last_embedder_frame =
            compute_embedder_rect(self.width_px, self.height_px, show_bm, fullscreen);
        Ok(())
    }

    fn is_fullscreen(&self) -> bool {
        self.guard.assert_same_thread();
        self.is_fullscreen
    }

    fn framebuffer_bytes(&self) -> usize {
        self.guard.assert_same_thread();
        self.cg_bitmap.bytes().len()
    }
}

fn validate_viewport(width_px: u32, height_px: u32) -> Result<(), UiError> {
    if width_px == 0 || height_px < CHROME_STRIP_HEIGHT_PX {
        return Err(UiError::InvalidGeometry(format!(
            "AppKit viewport {width_px}x{height_px} must be >= 1x{CHROME_STRIP_HEIGHT_PX}"
        )));
    }
    Ok(())
}

fn compute_embedder_rect(
    width_px: u32,
    height_px: u32,
    show_bookmarks_bar: bool,
    is_fullscreen: bool,
) -> AppKitRect {
    if is_fullscreen {
        return AppKitRect {
            x: 0.0,
            y: 0.0,
            width: f64::from(width_px),
            height: f64::from(height_px),
        };
    }
    let chrome_h = if show_bookmarks_bar {
        CHROME_WITH_BOOKMARKS_HEIGHT_PX
    } else {
        CHROME_STRIP_HEIGHT_PX
    };
    AppKitRect {
        x: 0.0,
        y: f64::from(chrome_h),
        width: f64::from(width_px),
        height: f64::from(height_px.saturating_sub(chrome_h)),
    }
}

#[cfg(test)]
mod tests {
    use petal_core::{TabId, TabLifecycleState};

    use super::*;
    use crate::model::{AudioState, TabStripItem};

    fn sample_model(show_bookmarks_bar: bool) -> ChromeViewModel {
        ChromeViewModel {
            tabs: vec![TabStripItem {
                id: TabId::new(1),
                title: "Petal".to_owned(),
                favicon_rgba_16x16: None,
                group_id: None,
                is_pinned: false,
                is_active: true,
                is_loading: false,
                lifecycle_state: TabLifecycleState::Active,
                audio_state: AudioState::Silent,
                is_keep_active: false,
            }],
            show_bookmarks_bar,
            ..ChromeViewModel::default()
        }
    }

    #[test]
    fn cpu_strip_framebuffer_matches_1920x72_budget() {
        let win = AppKitChromeWindow::new(0x1000, 0x2000, 0x3000, 1920, 1080).unwrap();
        assert_eq!(
            win.surface_handle(),
            NativeSurfaceHandle::AppKitNsView(0x3000)
        );
        assert_eq!(win.backend_name(), "appkit-coregraphics-cpu");
        assert!(win.uses_cpu_rendering_only());
        assert_eq!(win.framebuffer_bytes(), 1920 * 72 * 4);
    }

    #[test]
    fn embedder_cg_rect_resizes_below_72px_and_98px_chrome() {
        let mut win = AppKitChromeWindow::new(0x1000, 0x2000, 0x3000, 1280, 800).unwrap();
        assert_eq!(win.content_bounds_px(false), (0, 72, 1280, 728));
        assert_eq!(win.content_bounds_px(true), (0, 106, 1280, 694));

        let rect_no_bm = win.embedder_frame_cg_rect(false);
        assert_eq!(
            rect_no_bm,
            AppKitRect {
                x: 0.0,
                y: 72.0,
                width: 1280.0,
                height: 728.0,
            }
        );

        let chrome_bm = win.chrome_strip_cg_rect(true);
        assert_eq!(
            chrome_bm,
            AppKitRect {
                x: 0.0,
                y: 0.0,
                width: 1280.0,
                height: 106.0,
            }
        );

        win.set_viewport_size(1440, 900).unwrap();
        assert_eq!(win.content_bounds_px(false), (0, 72, 1440, 828));
        assert_eq!(win.framebuffer_bytes(), 1440 * 72 * 4);
    }

    #[test]
    fn render_paints_coregraphics_buffer_and_updates_embedder_frame() {
        let mut win = AppKitChromeWindow::new(0x1000, 0x2000, 0x3000, 800, 600).unwrap();
        let layout = win.render(&sample_model(true)).unwrap();
        assert_eq!(layout.visible_tabs.len(), 1);
        assert_eq!(
            win.last_embedder_frame(),
            AppKitRect {
                x: 0.0,
                y: 106.0,
                width: 800.0,
                height: 494.0,
            }
        );
        // Active tab slot at x=0,y=0 should be painted white (0xFF_FF_FF_FF).
        assert_eq!(&win.cg_bitmap_buffer()[..4], &[0xFF, 0xFF, 0xFF, 0xFF]);
    }

    #[test]
    fn rejects_null_handles_and_invalid_geometry() {
        assert!(matches!(
            AppKitChromeWindow::new(0, 0x2000, 0x3000, 800, 600),
            Err(UiError::WindowCreationFailed(_))
        ));
        assert!(matches!(
            AppKitChromeWindow::new(0x1000, 0x2000, 0x3000, 800, 40),
            Err(UiError::InvalidGeometry(_))
        ));
    }
}
