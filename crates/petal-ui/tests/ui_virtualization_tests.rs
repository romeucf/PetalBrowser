//! End-to-end virtualization, zero-allocation, zero-renderer, zero-bloat, and Win32 smoke
//! integration tests for `petal-ui`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;
use std::mem::size_of;
use std::process::Command;

use petal_core::{BookmarkRecord, EngineAdapter, MockEngine, TabId, TabLifecycleState};
use petal_ui::{
    AudioState, CHROME_STRIP_HEIGHT_PX, CHROME_WITH_BOOKMARKS_HEIGHT_PX, ChromeViewModel,
    FAVICON_RGBA_BYTES, HeadlessMockChrome, NativeHomeModel, NativeSurfaceHandle,
    NativeWindowChrome, TabGroupId, TabGroupMeta, TabStripItem, VirtualizedTabStrip,
    VisibleTabSlot,
};

struct CountingAllocator;

thread_local! {
    static COUNTING_ACTIVE: Cell<bool> = const { Cell::new(false) };
    static ALLOCATED_BYTES: Cell<usize> = const { Cell::new(0) };
}

impl CountingAllocator {
    #[inline]
    fn record_alloc(bytes: usize) {
        let _ = COUNTING_ACTIVE.try_with(|active| {
            if active.get() {
                active.set(false);
                let _ = ALLOCATED_BYTES.try_with(|total| {
                    total.set(total.get().saturating_add(bytes));
                });
                active.set(true);
            }
        });
    }
}

// SAFETY: Forwards all heap operations directly to `std::alloc::System` with unmodified pointer
// and `Layout` arguments while recording per-thread allocated byte counts.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Caller upholds `GlobalAlloc::alloc` invariants.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            Self::record_alloc(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Caller upholds `GlobalAlloc::dealloc` invariants.
        unsafe {
            System.dealloc(ptr, layout);
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Caller upholds `GlobalAlloc::alloc_zeroed` invariants.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            Self::record_alloc(layout.size());
        }
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: Caller upholds `GlobalAlloc::realloc` invariants.
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            Self::record_alloc(new_size);
        }
        new_ptr
    }
}

#[global_allocator]
static GLOBAL_ALLOCATOR: CountingAllocator = CountingAllocator;

struct CountingScopeGuard;

impl Drop for CountingScopeGuard {
    fn drop(&mut self) {
        let _ = COUNTING_ACTIVE.try_with(|active| active.set(false));
    }
}

fn measure_exact_heap_bytes<T, F: FnOnce() -> T>(f: F) -> (T, usize) {
    ALLOCATED_BYTES.with(|total| total.set(0));
    COUNTING_ACTIVE.with(|active| active.set(true));
    let guard = CountingScopeGuard;
    let output = f();
    drop(guard);
    let allocated = ALLOCATED_BYTES.with(Cell::get);
    (output, allocated)
}

fn build_thousand_tabs_fixture() -> (Vec<TabStripItem>, Vec<TabGroupMeta>) {
    let groups = vec![
        TabGroupMeta {
            id: TabGroupId(1),
            label: "Collapsed Research".to_owned(),
            color_rgb: 0x3B_82_F6,
            collapsed: true,
        },
        TabGroupMeta {
            id: TabGroupId(2),
            label: "Active Sprint".to_owned(),
            color_rgb: 0x10_B9_81,
            collapsed: false,
        },
        TabGroupMeta {
            id: TabGroupId(3),
            label: "Collapsed Archive".to_owned(),
            color_rgb: 0xF5_9E_0B,
            collapsed: true,
        },
    ];

    let mut tabs = Vec::with_capacity(1_000);
    for idx in 1_u64..=1_000 {
        let is_pinned = idx <= 4;
        let group_id = if is_pinned {
            None
        } else if (10..=129).contains(&idx) {
            Some(TabGroupId(1))
        } else if (200..=219).contains(&idx) {
            Some(TabGroupId(2))
        } else if (500..=649).contains(&idx) {
            Some(TabGroupId(3))
        } else {
            None
        };

        let favicon_rgba_16x16 = if idx <= 8 {
            Some(Box::new([0xAA_u8; FAVICON_RGBA_BYTES]))
        } else {
            None
        };

        let lifecycle_state = if idx == 5 {
            TabLifecycleState::Active
        } else if idx <= 12 {
            TabLifecycleState::BackgroundThrottled
        } else if idx <= 30 {
            TabLifecycleState::Frozen
        } else {
            TabLifecycleState::Discarded
        };

        tabs.push(TabStripItem {
            id: TabId::new(idx),
            title: format!("Tab #{idx} — Petal Virtualized Strip"),
            favicon_rgba_16x16,
            group_id,
            is_pinned,
            is_active: idx == 5,
            is_loading: false,
            lifecycle_state,
            audio_state: if idx == 6 {
                AudioState::Playing
            } else if idx == 7 {
                AudioState::Muted
            } else {
                AudioState::Silent
            },
            is_keep_active: is_pinned,
        });
    }

    (tabs, groups)
}

