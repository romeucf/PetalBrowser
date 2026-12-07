//! Linux `Wayland` / `X11` + `Cairo` CPU-only browser chrome backend.
//!
//! Renders the top `72` px chrome strip (`98` px with bookmarks bar) into a CPU-backed
//! `Cairo` `CAIRO_FORMAT_ARGB32` image surface (`cairo_image_surface_create_for_data` memory
//! layout) with zero `EGL`, `Vulkan`, `OpenGL`, `wgpu`, or `WebView` contexts.
//!
//! Any auxiliary GTK4 file/print helper process launched on Linux MUST enforce
//! `GSK_RENDERER=cairo` via [`enforce_gtk_cpu_renderer_env`] / [`gtk_helper_command_env`].

use std::collections::VecDeque;
use std::process::Command;

use petal_core::ThreadAffinityGuard;

use crate::accessibility::HostedAccessibility;
use crate::focus::{FocusKey, FocusMove, FocusTarget};
use crate::model::{
    CHROME_STRIP_HEIGHT_PX, CHROME_WITH_BOOKMARKS_HEIGHT_PX, ChromeViewModel, NativeSurfaceHandle,
    UiCommand, UiError,
};
use crate::tab_strip::{TabStripLayout, VirtualizedTabStrip};
use crate::{NativeWindowChrome, strip_framebuffer_len};

/// Environment variable name controlling GTK4's scene-graph renderer backend.
pub const GSK_RENDERER_ENV_KEY: &str = "GSK_RENDERER";

/// Mandatory CPU-only renderer value for GTK4 helper dialogs on Linux.
pub const GSK_RENDERER_CPU_VALUE: &str = "cairo";

/// Enforces `GSK_RENDERER=cairo` on a [`Command`] spawning any GTK4 helper dialog.
pub fn enforce_gtk_cpu_renderer_env(command: &mut Command) {
    command.env(GSK_RENDERER_ENV_KEY, GSK_RENDERER_CPU_VALUE);
}

/// Returns the mandatory CPU-only environment pair for GTK4 helper processes.
pub const fn gtk_helper_command_env() -> [(&'static str, &'static str); 1] {
    [(GSK_RENDERER_ENV_KEY, GSK_RENDERER_CPU_VALUE)]
}

/// Linux display server surface handle backing the embedder container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinuxDisplayBackend {
    /// `Wayland` `wl_surface` pointer cast to `usize`.
    Wayland {
        /// Non-null `wl_surface*` address.
        wl_surface_ptr: usize,
    },
    /// `X11` `Window` XID.
    X11 {
        /// Non-zero X11 window ID.
        window_id: u32,
    },
}

/// Child embedder region bounds in pixels beneath the Linux chrome strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinuxContentRect {
    /// Horizontal origin in pixels.
    pub x_px: u32,
    /// Vertical origin in pixels (`72` or `98`).
    pub y_px: u32,
    /// Width in pixels.
    pub width_px: u32,
    /// Height in pixels.
    pub height_px: u32,
}

/// CPU-only `Cairo` `CAIRO_FORMAT_ARGB32` image surface backing buffer.
///
/// Mirrors `cairo_image_surface_create_for_data` with `stride = width_px * 4` and zero
/// `EGL`/`Vulkan`/`OpenGL` surface attachments.
#[derive(Debug)]
pub struct CairoImageSurface {
    width_px: u32,
    height_px: u32,
    stride_bytes: usize,
    data: Vec<u8>,
}

impl CairoImageSurface {
    /// Allocates a zero-initialized `ARGB32` image surface for the top chrome strip.
    pub fn new(width_px: u32) -> Result<Self, UiError> {
        let len = strip_framebuffer_len(width_px)?;
        let stride_bytes = (width_px as usize)
            .checked_mul(4)
            .ok_or_else(|| UiError::InvalidGeometry("Cairo stride overflow".to_owned()))?;
        Ok(Self {
            width_px,
            height_px: CHROME_STRIP_HEIGHT_PX,
            stride_bytes,
            data: vec![0_u8; len],
        })
    }

    /// Resizes the `ARGB32` image surface to match a new viewport width.
    pub fn resize(&mut self, width_px: u32) -> Result<(), UiError> {
        let len = strip_framebuffer_len(width_px)?;
        let stride_bytes = (width_px as usize)
            .checked_mul(4)
            .ok_or_else(|| UiError::InvalidGeometry("Cairo stride overflow".to_owned()))?;
        self.width_px = width_px;
        self.stride_bytes = stride_bytes;
        self.data.resize(len, 0);
        Ok(())
    }

