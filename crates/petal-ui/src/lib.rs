//! Thin OS-native, CPU-rendered browser chrome for Petal Browser.
//!
//! Enforces the 2–6 MB USS chrome budget, `1920x72` (~540 KiB) CPU-only strip framebuffer,
//! zero redundant GPU/`WebView` contexts, and zero-renderer native Home/Bookmarks surfaces.

pub mod accessibility;
pub mod canvas;
pub mod focus;
pub mod history_layout;
pub mod history_state;
pub mod home_layout;
pub mod icons;
pub mod import_layout;
pub mod model;
pub mod motion;
pub mod native_home;
pub mod ntp_state;
pub mod platform;
pub mod tab_strip;
pub mod task_manager;
pub mod theme;

use std::collections::VecDeque;

use petal_core::ThreadAffinityGuard;

pub use model::{
    AudioState, BOOKMARKS_BAR_HEIGHT_PX, CHROME_STRIP_HEIGHT_PX, CHROME_WITH_BOOKMARKS_HEIGHT_PX,
    ChromeViewModel, DownloadAction, DownloadClearScope, FAVICON_RGBA_BYTES, GROUP_PILL_WIDTH_PX,
    MAX_TAB_WIDTH_PX, MIN_TAB_WIDTH_PX, NativeSurfaceHandle, OmniboxPopupItem, OmniboxPopupKind,
    PINNED_TAB_WIDTH_PX, PasswordPromptModel, TabGroupId, TabGroupMeta, TabStripItem, UiCommand,
    UiError,
};
pub use native_home::{
    BookmarkTile, BookmarkTreeNode, BrowserKind, ClosedTabViewItem, DetectedBrowserItem,
    DownloadViewItem, DownloadViewStatus, DownloadsFeedback, HistoryViewItem, ImportFeedback,
    ImportStatusTone, NativeHomeModel, SavedPasswordViewItem,
};
pub use ntp_state::{
    AmbientPreset, HistoryVisitInput, MAX_MOST_VISITED_TILES, MAX_SPEED_DIAL_TILES,
    META_KEY_NTP_DISMISSED_SITES, META_KEY_NTP_PREFS, META_KEY_NTP_SHORTCUTS, MostVisitedSite,
    NewTabBackground, NewTabPrefs, NewTabState, RemovedShortcutUndo, SpeedDialShortcut,
    WallpaperTexture, compute_most_visited, normalize_shortcut_url,
};
pub use tab_strip::{
    TabStripHit, TabStripLayout, VirtualizedTabStrip, VisibleGroupPill, VisibleTabSlot,
};

/// Contract implemented by all OS-native CPU-rendered browser chrome backends.
pub trait NativeWindowChrome {
    /// Returns the underlying OS-native surface handle (or headless mock handle).
    fn surface_handle(&self) -> NativeSurfaceHandle;

    /// Returns the active CPU-rendering backend identifier (e.g., `"win32-gdi-d2d"`).
    fn backend_name(&self) -> &'static str;

    /// Returns `true` when this chrome surface owns zero GPU, `wgpu`, `Vulkan`, `OpenGL`,
    /// or `WebView` contexts.
    fn uses_cpu_rendering_only(&self) -> bool;

    /// Resizes the chrome viewport in physical/logical pixels.
    fn set_viewport_size(&mut self, width_px: u32, height_px: u32) -> Result<(), UiError>;

    /// Renders a single frame of the top chrome strip and returns the computed virtualized
    /// tab strip layout.
    fn render(&mut self, model: &ChromeViewModel) -> Result<TabStripLayout, UiError>;

    /// Drains all queued user-initiated [`UiCommand`] events since the previous call.
    fn drain_commands(&mut self) -> Vec<UiCommand>;

    /// Route `WebContents` focus events into the native focus ring.
    fn handle_engine_event(&mut self, event: &petal_core::EngineEvent) {
        if let petal_core::EngineEvent::ChromeFocusRequested { tab, reverse } = *event {
            self.handle_web_focus_request(tab, reverse);
        }
    }

    /// Restore native focus when the active page yields keyboard focus.
    fn handle_web_focus_request(&mut self, _tab: petal_core::TabId, _reverse: Option<bool>) {}