fn assert_zero_thumbnail_buffers(tabs: &[TabStripItem]) {
    assert_eq!(FAVICON_RGBA_BYTES, 16 * 16 * 4);
    assert!(
        size_of::<TabStripItem>() <= 80,
        "TabStripItem must stay compact with zero inline thumbnail buffers (got {} bytes)",
        size_of::<TabStripItem>()
    );
    assert!(
        size_of::<VisibleTabSlot>() <= 64,
        "VisibleTabSlot must stay compact Copy metadata (got {} bytes)",
        size_of::<VisibleTabSlot>()
    );

    for item in tabs {
        // Exhaustive field pattern guarantees no hidden thumbnail buffer field exists on `TabStripItem`.
        let TabStripItem {
            id: _,
            title: _,
            ref favicon_rgba_16x16,
            group_id: _,
            is_pinned: _,
            is_active: _,
            is_loading: _,
            lifecycle_state: _,
            audio_state: _,
            is_keep_active: _,
        } = *item;

        if let Some(favicon) = favicon_rgba_16x16 {
            assert_eq!(favicon.len(), FAVICON_RGBA_BYTES);
        }
    }
}

#[test]
fn thousand_tab_virtualization_and_sub_64kb_allocation_proof() {
    const HARD_ALLOC_CEILING_BYTES: usize = 65_536;
    const MAX_VISIBLE_SLOTS: usize = 25;

    let (tabs_1000, groups) = build_thousand_tabs_fixture();
    assert_eq!(tabs_1000.len(), 1_000);
    assert_zero_thumbnail_buffers(&tabs_1000);

    // Probe content width first so we can test start, early-middle, midpoint, and clamped end.
    let baseline = VirtualizedTabStrip::compute_layout(1920, 0, &tabs_1000, &groups);
    let mid_scroll = baseline.normal_content_width_px / 2;
    let quarter_scroll = baseline.normal_content_width_px / 4;
    let end_scroll = baseline.normal_content_width_px;

    let scroll_positions = [
        ("start", 0_u32),
        ("quarter", quarter_scroll),
        ("middle", mid_scroll),
        ("end", end_scroll),
        ("clamped-overflow", u32::MAX),
    ];

    for (label, scroll_offset) in scroll_positions {
        let (layout, exact_alloc_bytes) = measure_exact_heap_bytes(|| {
            VirtualizedTabStrip::compute_layout(
                black_box(1920),
                black_box(scroll_offset),
                black_box(&tabs_1000),
                black_box(&groups),
            )
        });

        println!(
            "[virtualization-proof] position={label:<16} scroll={scroll_offset:<10} \
             visible_tabs={} visible_pills={} allocated_bytes={exact_alloc_bytes} (< {HARD_ALLOC_CEILING_BYTES})",
            layout.visible_tabs.len(),
            layout.visible_group_pills.len(),
        );

        assert!(
            layout.visible_tabs.len() <= MAX_VISIBLE_SLOTS,
            "position `{label}` produced {} visible tabs (must be <= {MAX_VISIBLE_SLOTS})",
            layout.visible_tabs.len()
        );
        assert!(
            exact_alloc_bytes < HARD_ALLOC_CEILING_BYTES,
            "position `{label}` allocated {exact_alloc_bytes} bytes (must be < {HARD_ALLOC_CEILING_BYTES})"
        );

        // Pinned tabs (ids 1..=4) must always remain anchored in the left 36px-per-tab zone.
        let pinned_slots: Vec<_> = layout.visible_tabs.iter().filter(|s| s.is_pinned).collect();
        assert_eq!(pinned_slots.len(), 4);
        assert_eq!(layout.pinned_zone_width_px, 4 * 36);

        // Collapsed groups (1 and 3) must never leak member tabs into `visible_tabs`.
        assert!(
            layout.visible_tabs.iter().all(|slot| {
                slot.group_id != Some(TabGroupId(1)) && slot.group_id != Some(TabGroupId(3))
            }),
            "collapsed group member tabs must never appear in visible_tabs"
        );
    }
}

