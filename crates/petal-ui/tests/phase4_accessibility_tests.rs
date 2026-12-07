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
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, GetKeyboardState, SetKeyboardState, VK_CONTROL, VK_LCONTROL, VK_LMENU,
        VK_LSHIFT, VK_MENU, VK_SHIFT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SendMessageW, WM_GETOBJECT, WM_KEYDOWN,
    };

    use super::FocusTarget;

    #[derive(Clone, Copy, Default)]
    struct KeyModifiers {
        ctrl: bool,
        shift: bool,
        alt: bool,
    }

    struct KeyboardStateGuard {
        saved: [u8; 256],
        restore: bool,
    }

    impl KeyboardStateGuard {
        fn set(modifiers: KeyModifiers) -> Self {
            let mut saved = [0_u8; 256];
            let mut next = [0_u8; 256];
            if modifiers.ctrl {
                next[usize::from(VK_CONTROL)] = 0x80;
                next[usize::from(VK_LCONTROL)] = 0x80;
            }
            if modifiers.shift {
                next[usize::from(VK_SHIFT)] = 0x80;
                next[usize::from(VK_LSHIFT)] = 0x80;
            }
            if modifiers.alt {
                next[usize::from(VK_MENU)] = 0x80;
                next[usize::from(VK_LMENU)] = 0x80;
            }
            // SAFETY: Both buffers are 256 bytes as required by Win32 Get/SetKeyboardState,
            // and `SetKeyboardState` only mutates the calling thread's keyboard input-state table.
            let restore = unsafe {
                let got = GetKeyboardState(saved.as_mut_ptr()) != 0;
                assert_ne!(
                    SetKeyboardState(next.as_ptr()),
                    0,
                    "SetKeyboardState must initialize thread keyboard state"
                );
                got
            };
            Self { saved, restore }
        }
    }

    impl Drop for KeyboardStateGuard {
        fn drop(&mut self) {
            if self.restore {
                // SAFETY: `self.saved` is a 256-byte buffer previously populated by `GetKeyboardState`.
                unsafe {
                    SetKeyboardState(self.saved.as_ptr());
                }
            }
        }
    }

    fn send_keydown(hwnd: HWND, vk: usize, modifiers: KeyModifiers) {
        let _guard = KeyboardStateGuard::set(modifiers);
        // SAFETY: The test owns this live HWND on the current thread.
        unsafe { SendMessageW(hwnd, WM_KEYDOWN, vk, 0) };
    }

    fn model(active_tab: TabId, show_bookmarks_bar: bool) -> ChromeViewModel {
        ChromeViewModel {
            tabs: vec![TabStripItem {
                id: active_tab,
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
    fn win32_keyboard_navigation_leaves_provider_dormant() {
        let tab = TabId::new(1);
        let mut window = Win32ChromeWindow::new("Petal focus test", 960, 640, false).unwrap();
        window.render(&model(tab, true)).unwrap();

        let hwnd = window.parent_hwnd() as HWND;
        send_keydown(hwnd, 0x09, KeyModifiers::default());
        assert_eq!(window.focus_target(), FocusTarget::Bookmarks);
        window.handle_key_accelerator(0x09, false, true, false);
        assert_eq!(window.focus_target(), FocusTarget::Address);
        send_keydown(hwnd, 0x75, KeyModifiers::default());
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
    fn win32_keydown_uses_explicit_thread_modifiers_independently_of_ambient_state() {
        let tab = TabId::new(1);
        let mut window = Win32ChromeWindow::new("Petal modifier test", 960, 640, false).unwrap();
        window.render(&model(tab, true)).unwrap();
        let hwnd = window.parent_hwnd() as HWND;

        // Poison the calling thread's ambient keyboard state with stale Ctrl+Shift+Alt
        // (matching the pre-fix flaky failure mode) and verify `send_keydown` ignores ambient
        // modifier bits during dispatch and restores the thread's prior state on return.
        let _poisoned_ambient = KeyboardStateGuard::set(KeyModifiers {
            ctrl: true,
            shift: true,
            alt: true,
        });
        // SAFETY: Querying this thread's synthetic keyboard state table.
        unsafe {
            assert!(GetKeyState(i32::from(VK_CONTROL)) < 0);
            assert!(GetKeyState(i32::from(VK_SHIFT)) < 0);
            assert!(GetKeyState(i32::from(VK_MENU)) < 0);
        }

        // Unmodified Tab must still move forward Address -> Bookmarks despite poisoned ambient state.
        send_keydown(hwnd, 0x09, KeyModifiers::default());
        assert_eq!(window.focus_target(), FocusTarget::Bookmarks);
        // RAII guard must restore the pre-existing thread keyboard state after `send_keydown`.
        // SAFETY: Querying this thread's synthetic keyboard state table.
        unsafe {
            assert!(GetKeyState(i32::from(VK_CONTROL)) < 0);
            assert!(GetKeyState(i32::from(VK_SHIFT)) < 0);
            assert!(GetKeyState(i32::from(VK_MENU)) < 0);
        }
        // Reset back to Address via explicit Shift+Tab.
        send_keydown(
            hwnd,
            0x09,
            KeyModifiers {
                shift: true,
                ..KeyModifiers::default()
            },
        );
        assert_eq!(window.focus_target(), FocusTarget::Address);

        // Ambient or synthetic Ctrl/Alt must prevent Tab from moving focus out of Address.
        send_keydown(
            hwnd,
            0x09,
            KeyModifiers {
                ctrl: true,
                ..KeyModifiers::default()
            },
        );
        assert_eq!(window.focus_target(), FocusTarget::Address);
        send_keydown(
            hwnd,
            0x09,
            KeyModifiers {
                alt: true,
                ..KeyModifiers::default()
            },
        );
        assert_eq!(window.focus_target(), FocusTarget::Address);

        // Shift+Tab must traverse backward from Address to Tabs.
        send_keydown(
            hwnd,
            0x09,
            KeyModifiers {
                shift: true,
                ..KeyModifiers::default()
            },
        );
        assert_eq!(window.focus_target(), FocusTarget::Tabs);

        // Clearing thread modifiers restores deterministic forward Tab traversal.
        send_keydown(hwnd, 0x09, KeyModifiers::default());
        assert_eq!(window.focus_target(), FocusTarget::Address);
        send_keydown(hwnd, 0x09, KeyModifiers::default());
        assert_eq!(window.focus_target(), FocusTarget::Bookmarks);

        // Ctrl+F6 must not jump panes, while unmodified F6 hands focus to Web.
        send_keydown(
            hwnd,
            0x75,
            KeyModifiers {
                ctrl: true,
                ..KeyModifiers::default()
            },
        );
        assert_eq!(window.focus_target(), FocusTarget::Bookmarks);
        send_keydown(hwnd, 0x75, KeyModifiers::default());
        assert_eq!(window.focus_target(), FocusTarget::Web);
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
