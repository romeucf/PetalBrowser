//! Optional Slint CPU software-renderer fallback (`i-slint-renderer-software` only).
//!
//! Strictly uses [`MinimalSoftwareWindow`] with [`RepaintBufferType::ReusedBuffer`] and renders
//! into a CPU-only [`PremultipliedRgbaColor`] strip framebuffer sized to the 72 px / 98 px top
//! chrome strip (~540 KiB at `1920x72` RGBA). Zero GPU, `winit-skia`, `femtovg`, or `wgpu`
//! backends are permitted.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use petal_core::{ReloadMode, TabId, TabLifecycleState, ThreadAffinityGuard};
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{Color, ModelRc, PhysicalSize, SharedString, VecModel};

use crate::NativeWindowChrome;
use crate::model::{
    AudioState, CHROME_STRIP_HEIGHT_PX, CHROME_WITH_BOOKMARKS_HEIGHT_PX, ChromeViewModel,
    NativeSurfaceHandle, TabGroupId, UiCommand, UiError,
};
use crate::tab_strip::{TabStripLayout, VirtualizedTabStrip};

#[allow(missing_docs, clippy::all, clippy::pedantic)]
mod generated {
    slint::slint! {
        #[edition = "1.19"]
        export {
            PetalChromeWindow,
            SlintTabSlot,
            SlintGroupPill,
            SlintBookmarkTile,
        } from "ui/chrome.slint";
    }
}

use generated::{PetalChromeWindow, SlintBookmarkTile, SlintGroupPill, SlintTabSlot};

thread_local! {
    static LAST_CREATED_WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

#[derive(Default)]
struct SlintCpuPlatform;

impl Platform for SlintCpuPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        LAST_CREATED_WINDOW.with(|slot| {
            *slot.borrow_mut() = Some(window.clone());
        });
        Ok(window)
    }
}

fn ensure_slint_cpu_platform() {
    let _ = slint::platform::set_platform(Box::new(SlintCpuPlatform));
}

/// Optional Slint CPU-only [`NativeWindowChrome`] implementation backed by
/// [`MinimalSoftwareWindow`] (`i-slint-renderer-software`).
pub struct SlintCpuChrome {
    guard: ThreadAffinityGuard,
    surface_id: u64,
    width_px: u32,
    height_px: u32,
    is_fullscreen: bool,
    strip_height_px: u32,
    window: Rc<MinimalSoftwareWindow>,
    component: PetalChromeWindow,
    strip_buffer: Vec<PremultipliedRgbaColor>,
    commands: Rc<RefCell<VecDeque<UiCommand>>>,
}

impl std::fmt::Debug for SlintCpuChrome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlintCpuChrome")
            .field("surface_id", &self.surface_id)
            .field("width_px", &self.width_px)
            .field("height_px", &self.height_px)
            .field("strip_height_px", &self.strip_height_px)
            .field("framebuffer_bytes", &self.framebuffer_bytes_raw())
            .finish_non_exhaustive()
    }
}

impl SlintCpuChrome {
    /// Creates a new [`SlintCpuChrome`] bound to the current OS thread, backed by
    /// [`MinimalSoftwareWindow`] with [`RepaintBufferType::ReusedBuffer`].
    pub fn new(surface_id: u64, width_px: u32, height_px: u32) -> Result<Self, UiError> {
        if width_px == 0 || height_px < CHROME_STRIP_HEIGHT_PX {
            return Err(UiError::InvalidGeometry(format!(
                "viewport {width_px}x{height_px} must be >= 1x{CHROME_STRIP_HEIGHT_PX}"
            )));
        }

        let strip_height_px = CHROME_STRIP_HEIGHT_PX;
        let pixel_count = strip_pixel_count(width_px, strip_height_px)?;

        ensure_slint_cpu_platform();
        let component = PetalChromeWindow::new()
            .map_err(|err| UiError::WindowCreationFailed(err.to_string()))?;
        let window = LAST_CREATED_WINDOW
            .with(|slot| slot.borrow_mut().take())
            .ok_or_else(|| {
                UiError::BackendUnavailable(
                    "MinimalSoftwareWindow was not created by SlintCpuPlatform".to_owned(),
                )
            })?;

        window.set_size(PhysicalSize::new(width_px, strip_height_px));

        let commands = Rc::new(RefCell::new(VecDeque::new()));
        wire_callbacks(&component, &commands);

        Ok(Self {
            guard: ThreadAffinityGuard::current(),
            surface_id,
            width_px,
            height_px,
            is_fullscreen: false,
            strip_height_px,
            window,
            component,
            strip_buffer: vec![PremultipliedRgbaColor::default(); pixel_count],
            commands,
        })
    }