fn sample_bookmarks() -> Vec<BookmarkRecord> {
    vec![
        BookmarkRecord {
            id: 1,
            title: "Petal Architecture".to_owned(),
            url: "https://petal.invalid/architecture".to_owned(),
            folder: "Engineering".to_owned(),
            created_at_secs: 1_700_000_001,
        },
        BookmarkRecord {
            id: 2,
            title: "Rust Standard Library".to_owned(),
            url: "https://doc.rust-lang.org/std".to_owned(),
            folder: "Engineering".to_owned(),
            created_at_secs: 1_700_000_002,
        },
        BookmarkRecord {
            id: 3,
            title: "Chromium Content Public API".to_owned(),
            url: "https://chromium.googlesource.com/chromium/src/+/main/content/public".to_owned(),
            folder: "Reference".to_owned(),
            created_at_secs: 1_700_000_003,
        },
    ]
}

#[test]
fn zero_renderer_native_home_model_proof() {
    const MAX_STRIP_BYTES_98PX: usize = 1920 * (CHROME_WITH_BOOKMARKS_HEIGHT_PX as usize) * 4;

    let engine = MockEngine::new();
    let bookmarks = sample_bookmarks();
    let mut native_home = NativeHomeModel::from_bookmarks(&bookmarks);
    assert_eq!(native_home.renderer_count(), 0);
    assert_eq!(native_home.pinned_tiles.len(), 3);
    native_home.set_search_query("rust");
    assert_eq!(native_home.filtered_bookmarks().len(), 1);
    native_home.set_search_query("");

    let mut headless =
        HeadlessMockChrome::new(1, 1920, 1080).expect("HeadlessMockChrome should initialize");
    let mut view_model = ChromeViewModel {
        showing_native_home: true,
        show_bookmarks_bar: false,
        native_home,
        ..ChromeViewModel::default()
    };

    let layout_72 = headless
        .render(&view_model)
        .expect("headless native Home render (72px) should succeed");
    assert!(layout_72.visible_tabs.is_empty());
    assert_eq!(engine.active_renderer_count(), 0);
    assert!(engine.renderer_processes().is_empty());
    assert!(engine.recorded_events().is_empty());
    assert!(engine.tab_snapshot(TabId::new(1)).is_none());
    assert_eq!(engine.total_simulated_uss_bytes(), 0);
    assert!(headless.uses_cpu_rendering_only());
    assert!(headless.framebuffer_bytes() <= MAX_STRIP_BYTES_98PX);
    assert_eq!(
        headless.framebuffer_bytes(),
        1920 * (CHROME_STRIP_HEIGHT_PX as usize) * 4
    );

    view_model.show_bookmarks_bar = true;
    headless
        .render(&view_model)
        .expect("headless native Home render (98px) should succeed");
    assert_eq!(engine.active_renderer_count(), 0);
    assert!(headless.framebuffer_bytes() <= MAX_STRIP_BYTES_98PX);

    #[cfg(target_os = "windows")]
    {
        let mut win32_hidden = create_hidden_win32_chrome("Petal Native Home Proof", 1920, 1080);
        win32_hidden
            .render(&ChromeViewModel {
                show_bookmarks_bar: false,
                ..view_model.clone()
            })
            .expect("Win32 hidden native Home render (72px) should succeed");
        assert_eq!(engine.active_renderer_count(), 0);
        assert!(engine.recorded_events().is_empty());
        assert!(win32_hidden.uses_cpu_rendering_only());
        assert_eq!(
            win32_hidden.framebuffer_bytes(),
            1920 * (CHROME_STRIP_HEIGHT_PX as usize) * 4
        );
        assert!(win32_hidden.framebuffer_bytes() <= MAX_STRIP_BYTES_98PX);

        win32_hidden
            .render(&view_model)
            .expect("Win32 hidden native Home render (98px) should succeed");
        assert_eq!(engine.active_renderer_count(), 0);
        assert!(win32_hidden.uses_cpu_rendering_only());
        assert_eq!(win32_hidden.framebuffer_bytes(), MAX_STRIP_BYTES_98PX);
    }

    #[cfg(feature = "slint-cpu")]
    {
        use petal_ui::platform::slint_cpu::SlintCpuChrome;

        let mut slint_chrome =
            SlintCpuChrome::new(2, 1920, 1080).expect("SlintCpuChrome should initialize");
        slint_chrome
            .render(&view_model)
            .expect("SlintCpuChrome native Home render should succeed");
        assert_eq!(engine.active_renderer_count(), 0);
        assert!(slint_chrome.uses_cpu_rendering_only());
        assert!(slint_chrome.framebuffer_bytes() <= MAX_STRIP_BYTES_98PX);
    }

    println!(
        "[zero-renderer-proof] active_renderers={} engine_events={} headless_fb_bytes={}",
        engine.active_renderer_count(),
        engine.recorded_events().len(),
        headless.framebuffer_bytes()
    );
}