    /// Paints the chrome strip into the `ARGB32` CPU image buffer.
    pub fn paint(&mut self, model: &ChromeViewModel, layout: &TabStripLayout) {
        // Clear strip background (little-endian ARGB32 -> BGRA bytes).
        for px in self.data.chunks_exact_mut(4) {
            px[0] = 0xF3;
            px[1] = 0xF4;
            px[2] = 0xF6;
            px[3] = 0xFF;
        }

        let row_height = 36_u32.min(self.height_px);
        for slot in &layout.visible_tabs {
            let color: [u8; 4] = if slot.is_active {
                [0xFF, 0xFF, 0xFF, 0xFF]
            } else {
                [0xE5, 0xE7, 0xEB, 0xFF]
            };
            self.fill_rect(slot.x_px, 0, slot.width_px, row_height, color);
        }

        let separator_y = self.height_px.saturating_sub(1);
        let separator_color = if model.is_loading {
            [0xF6, 0x82, 0x3B, 0xFF]
        } else {
            [0xD1, 0xD5, 0xDB, 0xFF]
        };
        self.fill_rect(0, separator_y, self.width_px, 1, separator_color);
    }

    /// Returns the `Cairo` row stride in bytes (`width_px * 4`).
    pub const fn stride_bytes(&self) -> usize {
        self.stride_bytes
    }

    /// Returns the raw `ARGB32` backing buffer slice.
    pub fn bytes(&self) -> &[u8] {
        &self.data
    }

    fn release(&mut self) {
        self.data.clear();
        self.data.shrink_to_fit();
    }

    fn fill_rect(&mut self, x: u32, y: u32, w: u32, h: u32, argb_le: [u8; 4]) {
        let x_end = x.saturating_add(w).min(self.width_px);
        let y_end = y.saturating_add(h).min(self.height_px);
        for row in y..y_end {
            let row_offset = (row as usize).saturating_mul(self.stride_bytes);
            for col in x..x_end {
                let idx = row_offset.saturating_add((col as usize).saturating_mul(4));
                if let Some(dst) = self.data.get_mut(idx..idx + 4) {
                    dst.copy_from_slice(&argb_le);
                }
            }
        }
    }
}

/// Thin Linux `Wayland`/`X11` + `Cairo` CPU-rendered [`NativeWindowChrome`] implementation.
#[derive(Debug)]
pub struct LinuxCpuChromeWindow {
    guard: ThreadAffinityGuard,
    display_backend: LinuxDisplayBackend,
    width_px: u32,
    height_px: u32,
    is_fullscreen: bool,
    cairo_surface: CairoImageSurface,
    last_embedder_rect: LinuxContentRect,
    commands: VecDeque<UiCommand>,
    last_layout: Option<TabStripLayout>,
    accessibility: HostedAccessibility,
    window_focused: bool,
}

impl LinuxCpuChromeWindow {
    /// Creates a new [`LinuxCpuChromeWindow`] for a `Wayland` or `X11` surface bound to the
    /// current UI thread.
    pub fn new(
        display_backend: LinuxDisplayBackend,
        width_px: u32,
        height_px: u32,
    ) -> Result<Self, UiError> {
        match display_backend {
            LinuxDisplayBackend::Wayland { wl_surface_ptr: 0 } => {
                return Err(UiError::WindowCreationFailed(
                    "Wayland wl_surface pointer must be non-null".to_owned(),
                ));
            }
            LinuxDisplayBackend::X11 { window_id: 0 } => {
                return Err(UiError::WindowCreationFailed(
                    "X11 window XID must be non-zero".to_owned(),
                ));
            }
            LinuxDisplayBackend::Wayland { .. } | LinuxDisplayBackend::X11 { .. } => {}
        }

        validate_viewport(width_px, height_px)?;
        let cairo_surface = CairoImageSurface::new(width_px)?;
        let last_embedder_rect = compute_embedder_rect(width_px, height_px, false, false);

        Ok(Self {
            guard: ThreadAffinityGuard::current(),
            display_backend,
            width_px,
            height_px,
            is_fullscreen: false,
            cairo_surface,
            last_embedder_rect,
            commands: VecDeque::new(),
            last_layout: None,
            accessibility: HostedAccessibility::new(width_px, height_px),
            window_focused: false,
        })
    }