    /// Returns `(x, y, width, height)` in pixels for the child Chromium `WebContents` embedder
    /// container positioned directly below the 72 px or 98 px chrome strip (or `(0, 0, width, height)` in full-screen mode).
    fn content_bounds_px(&self, show_bookmarks_bar: bool) -> (u32, u32, u32, u32);

    /// Sets whether the window is in borderless full-screen mode (hiding browser chrome).
    fn set_fullscreen(&mut self, _fullscreen: bool) -> Result<(), UiError> {
        Ok(())
    }

    /// Returns `true` when the window is currently in full-screen mode.
    fn is_fullscreen(&self) -> bool {
        false
    }

    /// Returns the backing CPU framebuffer size in bytes for the top chrome strip.
    fn framebuffer_bytes(&self) -> usize;
}

/// Deterministic headless CPU-only [`NativeWindowChrome`] implementation for offline tests
/// and CI verification.
#[derive(Debug)]
pub struct HeadlessMockChrome {
    guard: ThreadAffinityGuard,
    surface_id: u64,
    width_px: u32,
    height_px: u32,
    is_fullscreen: bool,
    strip_framebuffer: Vec<u8>,
    commands: VecDeque<UiCommand>,
    last_layout: Option<TabStripLayout>,
}

impl HeadlessMockChrome {
    /// Creates a new [`HeadlessMockChrome`] bound to the current OS thread.
    pub fn new(surface_id: u64, width_px: u32, height_px: u32) -> Result<Self, UiError> {
        if width_px == 0 || height_px < CHROME_STRIP_HEIGHT_PX {
            return Err(UiError::InvalidGeometry(format!(
                "viewport {width_px}x{height_px} must be >= 1x{CHROME_STRIP_HEIGHT_PX}"
            )));
        }

        let strip_bytes = strip_framebuffer_len(width_px)?;
        Ok(Self {
            guard: ThreadAffinityGuard::current(),
            surface_id,
            width_px,
            height_px,
            is_fullscreen: false,
            strip_framebuffer: vec![0_u8; strip_bytes],
            commands: VecDeque::new(),
            last_layout: None,
        })
    }

    /// Enqueues a synthetic [`UiCommand`] for deterministic test assertions.
    pub fn push_command(&mut self, command: UiCommand) {
        self.guard.assert_same_thread();
        self.commands.push_back(command);
    }

    /// Returns the most recently rendered [`TabStripLayout`], if any.
    pub fn last_layout(&self) -> Option<&TabStripLayout> {
        self.guard.assert_same_thread();
        self.last_layout.as_ref()
    }
}

impl NativeWindowChrome for HeadlessMockChrome {
    fn surface_handle(&self) -> NativeSurfaceHandle {
        self.guard.assert_same_thread();
        NativeSurfaceHandle::HeadlessMock(self.surface_id)
    }

    fn backend_name(&self) -> &'static str {
        "headless-mock-cpu"
    }

    fn uses_cpu_rendering_only(&self) -> bool {
        true
    }

    fn set_viewport_size(&mut self, width_px: u32, height_px: u32) -> Result<(), UiError> {
        self.guard.assert_same_thread();
        if width_px == 0 || height_px < CHROME_STRIP_HEIGHT_PX {
            return Err(UiError::InvalidGeometry(format!(
                "viewport {width_px}x{height_px} must be >= 1x{CHROME_STRIP_HEIGHT_PX}"
            )));
        }

        let strip_bytes = strip_framebuffer_len(width_px)?;
        self.width_px = width_px;
        self.height_px = height_px;
        self.strip_framebuffer.resize(strip_bytes, 0);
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
        self.last_layout = Some(layout.clone());
        Ok(layout)
    }

    fn drain_commands(&mut self) -> Vec<UiCommand> {
        self.guard.assert_same_thread();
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
        Ok(())
    }

    fn is_fullscreen(&self) -> bool {
        self.guard.assert_same_thread();
        self.is_fullscreen
    }

    fn framebuffer_bytes(&self) -> usize {
        self.guard.assert_same_thread();
        self.strip_framebuffer.len()
    }
}

fn strip_framebuffer_len(width_px: u32) -> Result<usize, UiError> {
    (width_px as usize)
        .checked_mul(CHROME_STRIP_HEIGHT_PX as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| UiError::InvalidGeometry("strip framebuffer size overflow".to_owned()))
}