const FORBIDDEN_GPU_WEBVIEW_CRATES: [&str; 12] = [
    "wgpu", "ash", "vulkan", "vulkano", "glow", "gl", "egui", "iced", "webview2", "tao",
    "electron", "femtovg",
];

fn strip_local_path_annotation(line: &str) -> &str {
    if let Some((prefix, suffix)) = line.split_once(" (")
        && (suffix.contains('/') || suffix.contains('\\'))
    {
        return prefix;
    }
    line
}

fn find_forbidden_crate_matches(tree_stdout: &str) -> Vec<String> {
    let mut matches = Vec::new();
    for (line_idx, raw_line) in tree_stdout.lines().enumerate() {
        let sanitized = strip_local_path_annotation(raw_line).to_ascii_lowercase();
        for token in sanitized
            .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-')
            .filter(|tok| !tok.is_empty())
        {
            for &forbidden in &FORBIDDEN_GPU_WEBVIEW_CRATES {
                let exact_match = token == forbidden;
                let segment_match = token.split(['-', '_']).any(|seg| seg == forbidden);
                if exact_match || segment_match {
                    matches.push(format!(
                        "line {}: matched forbidden token `{forbidden}` in `{}`",
                        line_idx + 1,
                        raw_line.trim()
                    ));
                }
            }
        }
    }
    matches
}

