//! Native keyboard and lazy platform accessibility acceptance tests.

use petal_ui::accessibility::LazyAccessibilityBridge;
use petal_ui::focus::{FocusKey, FocusMove, FocusRing, FocusTarget};

#[test]
fn dormant_startup_and_native_home_traversal() {
    let accessibility = LazyAccessibilityBridge::default();
    let mut ring = FocusRing::default();
    assert!(!accessibility.is_installed());
    assert_eq!(accessibility.node_count(), 0);
    assert_eq!(ring.target(), FocusTarget::Address);
    assert_eq!(
        ring.navigate(FocusKey::Forward).unwrap().target,
        FocusTarget::Tabs
    );
    assert_eq!(
        ring.navigate(FocusKey::Backward).unwrap().target,
        FocusTarget::Address
    );
    assert_eq!(
        ring.navigate(FocusKey::Pane).unwrap().target,
        FocusTarget::Address
    );
    assert!(!accessibility.is_installed());
    assert_eq!(accessibility.node_count(), 0);
    println!("Dormant startup and native keyboard focus: 0 accessibility nodes");
}

#[test]
fn forward_reverse_and_pane_focus_handoff() {
    let mut ring = FocusRing::default();
    ring.configure(true, true);

    assert_eq!(
        ring.navigate(FocusKey::Forward).unwrap().target,
        FocusTarget::Bookmarks
    );
    assert_eq!(
        ring.navigate(FocusKey::Forward),
        Some(FocusMove {
            target: FocusTarget::Web,
            web_traversal: Some(false),
        })
    );
    assert!(ring.navigate(FocusKey::Forward).is_none());
    assert_eq!(ring.return_from_web(false).target, FocusTarget::Tabs);
    assert_eq!(
        ring.navigate(FocusKey::Backward),
        Some(FocusMove {
            target: FocusTarget::Web,
            web_traversal: Some(true),
        })
    );
    assert!(ring.navigate(FocusKey::Backward).is_none());
    assert_eq!(ring.return_from_web(true).target, FocusTarget::Bookmarks);
    assert_eq!(
        ring.navigate(FocusKey::Pane),
        Some(FocusMove {
            target: FocusTarget::Web,
            web_traversal: None,
        })
    );
    assert_eq!(
        ring.navigate(FocusKey::Pane).unwrap().target,
        FocusTarget::Address
    );
    ring.navigate(FocusKey::Pane).unwrap();
    ring.configure(false, false);
    assert_eq!(ring.target(), FocusTarget::Address);
}

#[cfg(target_os = "windows")]
mod windows {
    use petal_core::{EngineEvent, TabId, TabLifecycleState};
    use petal_ui::platform::win32::Win32ChromeWindow;
    use petal_ui::{AudioState, ChromeViewModel, NativeWindowChrome, TabStripItem, UiCommand};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SendMessageW, WM_GETOBJECT, WM_KEYDOWN,
    };

    use super::FocusTarget;

    fn model(active_tab: TabId, show_bookmarks_bar: bool) -> ChromeViewModel {
        ChromeViewModel {
            tabs: vec![TabStripItem {
                id: active_tab,
                title: "Petal".to_owned(),
                favicon_rgba_16x16: None,
                group_id: None,
                is_pinned: false,
                is_active: true,
                lifecycle_state: TabLifecycleState::Active,
                audio_state: AudioState::Silent,
                is_keep_active: false,
            }],
            show_bookmarks_bar,
            ..ChromeViewModel::default()
        }
    }

    #[test]
    fn win32_keyboard_navigation_leaves_provider_dormant() {
        let tab = TabId::new(1);
        let mut window = Win32ChromeWindow::new("Petal focus test", 960, 640, false).unwrap();
        window.render(&model(tab, true)).unwrap();

        let hwnd = window.parent_hwnd() as HWND;
        // SAFETY: The test owns this live HWND on the current thread.
        unsafe { SendMessageW(hwnd, WM_KEYDOWN, 0x09, 0) };
        assert_eq!(window.focus_target(), FocusTarget::Bookmarks);
        window.handle_key_accelerator(0x09, false, true, false);
        assert_eq!(window.focus_target(), FocusTarget::Address);
        // SAFETY: The test owns this live HWND on the current thread.
        unsafe { SendMessageW(hwnd, WM_KEYDOWN, 0x75, 0) };
        assert_eq!(window.focus_target(), FocusTarget::Web);
        window.handle_engine_event(&EngineEvent::ChromeFocusRequested {
            tab: TabId::new(2),
            reverse: None,
        });
        assert_eq!(window.focus_target(), FocusTarget::Web);
        window.handle_engine_event(&EngineEvent::ChromeFocusRequested { tab, reverse: None });
        assert_eq!(window.focus_target(), FocusTarget::Address);
        assert_eq!(
            window.drain_commands(),
            [
                UiCommand::FocusAddressBar,
                UiCommand::FocusWebContent { tab, reverse: None },
                UiCommand::FocusAddressBar,
            ]
        );
        assert!(!window.accessibility_installed());
        assert_eq!(window.accessibility_node_count(), 0);
    }

    #[test]
    fn win32_uia_query_activates_tree_and_releases_tab_requests() {
        let tab = TabId::new(1);
        let next = TabId::new(2);
        let mut window = Win32ChromeWindow::new("Petal UIA test", 960, 640, false).unwrap();
        window.render(&model(tab, true)).unwrap();
        let hwnd = window.parent_hwnd() as HWND;
        assert!(!window.accessibility_installed());
        assert_eq!(window.accessibility_node_count(), 0);
        assert!(window.drain_commands().is_empty());

        // SAFETY: The test owns this live HWND on the current thread. UIA's root
        // request is posted out of WM_GETOBJECT before the adapter is created.
        unsafe {
            SendMessageW(hwnd, WM_GETOBJECT, 0, -25);
            let mut message: MSG = std::mem::zeroed();
            while PeekMessageW(&raw mut message, hwnd, 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&raw const message);
            }
        }
        assert!(window.accessibility_installed());
        assert_eq!(window.accessibility_node_count(), 0);
        // SAFETY: The HWND still belongs to this thread.
        unsafe { SendMessageW(hwnd, WM_GETOBJECT, 0, -25) };
        assert_eq!(window.accessibility_node_count(), 5);
        assert_eq!(
            window.drain_commands(),
            [UiCommand::SetWebAccessibility { tab, enabled: true }]
        );

        window.render(&model(next, false)).unwrap();
        assert_eq!(window.accessibility_node_count(), 4);
        assert_eq!(
            window.drain_commands(),
            [
                UiCommand::SetWebAccessibility {
                    tab,
                    enabled: false
                },
                UiCommand::SetWebAccessibility {
                    tab: next,
                    enabled: true
                },
            ]
        );
        window.set_accessibility_enabled(false);
        assert!(!window.accessibility_installed());
        assert_eq!(window.accessibility_node_count(), 0);
        assert_eq!(
            window.drain_commands(),
            [UiCommand::SetWebAccessibility {
                tab: next,
                enabled: false
            }]
        );
        println!(
            "Win32 AccessKit provider: 0 dormant nodes, 5 after WM_GETOBJECT, 4 after tab switch, 0 after deactivation"
        );
    }
}