    /// Returns the configured [`LinuxDisplayBackend`].
    pub fn display_backend(&self) -> LinuxDisplayBackend {
        self.guard.assert_same_thread();
        self.display_backend
    }

    /// Returns the child embedder [`LinuxContentRect`] positioned below the chrome strip.
    pub fn embedder_rect(&self, show_bookmarks_bar: bool) -> LinuxContentRect {
        self.guard.assert_same_thread();
        compute_embedder_rect(
            self.width_px,
            self.height_px,
            show_bookmarks_bar,
            self.is_fullscreen,
        )
    }

    /// Returns the most recently applied child embedder [`LinuxContentRect`].
    pub fn last_embedder_rect(&self) -> LinuxContentRect {
        self.guard.assert_same_thread();
        self.last_embedder_rect
    }

    /// Returns the raw `Cairo` `ARGB32` backing buffer slice.
    pub fn cairo_buffer(&self) -> &[u8] {
        self.guard.assert_same_thread();
        self.cairo_surface.bytes()
    }

    /// Enqueues a [`UiCommand`] from a Wayland/X11 input event.
    pub fn push_command(&mut self, command: UiCommand) {
        self.guard.assert_same_thread();
        self.commands.push_back(command);
    }

    /// Enable the AT-SPI adapter in response to platform accessibility demand.
    pub fn set_accessibility_enabled(&mut self, enabled: bool) {
        self.guard.assert_same_thread();
        if enabled {
            self.accessibility
                .bridge
                .install_unix(self.accessibility.snapshot);
            self.accessibility.bridge.unix_focus(self.window_focused);
        } else {
            self.accessibility.bridge.deactivate();
        }
        self.accessibility.sync(&mut self.commands);
    }