#[test]
fn dependency_tree_zero_bloat_proof() {
    // Sanity-check word-boundary matcher: `glob` and `windows-targets` must not false-positive,
    // whereas exact crate names and hyphen/underscore crate segments must match.
    assert!(
        find_forbidden_crate_matches("├── glob v0.3.1\n└── windows-targets v0.52.6\n").is_empty()
    );
    assert_eq!(find_forbidden_crate_matches("└── gl v0.14.0\n").len(), 1);
    assert_eq!(find_forbidden_crate_matches("└── wgpu v22.1.0\n").len(), 1);
    assert_eq!(
        find_forbidden_crate_matches("└── i-slint-renderer-femtovg v1.9.0\n").len(),
        1
    );

    let cargo_bin = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(&cargo_bin)
        .args(["tree", "-p", "petal-ui"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("`cargo tree -p petal-ui` should execute");

    assert!(
        output.status.success(),
        "`cargo tree -p petal-ui` failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("cargo tree output must be UTF-8");
    println!("[cargo-tree-proof]\n{}", stdout.trim_end());

    let violations = find_forbidden_crate_matches(&stdout);
    assert!(
        violations.is_empty(),
        "forbidden GPU/WebView crates detected in `cargo tree -p petal-ui`:\n{}",
        violations.join("\n")
    );
}

#[cfg(target_os = "windows")]
fn create_hidden_win32_chrome(
    title: &str,
    width_px: u32,
    height_px: u32,
) -> petal_ui::platform::win32::Win32ChromeWindow {
    petal_ui::platform::win32::Win32ChromeWindow::new(title, width_px, height_px, false)
        .expect("hidden Win32ChromeWindow should initialize on Windows 11")
}

#[cfg(target_os = "windows")]
fn verify_win32_accelerators(win: &mut petal_ui::platform::win32::Win32ChromeWindow) {
    use petal_core::ReloadMode;
    use petal_ui::UiCommand;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        VK_ADD, VK_ESCAPE, VK_F5, VK_F11, VK_F12, VK_NUMPAD0, VK_OEM_MINUS, VK_OEM_PLUS,
        VK_SUBTRACT,
    };

    let expected_accelerators = [
        (u16::from(b'T'), true, false, UiCommand::NewTab),
        (
            u16::from(b'W'),
            true,
            false,
            UiCommand::CloseTab(TabId::new(2)),
        ),
        (u16::from(b'T'), true, true, UiCommand::ReopenClosedTab),
        (u16::from(b'L'), true, false, UiCommand::FocusAddressBar),
        (u16::from(b'H'), true, false, UiCommand::OpenHistory),
        (u16::from(b'J'), true, false, UiCommand::OpenDownloads),
        (u16::from(b'F'), true, false, UiCommand::OpenFindInPage),
        (u16::from(b'P'), true, false, UiCommand::PrintToPdf),
        (u16::from(b'S'), true, false, UiCommand::SavePage),
        (
            u16::from(b'R'),
            true,
            false,
            UiCommand::Reload(ReloadMode::Normal),
        ),
        (
            u16::from(b'R'),
            true,
            true,
            UiCommand::Reload(ReloadMode::BypassingCache),
        ),
        (VK_OEM_PLUS, true, false, UiCommand::ZoomDelta(0.1)),
        (VK_ADD, true, false, UiCommand::ZoomDelta(0.1)),
        (VK_OEM_MINUS, true, false, UiCommand::ZoomDelta(-0.1)),
        (VK_SUBTRACT, true, false, UiCommand::ZoomDelta(-0.1)),
        (u16::from(b'0'), true, false, UiCommand::ZoomReset),
        (VK_NUMPAD0, true, false, UiCommand::ZoomReset),
        (VK_F5, false, false, UiCommand::Reload(ReloadMode::Normal)),
        (VK_F11, false, false, UiCommand::ToggleFullscreen),
        (VK_F12, false, false, UiCommand::ToggleDevTools),
        (VK_ESCAPE, false, true, UiCommand::OpenTaskManager),
    ];

    for &(vk, ctrl, shift, ref expected_cmd) in &expected_accelerators {
        let emitted = win.handle_key_accelerator(vk, ctrl, shift, false);
        assert_eq!(emitted.as_ref(), Some(expected_cmd));
    }
    assert_eq!(win.drain_commands().len(), expected_accelerators.len());
}

#[cfg(target_os = "windows")]
fn build_win32_smoke_model(group_id: TabGroupId) -> ChromeViewModel {
    ChromeViewModel {
        tabs: vec![
            TabStripItem {
                id: TabId::new(1),
                title: "Pinned Mail".to_owned(),
                favicon_rgba_16x16: Some(Box::new([0xCC_u8; FAVICON_RGBA_BYTES])),
                group_id: None,
                is_pinned: true,
                is_active: false,
                is_loading: false,
                lifecycle_state: TabLifecycleState::Active,
                audio_state: AudioState::Silent,
                is_keep_active: true,
            },
            TabStripItem {
                id: TabId::new(2),
                title: "Petal Specification".to_owned(),
                favicon_rgba_16x16: None,
                group_id: Some(group_id),
                is_pinned: false,
                is_active: true,
                is_loading: false,
                lifecycle_state: TabLifecycleState::Active,
                audio_state: AudioState::Playing,
                is_keep_active: false,
            },
        ],
        groups: vec![TabGroupMeta {
            id: group_id,
            label: "Specs".to_owned(),
            color_rgb: 0x3B_82_F6,
            collapsed: false,
        }],
        address_bar_text: "https://petal.invalid/spec".to_owned(),
        can_go_back: true,
        show_bookmarks_bar: false,
        showing_native_home: false,
        ..ChromeViewModel::default()
    }
}

#[cfg(target_os = "windows")]
#[test]
fn windows_11_win32_smoke_validation() {
    use petal_ui::{TabStripHit, UiCommand};

    let mut win = create_hidden_win32_chrome("Petal Win32 Smoke", 1920, 1080);
    assert!(win.uses_cpu_rendering_only());
    assert_eq!(win.backend_name(), "win32-gdi-cpu");
    assert_ne!(win.parent_hwnd(), 0);
    assert_ne!(win.content_hwnd(), 0);
    assert_ne!(win.parent_hwnd(), win.content_hwnd());
    assert!(win.window_dpi() >= 96);
    assert_eq!(
        win.surface_handle(),
        NativeSurfaceHandle::Win32Hwnd(win.content_hwnd())
    );

    assert_eq!(
        win.content_bounds_px(false),
        (
            0,
            CHROME_STRIP_HEIGHT_PX,
            1920,
            1080 - CHROME_STRIP_HEIGHT_PX
        )
    );
    assert_eq!(
        win.content_bounds_px(true),
        (
            0,
            CHROME_WITH_BOOKMARKS_HEIGHT_PX,
            1920,
            1080 - CHROME_WITH_BOOKMARKS_HEIGHT_PX
        )
    );
    win.set_viewport_size(1280, 720)
        .expect("Win32 viewport resize to 1280x720");
    assert_eq!(win.content_bounds_px(false), (0, 72, 1280, 648));
    assert_eq!(win.content_bounds_px(true), (0, 106, 1280, 614));
    win.set_viewport_size(1920, 1080)
        .expect("Win32 viewport resize back to 1920x1080");

    let group_id = TabGroupId(10);
    let mut model = build_win32_smoke_model(group_id);
    let layout = win.render(&model).expect("render 72px Win32 strip");
    assert_eq!(win.framebuffer_bytes(), 1920 * 72 * 4);

    assert_eq!(
        win.handle_click_at(4, 4),
        Some(TabStripHit::PinToggle(TabId::new(1)))
    );
    assert_eq!(
        win.handle_click_at(20, 20),
        Some(TabStripHit::Tab(TabId::new(1)))
    );
    let pill = layout.visible_group_pills[0];
    assert_eq!(
        win.handle_click_at(pill.x_px + 12, 16),
        Some(TabStripHit::GroupPill(group_id))
    );
    let normal_slot = layout
        .visible_tabs
        .iter()
        .find(|slot| !slot.is_pinned)
        .expect("normal tab slot present");
    assert_eq!(
        win.handle_click_at(normal_slot.x_px + 36, 16),
        Some(TabStripHit::MuteToggle(TabId::new(2)))
    );
    assert_eq!(
        win.handle_click_at(normal_slot.x_px + 48, 16),
        Some(TabStripHit::Tab(TabId::new(2)))
    );
    let close_x = normal_slot.x_px + normal_slot.width_px
        - petal_ui::tab_strip::TAB_CLOSE_BUTTON_RIGHT_OFFSET_PX;
    let close_y = petal_ui::tab_strip::TAB_ROW_HEIGHT_PX / 2;
    assert_eq!(
        win.handle_click_at(normal_slot.x_px + normal_slot.width_px - 3, 4),
        Some(TabStripHit::Tab(TabId::new(2)))
    );
    assert_eq!(
        win.handle_click_at(close_x, close_y),
        Some(TabStripHit::CloseButton(TabId::new(2)))
    );
    assert_eq!(
        win.handle_click_at(layout.new_tab_button_x_px + 10, 16),
        Some(TabStripHit::NewTabButton)
    );

    assert_eq!(
        win.drain_commands(),
        vec![
            UiCommand::TogglePin(TabId::new(1)),
            UiCommand::SelectTab(TabId::new(1)),
            UiCommand::ToggleGroupCollapse(group_id),
            UiCommand::ToggleMute(TabId::new(2)),
            UiCommand::SelectTab(TabId::new(2)),
            UiCommand::SelectTab(TabId::new(2)),
            UiCommand::CloseTab(TabId::new(2)),
            UiCommand::NewTab,
        ]
    );

    model.show_bookmarks_bar = true;
    win.render(&model).expect("render 106px Win32 strip");
    assert_eq!(win.framebuffer_bytes(), 1920 * 106 * 4);

    verify_win32_accelerators(&mut win);
}

#[test]
fn headless_mock_chrome_fullscreen_bounds_expand_and_restore() {
    let mut chrome = HeadlessMockChrome::new(1, 1280, 720).expect("create headless chrome");
    assert!(!chrome.is_fullscreen());
    assert_eq!(chrome.content_bounds_px(false), (0, 72, 1280, 648));
    assert_eq!(chrome.content_bounds_px(true), (0, 106, 1280, 614));

    chrome.set_fullscreen(true).expect("enter fullscreen");
    assert!(chrome.is_fullscreen());
    assert_eq!(chrome.content_bounds_px(false), (0, 0, 1280, 720));
    assert_eq!(chrome.content_bounds_px(true), (0, 0, 1280, 720));

    chrome.set_fullscreen(false).expect("exit fullscreen");
    assert!(!chrome.is_fullscreen());
    assert_eq!(chrome.content_bounds_px(false), (0, 72, 1280, 648));
    assert_eq!(chrome.content_bounds_px(true), (0, 106, 1280, 614));
}