    /// Returns a read-only view of the CPU-rendered strip pixels.
    pub fn pixels(&self) -> &[PremultipliedRgbaColor] {
        self.guard.assert_same_thread();
        &self.strip_buffer
    }

    fn framebuffer_bytes_raw(&self) -> usize {
        self.strip_buffer.len() * std::mem::size_of::<PremultipliedRgbaColor>()
    }

    #[allow(clippy::cast_precision_loss)]
    fn sync_component(&mut self, model: &ChromeViewModel, layout: &TabStripLayout) {
        self.component.set_viewport_width(self.width_px as f32);
        self.component
            .set_viewport_height(self.strip_height_px as f32);
        self.component
            .set_show_bookmarks_bar(model.show_bookmarks_bar);
        self.component
            .set_showing_native_home(model.showing_native_home);
        self.component
            .set_show_bookmarks_view(model.native_home.show_bookmarks_view);
        self.component
            .set_address_bar_text(SharedString::from(model.address_bar_text.as_str()));
        self.component.set_can_go_back(model.can_go_back);
        self.component.set_can_go_forward(model.can_go_forward);
        self.component.set_is_loading(model.is_loading);
        self.component
            .set_home_search_query(SharedString::from(model.native_home.search_query.as_str()));

        let slots: Vec<SlintTabSlot> = layout
            .visible_tabs
            .iter()
            .map(|slot| {
                let title = model
                    .tabs
                    .get(slot.tab_index)
                    .map_or("", |t| t.title.as_str());
                SlintTabSlot {
                    tab_id: i32::try_from(slot.tab_id.get()).unwrap_or(i32::MAX),
                    x_px: slot.x_px as f32,
                    width_px: slot.width_px as f32,
                    title: SharedString::from(title),
                    is_pinned: slot.is_pinned,
                    is_active: slot.is_active,
                    is_playing_audio: slot.audio_state == AudioState::Playing,
                    is_muted: slot.audio_state == AudioState::Muted,
                    is_keep_active: slot.is_keep_active,
                    is_discarded: slot.lifecycle_state == TabLifecycleState::Discarded,
                }
            })
            .collect();
        self.component
            .set_visible_tabs(ModelRc::new(VecModel::from(slots)));

        let pills: Vec<SlintGroupPill> = layout
            .visible_group_pills
            .iter()
            .map(|pill| {
                let meta = model.groups.iter().find(|g| g.id == pill.group_id);
                let (label, color_rgb) =
                    meta.map_or(("", 0x3B_82_F6_u32), |g| (g.label.as_str(), g.color_rgb));
                SlintGroupPill {
                    group_id: i32::try_from(pill.group_id.0).unwrap_or(i32::MAX),
                    x_px: pill.x_px as f32,
                    width_px: pill.width_px as f32,
                    label: SharedString::from(label),
                    color_rgb: color_from_rgb(color_rgb),
                    tab_count: i32::try_from(pill.tab_count).unwrap_or(i32::MAX),
                    collapsed: pill.collapsed,
                }
            })
            .collect();
        self.component
            .set_visible_group_pills(ModelRc::new(VecModel::from(pills)));

        let tiles: Vec<SlintBookmarkTile> = model
            .native_home
            .pinned_tiles
            .iter()
            .map(|tile| SlintBookmarkTile {
                bookmark_id: i32::try_from(tile.id).unwrap_or(i32::MAX),
                title: SharedString::from(tile.title.as_str()),
                url: SharedString::from(tile.url.as_str()),
                accent: color_from_rgb(tile.accent_rgb),
            })
            .collect();
        self.component
            .set_pinned_tiles(ModelRc::new(VecModel::from(tiles)));
    }
}