    /// Forward display-server focus notifications to AT-SPI.
    pub fn set_window_focused(&mut self, focused: bool) {
        self.guard.assert_same_thread();
        self.window_focused = focused;
        self.accessibility.bridge.unix_focus(focused);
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

impl Drop for LinuxCpuChromeWindow {
    fn drop(&mut self) {
        self.guard.assert_same_thread();
        self.cairo_surface.release();
    }
}

impl NativeWindowChrome for LinuxCpuChromeWindow {
    fn surface_handle(&self) -> NativeSurfaceHandle {
        self.guard.assert_same_thread();
        match self.display_backend {
            LinuxDisplayBackend::Wayland { wl_surface_ptr } => {
                NativeSurfaceHandle::WaylandSurface(wl_surface_ptr)
            }
            LinuxDisplayBackend::X11 { window_id } => NativeSurfaceHandle::X11Window(window_id),
        }
    }

    fn backend_name(&self) -> &'static str {
        match self.display_backend {
            LinuxDisplayBackend::Wayland { .. } => "wayland-cairo-cpu",
            LinuxDisplayBackend::X11 { .. } => "x11-cairo-cpu",
        }
    }

    fn uses_cpu_rendering_only(&self) -> bool {
        true
    }

    fn set_viewport_size(&mut self, width_px: u32, height_px: u32) -> Result<(), UiError> {
        self.guard.assert_same_thread();
        validate_viewport(width_px, height_px)?;
        self.cairo_surface.resize(width_px)?;
        self.width_px = width_px;
        self.height_px = height_px;
        self.last_embedder_rect =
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
        self.cairo_surface.paint(model, &layout);
        self.last_embedder_rect = compute_embedder_rect(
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
        let rect = compute_embedder_rect(
            self.width_px,
            self.height_px,
            show_bookmarks_bar,
            self.is_fullscreen,
        );
        (rect.x_px, rect.y_px, rect.width_px, rect.height_px)
    }

    fn set_fullscreen(&mut self, fullscreen: bool) -> Result<(), UiError> {
        self.guard.assert_same_thread();
        self.is_fullscreen = fullscreen;
        let show_bm = self.last_embedder_rect.y_px == CHROME_WITH_BOOKMARKS_HEIGHT_PX;
        self.last_embedder_rect =
            compute_embedder_rect(self.width_px, self.height_px, show_bm, fullscreen);
        Ok(())
    }

    fn is_fullscreen(&self) -> bool {
        self.guard.assert_same_thread();
        self.is_fullscreen
    }

    fn framebuffer_bytes(&self) -> usize {
        self.guard.assert_same_thread();
        self.cairo_surface.bytes().len()
    }
}

fn validate_viewport(width_px: u32, height_px: u32) -> Result<(), UiError> {
    if width_px == 0 || height_px < CHROME_STRIP_HEIGHT_PX {
        return Err(UiError::InvalidGeometry(format!(
            "Linux viewport {width_px}x{height_px} must be >= 1x{CHROME_STRIP_HEIGHT_PX}"
        )));
    }
    Ok(())
}

fn compute_embedder_rect(
    width_px: u32,
    height_px: u32,
    show_bookmarks_bar: bool,
    is_fullscreen: bool,
) -> LinuxContentRect {
    if is_fullscreen {
        return LinuxContentRect {
            x_px: 0,
            y_px: 0,
            width_px,
            height_px,
        };
    }
    let chrome_h = if show_bookmarks_bar {
        CHROME_WITH_BOOKMARKS_HEIGHT_PX
    } else {
        CHROME_STRIP_HEIGHT_PX
    };
    LinuxContentRect {
        x_px: 0,
        y_px: chrome_h,
        width_px,
        height_px: height_px.saturating_sub(chrome_h),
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
    fn wayland_and_x11_surfaces_use_cpu_cairo_only() {
        let wl = LinuxCpuChromeWindow::new(
            LinuxDisplayBackend::Wayland {
                wl_surface_ptr: 0xDEAD_BEEF,
            },
            1920,
            1080,
        )
        .unwrap();
        assert_eq!(
            wl.surface_handle(),
            NativeSurfaceHandle::WaylandSurface(0xDEAD_BEEF)
        );
        assert_eq!(wl.backend_name(), "wayland-cairo-cpu");
        assert!(wl.uses_cpu_rendering_only());
        assert_eq!(wl.framebuffer_bytes(), 1920 * 72 * 4);

        let x11 = LinuxCpuChromeWindow::new(LinuxDisplayBackend::X11 { window_id: 42 }, 1280, 720)
            .unwrap();
        assert_eq!(x11.surface_handle(), NativeSurfaceHandle::X11Window(42));
        assert_eq!(x11.backend_name(), "x11-cairo-cpu");
        assert!(x11.uses_cpu_rendering_only());
        assert_eq!(x11.framebuffer_bytes(), 1280 * 72 * 4);
    }

    #[test]
    fn enforces_gsk_renderer_cairo_for_gtk_helpers() {
        assert_eq!(gtk_helper_command_env(), [("GSK_RENDERER", "cairo")]);

        let mut cmd = Command::new("gtk4-dialog-helper");
        enforce_gtk_cpu_renderer_env(&mut cmd);
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs.iter().any(|(k, v)| {
            k.to_str() == Some("GSK_RENDERER") && v.and_then(|val| val.to_str()) == Some("cairo")
        }));
    }

    #[test]
    fn embedder_region_resizes_below_72px_and_98px_chrome() {
        let mut win =
            LinuxCpuChromeWindow::new(LinuxDisplayBackend::X11 { window_id: 7 }, 1024, 768)
                .unwrap();
        assert_eq!(win.content_bounds_px(false), (0, 72, 1024, 696));
        assert_eq!(win.content_bounds_px(true), (0, 106, 1024, 662));

        let layout = win.render(&sample_model(true)).unwrap();
        assert_eq!(layout.visible_tabs.len(), 1);
        assert_eq!(
            win.last_embedder_rect(),
            LinuxContentRect {
                x_px: 0,
                y_px: 106,
                width_px: 1024,
                height_px: 662,
            }
        );
        assert_eq!(&win.cairo_buffer()[..4], &[0xFF, 0xFF, 0xFF, 0xFF]);

        win.set_viewport_size(1920, 1080).unwrap();
        assert_eq!(win.content_bounds_px(false), (0, 72, 1920, 1008));
        assert_eq!(win.framebuffer_bytes(), 1920 * 72 * 4);
    }

    #[test]
    fn rejects_null_handles_and_invalid_geometry() {
        assert!(matches!(
            LinuxCpuChromeWindow::new(LinuxDisplayBackend::Wayland { wl_surface_ptr: 0 }, 800, 600),
            Err(UiError::WindowCreationFailed(_))
        ));
        assert!(matches!(
            LinuxCpuChromeWindow::new(LinuxDisplayBackend::X11 { window_id: 0 }, 800, 600),
            Err(UiError::WindowCreationFailed(_))
        ));
        assert!(matches!(
            LinuxCpuChromeWindow::new(LinuxDisplayBackend::X11 { window_id: 1 }, 800, 32),
            Err(UiError::InvalidGeometry(_))
        ));
    }
}