impl NativeWindowChrome for SlintCpuChrome {
    fn surface_handle(&self) -> NativeSurfaceHandle {
        self.guard.assert_same_thread();
        NativeSurfaceHandle::HeadlessMock(self.surface_id)
    }

    fn backend_name(&self) -> &'static str {
        "slint-i-slint-renderer-software"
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

        let pixel_count = strip_pixel_count(width_px, self.strip_height_px)?;
        self.width_px = width_px;
        self.height_px = height_px;
        self.strip_buffer
            .resize(pixel_count, PremultipliedRgbaColor::default());
        self.window
            .set_size(PhysicalSize::new(width_px, self.strip_height_px));
        Ok(())
    }

    fn render(&mut self, model: &ChromeViewModel) -> Result<TabStripLayout, UiError> {
        self.guard.assert_same_thread();
        let target_strip_height = if model.show_bookmarks_bar {
            CHROME_WITH_BOOKMARKS_HEIGHT_PX
        } else {
            CHROME_STRIP_HEIGHT_PX
        };
        if target_strip_height != self.strip_height_px {
            let pixel_count = strip_pixel_count(self.width_px, target_strip_height)?;
            self.strip_height_px = target_strip_height;
            self.strip_buffer
                .resize(pixel_count, PremultipliedRgbaColor::default());
            self.window
                .set_size(PhysicalSize::new(self.width_px, self.strip_height_px));
        }

        let layout = VirtualizedTabStrip::compute_layout(
            self.width_px,
            model.scroll_offset_px,
            &model.tabs,
            &model.groups,
        );
        self.sync_component(model, &layout);

        self.window.request_redraw();
        let width_usize = self.width_px as usize;
        self.window.draw_if_needed(|renderer| {
            renderer.render(self.strip_buffer.as_mut_slice(), width_usize);
        });

        Ok(layout)
    }

    fn drain_commands(&mut self) -> Vec<UiCommand> {
        self.guard.assert_same_thread();
        self.commands.borrow_mut().drain(..).collect()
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
        self.framebuffer_bytes_raw()
    }
}

fn wire_callbacks(component: &PetalChromeWindow, commands: &Rc<RefCell<VecDeque<UiCommand>>>) {
    let q = commands.clone();
    component.on_new_tab(move || q.borrow_mut().push_back(UiCommand::NewTab));

    let q = commands.clone();
    component.on_select_tab(move |id| {
        if let Ok(raw) = u64::try_from(id) {
            q.borrow_mut()
                .push_back(UiCommand::SelectTab(TabId::new(raw)));
        }
    });

    let q = commands.clone();
    component.on_close_tab(move |id| {
        if let Ok(raw) = u64::try_from(id) {
            q.borrow_mut()
                .push_back(UiCommand::CloseTab(TabId::new(raw)));
        }
    });

    let q = commands.clone();
    component.on_toggle_pin(move |id| {
        if let Ok(raw) = u64::try_from(id) {
            q.borrow_mut()
                .push_back(UiCommand::TogglePin(TabId::new(raw)));
        }
    });

    let q = commands.clone();
    component.on_toggle_mute(move |id| {
        if let Ok(raw) = u64::try_from(id) {
            q.borrow_mut()
                .push_back(UiCommand::ToggleMute(TabId::new(raw)));
        }
    });

    let q = commands.clone();
    component.on_toggle_group_collapse(move |id| {
        if let Ok(raw) = u32::try_from(id) {
            q.borrow_mut()
                .push_back(UiCommand::ToggleGroupCollapse(TabGroupId(raw)));
        }
    });

    let q = commands.clone();
    component.on_go_back(move || q.borrow_mut().push_back(UiCommand::GoBack));

    let q = commands.clone();
    component.on_go_forward(move || q.borrow_mut().push_back(UiCommand::GoForward));

    let q = commands.clone();
    component.on_reload_page(move || {
        q.borrow_mut()
            .push_back(UiCommand::Reload(ReloadMode::Normal));
    });

    let q = commands.clone();
    component.on_navigate(move |url| {
        q.borrow_mut()
            .push_back(UiCommand::Navigate(url.to_string()));
    });

    let q = commands.clone();
    component.on_toggle_bookmarks_bar(move || {
        q.borrow_mut().push_back(UiCommand::ToggleBookmarksBar);
    });

    let q = commands.clone();
    component.on_open_bookmarks(move || q.borrow_mut().push_back(UiCommand::OpenBookmarks));
}

fn color_from_rgb(rgb: u32) -> Color {
    let r = u8::try_from((rgb >> 16) & 0xFF).unwrap_or(0);
    let g = u8::try_from((rgb >> 8) & 0xFF).unwrap_or(0);
    let b = u8::try_from(rgb & 0xFF).unwrap_or(0);
    Color::from_rgb_u8(r, g, b)
}

fn strip_pixel_count(width_px: u32, strip_height_px: u32) -> Result<usize, UiError> {
    (width_px as usize)
        .checked_mul(strip_height_px as usize)
        .ok_or_else(|| UiError::InvalidGeometry("strip framebuffer size overflow".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TabStripItem;

    fn sample_model(show_bookmarks_bar: bool) -> ChromeViewModel {
        ChromeViewModel {
            tabs: vec![
                TabStripItem {
                    id: TabId::new(1),
                    title: "Petal Home".to_owned(),
                    favicon_rgba_16x16: None,
                    group_id: None,
                    is_pinned: true,
                    is_active: true,
                    is_loading: false,
                    lifecycle_state: TabLifecycleState::Active,
                    audio_state: AudioState::Silent,
                    is_keep_active: true,
                },
                TabStripItem {
                    id: TabId::new(2),
                    title: "Docs".to_owned(),
                    favicon_rgba_16x16: None,
                    group_id: None,
                    is_pinned: false,
                    is_active: false,
                    is_loading: false,
                    lifecycle_state: TabLifecycleState::Active,
                    audio_state: AudioState::Playing,
                    is_keep_active: false,
                },
            ],
            address_bar_text: "https://petal.invalid".to_owned(),
            show_bookmarks_bar,
            showing_native_home: true,
            ..ChromeViewModel::default()
        }
    }

    #[test]
    fn slint_cpu_renders_1920x72_strip_into_540kib_cpu_buffer() {
        let mut chrome = SlintCpuChrome::new(42, 1920, 1080).expect("create SlintCpuChrome");
        assert!(chrome.uses_cpu_rendering_only());
        assert_eq!(chrome.backend_name(), "slint-i-slint-renderer-software");
        assert_eq!(
            chrome.surface_handle(),
            NativeSurfaceHandle::HeadlessMock(42)
        );
        assert_eq!(chrome.framebuffer_bytes(), 1920 * 72 * 4);
        assert_eq!(chrome.content_bounds_px(false), (0, 72, 1920, 1008));
        assert_eq!(chrome.content_bounds_px(true), (0, 106, 1920, 974));

        let layout = chrome
            .render(&sample_model(false))
            .expect("render 72px strip");
        assert_eq!(layout.visible_tabs.len(), 2);
        assert!(chrome.pixels().iter().any(|p| p.alpha > 0));

        // Toggling bookmarks bar resizes strip buffer to 106px height.
        chrome
            .render(&sample_model(true))
            .expect("render 106px strip");
        assert_eq!(chrome.framebuffer_bytes(), 1920 * 106 * 4);
        assert!(chrome.drain_commands().is_empty());
    }
}
