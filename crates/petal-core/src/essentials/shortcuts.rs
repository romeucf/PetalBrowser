//! Section `5B.6`: Cross-OS keyboard shortcut mapper (`Ctrl` vs `Cmd`).

use std::collections::HashMap;

/// Target operating system for platform-native keyboard shortcut mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetOs {
    /// Microsoft Windows (`Ctrl` as primary modifier).
    Windows,
    /// Desktop Linux (`Ctrl` as primary modifier).
    Linux,
    /// Apple `macOS` (`Cmd` / `meta` as primary modifier).
    MacOs,
}

/// Modifier key state for a [`KeyChord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct Modifiers {
    /// `Control` key state.
    pub ctrl: bool,
    /// `Command` / `Super` / `Meta` key state.
    pub meta: bool,
    /// `Alt` / `Option` key state.
    pub alt: bool,
    /// `Shift` key state.
    pub shift: bool,
}

impl Modifiers {
    /// Returns an empty modifier set with no keys pressed.
    pub const fn none() -> Self {
        Self {
            ctrl: false,
            meta: false,
            alt: false,
            shift: false,
        }
    }

    /// Returns a modifier set with only `Ctrl` pressed.
    pub const fn ctrl() -> Self {
        Self {
            ctrl: true,
            meta: false,
            alt: false,
            shift: false,
        }
    }

    /// Returns a modifier set with only `Cmd` (`meta`) pressed.
    pub const fn meta() -> Self {
        Self {
            ctrl: false,
            meta: true,
            alt: false,
            shift: false,
        }
    }

    /// Returns a modifier set with `Ctrl` and `Shift` pressed.
    pub const fn ctrl_shift() -> Self {
        Self {
            ctrl: true,
            meta: false,
            alt: false,
            shift: true,
        }
    }

    /// Returns a modifier set with `Cmd` (`meta`) and `Shift` pressed.
    pub const fn meta_shift() -> Self {
        Self {
            ctrl: false,
            meta: true,
            alt: false,
            shift: true,
        }
    }

    /// Returns a modifier set with only `Alt` (`Option`) pressed.
    pub const fn alt() -> Self {
        Self {
            ctrl: false,
            meta: false,
            alt: true,
            shift: false,
        }
    }
}

/// Platform-independent logical key codes used in browser shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    /// Letter `A`.
    A,
    /// Letter `B`.
    B,
    /// Letter `C`.
    C,
    /// Letter `D`.
    D,
    /// Letter `E`.
    E,
    /// Letter `F`.
    F,
    /// Letter `G`.
    G,
    /// Letter `H`.
    H,
    /// Letter `I`.
    I,
    /// Letter `J`.
    J,
    /// Letter `K`.
    K,
    /// Letter `L`.
    L,
    /// Letter `M`.
    M,
    /// Letter `N`.
    N,
    /// Letter `O`.
    O,
    /// Letter `P`.
    P,
    /// Letter `Q`.
    Q,
    /// Letter `R`.
    R,
    /// Letter `S`.
    S,
    /// Letter `T`.
    T,
    /// Letter `U`.
    U,
    /// Letter `V`.
    V,
    /// Letter `W`.
    W,
    /// Letter `X`.
    X,
    /// Letter `Y`.
    Y,
    /// Letter `Z`.
    Z,
    /// Top-row digit `0`.
    Digit0,
    /// Top-row digit `1`.
    Digit1,
    /// Top-row digit `2`.
    Digit2,
    /// Top-row digit `3`.
    Digit3,
    /// Top-row digit `4`.
    Digit4,
    /// Top-row digit `5`.
    Digit5,
    /// Top-row digit `6`.
    Digit6,
    /// Top-row digit `7`.
    Digit7,
    /// Top-row digit `8`.
    Digit8,
    /// Top-row digit `9`.
    Digit9,
    /// Plus / Equals key (`+`).
    Plus,
    /// Minus / Hyphen key (`-`).
    Minus,
    /// Left arrow key.
    Left,
    /// Right arrow key.
    Right,
    /// Left bracket key (`[`).
    LeftBracket,
    /// Right bracket key (`]`).
    RightBracket,
    /// Function key `F5`.
    F5,
    /// Function key `F11`.
    F11,
    /// Function key `F12`.
    F12,
    /// `Tab` key.
    Tab,
    /// `Escape` key.
    Escape,
    /// `Enter` / `Return` key.
    Enter,
}

/// A keyboard chord pairing [`Modifiers`] with a [`KeyCode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyChord {
    /// Active modifier keys.
    pub modifiers: Modifiers,
    /// Primary key pressed.
    pub key: KeyCode,
}

impl KeyChord {
    /// Creates a new [`KeyChord`] from `modifiers` and `key`.
    pub const fn new(modifiers: Modifiers, key: KeyCode) -> Self {
        Self { modifiers, key }
    }
}

/// High-level browser actions triggered by keyboard shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BrowserAction {
    /// Open a new tab (`Ctrl+T` / `Cmd+T`).
    NewTab,
    /// Close the active tab (`Ctrl+W` / `Cmd+W`).
    CloseTab,
    /// Reopen the most recently closed tab (`Ctrl+Shift+T` / `Cmd+Shift+T`).
    ReopenClosedTab,
    /// Switch to the next tab (`Ctrl+Tab`).
    NextTab,
    /// Switch to the previous tab (`Ctrl+Shift+Tab`).
    PrevTab,
    /// Focus the omnibox / address bar (`Ctrl+L` / `Cmd+L`).
    FocusOmnibox,
    /// Reload the active tab (`Ctrl+R` / `Cmd+R` / `F5`).
    Reload,
    /// Hard reload bypassing cache (`Ctrl+Shift+R` / `Cmd+Shift+R` / `Ctrl+F5`).
    HardReload,
    /// Reload with a clean renderer process (`Ctrl+Shift+F5` / `Cmd+Shift+F5`).
    CleanProcessReload,
    /// Open find-in-page bar (`Ctrl+F` / `Cmd+F`).
    FindInPage,
    /// Zoom in (`Ctrl++` / `Cmd++`).
    ZoomIn,
    /// Zoom out (`Ctrl+-` / `Cmd+-`).
    ZoomOut,
    /// Reset zoom to `100%` (`Ctrl+0` / `Cmd+0`).
    ZoomReset,
    /// Open a new `Incognito` window (`Ctrl+Shift+N` / `Cmd+Shift+N`).
    NewIncognitoWindow,
    /// Toggle `DevTools` (`F12`, `Ctrl+Shift+I`, or `Cmd+Alt+I`).
    ToggleDevTools,
    /// Print or save page to `PDF` (`Ctrl+P` / `Cmd+P`).
    PrintToPdf,
    /// Navigate back in tab history (`Alt+Left` / `Cmd+[` / `Cmd+Left`).
    NavigateBack,
    /// Navigate forward in tab history (`Alt+Right` / `Cmd+]` / `Cmd+Right`).
    NavigateForward,
    /// Bookmark the current page (`Ctrl+D` / `Cmd+D`).
    BookmarkPage,
    /// Toggle the bookmarks surface (`Ctrl+Shift+B` / `Cmd+Shift+B` / `Ctrl+Shift+O`).
    ToggleBookmarks,
    /// Show browsing history (`Ctrl+H` / `Cmd+H`).
    ShowHistory,
    /// Show downloads (`Ctrl+J` / `Cmd+J`).
    ShowDownloads,
    /// Toggle mute on the active tab (`Ctrl+M` / `Cmd+M`).
    MuteTab,
    /// Toggle full-screen window mode (`F11` / `Ctrl+Cmd+F`).
    ToggleFullscreen,
    /// Switch directly to tab index `1..=9` (`Ctrl+1..=9` / `Cmd+1..=9`).
    SwitchToTab(u8),
}

/// Cross-OS keyboard shortcut table mapping [`KeyChord`]s to [`BrowserAction`]s.
#[derive(Debug, Clone)]
pub struct ShortcutMapper {
    os: TargetOs,
    bindings: Vec<(KeyChord, BrowserAction)>,
    chord_to_action: HashMap<KeyChord, BrowserAction>,
    action_to_chord: HashMap<BrowserAction, KeyChord>,
}

impl ShortcutMapper {
    /// Builds the canonical shortcut table for `os`.
    pub fn for_os(os: TargetOs) -> Self {
        let primary = match os {
            TargetOs::Windows | TargetOs::Linux => Modifiers::ctrl(),
            TargetOs::MacOs => Modifiers::meta(),
        };
        let primary_shift = match os {
            TargetOs::Windows | TargetOs::Linux => Modifiers::ctrl_shift(),
            TargetOs::MacOs => Modifiers::meta_shift(),
        };

        let mut bindings = Vec::with_capacity(40);
        Self::push_common_bindings(&mut bindings, primary, primary_shift);
        Self::push_platform_bindings(&mut bindings, os);
        Self::push_digit_bindings(&mut bindings, primary);

        let mut chord_to_action = HashMap::with_capacity(bindings.len());
        let mut action_to_chord = HashMap::with_capacity(bindings.len());
        for &(chord, action) in &bindings {
            chord_to_action.entry(chord).or_insert(action);
            action_to_chord.entry(action).or_insert(chord);
        }

        Self {
            os,
            bindings,
            chord_to_action,
            action_to_chord,
        }
    }

    fn push_common_bindings(
        bindings: &mut Vec<(KeyChord, BrowserAction)>,
        primary: Modifiers,
        primary_shift: Modifiers,
    ) {
        bindings.extend([
            (KeyChord::new(primary, KeyCode::T), BrowserAction::NewTab),
            (KeyChord::new(primary, KeyCode::W), BrowserAction::CloseTab),
            (
                KeyChord::new(primary_shift, KeyCode::T),
                BrowserAction::ReopenClosedTab,
            ),
            (
                KeyChord::new(Modifiers::ctrl(), KeyCode::Tab),
                BrowserAction::NextTab,
            ),
            (
                KeyChord::new(Modifiers::ctrl_shift(), KeyCode::Tab),
                BrowserAction::PrevTab,
            ),
            (
                KeyChord::new(primary, KeyCode::L),
                BrowserAction::FocusOmnibox,
            ),
            (KeyChord::new(primary, KeyCode::R), BrowserAction::Reload),
            (
                KeyChord::new(Modifiers::none(), KeyCode::F5),
                BrowserAction::Reload,
            ),
            (
                KeyChord::new(primary_shift, KeyCode::R),
                BrowserAction::HardReload,
            ),
            (
                KeyChord::new(primary, KeyCode::F5),
                BrowserAction::HardReload,
            ),
            (
                KeyChord::new(primary_shift, KeyCode::F5),
                BrowserAction::CleanProcessReload,
            ),
            (
                KeyChord::new(primary, KeyCode::F),
                BrowserAction::FindInPage,
            ),
            (KeyChord::new(primary, KeyCode::Plus), BrowserAction::ZoomIn),
            (
                KeyChord::new(primary, KeyCode::Minus),
                BrowserAction::ZoomOut,
            ),
            (
                KeyChord::new(primary, KeyCode::Digit0),
                BrowserAction::ZoomReset,
            ),
            (
                KeyChord::new(primary_shift, KeyCode::N),
                BrowserAction::NewIncognitoWindow,
            ),
            (
                KeyChord::new(Modifiers::none(), KeyCode::F12),
                BrowserAction::ToggleDevTools,
            ),
            (
                KeyChord::new(primary, KeyCode::P),
                BrowserAction::PrintToPdf,
            ),
            (
                KeyChord::new(primary, KeyCode::D),
                BrowserAction::BookmarkPage,
            ),
            (
                KeyChord::new(primary_shift, KeyCode::B),
                BrowserAction::ToggleBookmarks,
            ),
            (
                KeyChord::new(primary_shift, KeyCode::O),
                BrowserAction::ToggleBookmarks,
            ),
            (
                KeyChord::new(primary, KeyCode::H),
                BrowserAction::ShowHistory,
            ),
            (
                KeyChord::new(primary, KeyCode::J),
                BrowserAction::ShowDownloads,
            ),
            (KeyChord::new(primary, KeyCode::M), BrowserAction::MuteTab),
        ]);
    }

    fn push_platform_bindings(bindings: &mut Vec<(KeyChord, BrowserAction)>, os: TargetOs) {
        match os {
            TargetOs::Windows | TargetOs::Linux => {
                bindings.push((
                    KeyChord::new(Modifiers::none(), KeyCode::F11),
                    BrowserAction::ToggleFullscreen,
                ));
                bindings.push((
                    KeyChord::new(Modifiers::ctrl_shift(), KeyCode::I),
                    BrowserAction::ToggleDevTools,
                ));
                bindings.push((
                    KeyChord::new(Modifiers::alt(), KeyCode::Left),
                    BrowserAction::NavigateBack,
                ));
                bindings.push((
                    KeyChord::new(Modifiers::alt(), KeyCode::Right),
                    BrowserAction::NavigateForward,
                ));
            }
            TargetOs::MacOs => {
                bindings.push((
                    KeyChord::new(
                        Modifiers {
                            ctrl: true,
                            meta: true,
                            alt: false,
                            shift: false,
                        },
                        KeyCode::F,
                    ),
                    BrowserAction::ToggleFullscreen,
                ));
                bindings.push((
                    KeyChord::new(
                        Modifiers {
                            ctrl: false,
                            meta: true,
                            alt: true,
                            shift: false,
                        },
                        KeyCode::I,
                    ),
                    BrowserAction::ToggleDevTools,
                ));
                bindings.push((
                    KeyChord::new(Modifiers::meta(), KeyCode::LeftBracket),
                    BrowserAction::NavigateBack,
                ));
                bindings.push((
                    KeyChord::new(Modifiers::meta(), KeyCode::Left),
                    BrowserAction::NavigateBack,
                ));
                bindings.push((
                    KeyChord::new(Modifiers::meta(), KeyCode::RightBracket),
                    BrowserAction::NavigateForward,
                ));
                bindings.push((
                    KeyChord::new(Modifiers::meta(), KeyCode::Right),
                    BrowserAction::NavigateForward,
                ));
            }
        }
    }

    fn push_digit_bindings(bindings: &mut Vec<(KeyChord, BrowserAction)>, primary: Modifiers) {
        let digit_keys = [
            (1_u8, KeyCode::Digit1),
            (2_u8, KeyCode::Digit2),
            (3_u8, KeyCode::Digit3),
            (4_u8, KeyCode::Digit4),
            (5_u8, KeyCode::Digit5),
            (6_u8, KeyCode::Digit6),
            (7_u8, KeyCode::Digit7),
            (8_u8, KeyCode::Digit8),
            (9_u8, KeyCode::Digit9),
        ];
        for (index, key) in digit_keys {
            bindings.push((
                KeyChord::new(primary, key),
                BrowserAction::SwitchToTab(index),
            ));
        }
    }

    /// Returns the [`TargetOs`] this mapper was constructed for.
    pub const fn os(&self) -> TargetOs {
        self.os
    }

    /// Resolves a [`KeyChord`] to its [`BrowserAction`], if bound.
    pub fn resolve(&self, chord: KeyChord) -> Option<BrowserAction> {
        self.chord_to_action.get(&chord).copied()
    }

    /// Returns the primary [`KeyChord`] bound to `action`, if any.
    pub fn chord_for(&self, action: BrowserAction) -> Option<KeyChord> {
        self.action_to_chord.get(&action).copied()
    }

    /// Returns all `(KeyChord, BrowserAction)` bindings in registration order.
    pub fn bindings(&self) -> &[(KeyChord, BrowserAction)] {
        &self.bindings
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_and_linux_use_ctrl_primary_while_macos_uses_cmd() {
        let win = ShortcutMapper::for_os(TargetOs::Windows);
        let linux = ShortcutMapper::for_os(TargetOs::Linux);
        let mac = ShortcutMapper::for_os(TargetOs::MacOs);

        assert_eq!(win.os(), TargetOs::Windows);
        assert_eq!(linux.os(), TargetOs::Linux);
        assert_eq!(mac.os(), TargetOs::MacOs);

        assert_eq!(
            win.resolve(KeyChord::new(Modifiers::ctrl(), KeyCode::T)),
            Some(BrowserAction::NewTab)
        );
        assert_eq!(
            linux.resolve(KeyChord::new(Modifiers::ctrl(), KeyCode::L)),
            Some(BrowserAction::FocusOmnibox)
        );
        assert_eq!(
            mac.resolve(KeyChord::new(Modifiers::meta(), KeyCode::T)),
            Some(BrowserAction::NewTab)
        );
        assert_eq!(
            mac.resolve(KeyChord::new(Modifiers::ctrl(), KeyCode::T)),
            None
        );
    }

    #[test]
    fn navigation_and_devtools_follow_platform_conventions() {
        let win = ShortcutMapper::for_os(TargetOs::Windows);
        let mac = ShortcutMapper::for_os(TargetOs::MacOs);

        assert_eq!(
            win.resolve(KeyChord::new(Modifiers::alt(), KeyCode::Left)),
            Some(BrowserAction::NavigateBack)
        );
        assert_eq!(
            win.resolve(KeyChord::new(Modifiers::alt(), KeyCode::Right)),
            Some(BrowserAction::NavigateForward)
        );
        assert_eq!(
            mac.resolve(KeyChord::new(Modifiers::meta(), KeyCode::LeftBracket)),
            Some(BrowserAction::NavigateBack)
        );
        assert_eq!(
            mac.resolve(KeyChord::new(Modifiers::meta(), KeyCode::Right)),
            Some(BrowserAction::NavigateForward)
        );

        assert_eq!(
            win.resolve(KeyChord::new(Modifiers::none(), KeyCode::F11)),
            Some(BrowserAction::ToggleFullscreen)
        );
        assert_eq!(
            mac.resolve(KeyChord::new(
                Modifiers {
                    ctrl: true,
                    meta: true,
                    alt: false,
                    shift: false,
                },
                KeyCode::F,
            )),
            Some(BrowserAction::ToggleFullscreen)
        );
        assert_eq!(
            win.resolve(KeyChord::new(Modifiers::none(), KeyCode::F12)),
            Some(BrowserAction::ToggleDevTools)
        );
        assert_eq!(
            win.resolve(KeyChord::new(Modifiers::ctrl_shift(), KeyCode::I)),
            Some(BrowserAction::ToggleDevTools)
        );
        assert_eq!(
            mac.resolve(KeyChord::new(
                Modifiers {
                    ctrl: false,
                    meta: true,
                    alt: true,
                    shift: false,
                },
                KeyCode::I,
            )),
            Some(BrowserAction::ToggleDevTools)
        );
    }

    #[test]
    fn switch_to_tab_and_reverse_lookup_work_across_all_digits() {
        let win = ShortcutMapper::for_os(TargetOs::Windows);
        let mac = ShortcutMapper::for_os(TargetOs::MacOs);

        for (digit, key) in [
            (1_u8, KeyCode::Digit1),
            (2_u8, KeyCode::Digit2),
            (3_u8, KeyCode::Digit3),
            (4_u8, KeyCode::Digit4),
            (5_u8, KeyCode::Digit5),
            (6_u8, KeyCode::Digit6),
            (7_u8, KeyCode::Digit7),
            (8_u8, KeyCode::Digit8),
            (9_u8, KeyCode::Digit9),
        ] {
            assert_eq!(
                win.resolve(KeyChord::new(Modifiers::ctrl(), key)),
                Some(BrowserAction::SwitchToTab(digit))
            );
            assert_eq!(
                mac.chord_for(BrowserAction::SwitchToTab(digit)),
                Some(KeyChord::new(Modifiers::meta(), key))
            );
        }
    }

    #[test]
    fn reload_zoom_and_bindings_slice_are_complete() {
        let win = ShortcutMapper::for_os(TargetOs::Windows);

        assert_eq!(
            win.resolve(KeyChord::new(Modifiers::none(), KeyCode::F5)),
            Some(BrowserAction::Reload)
        );
        assert_eq!(
            win.resolve(KeyChord::new(Modifiers::ctrl_shift(), KeyCode::R)),
            Some(BrowserAction::HardReload)
        );
        assert_eq!(
            win.resolve(KeyChord::new(Modifiers::ctrl_shift(), KeyCode::F5)),
            Some(BrowserAction::CleanProcessReload)
        );
        assert_eq!(
            win.resolve(KeyChord::new(Modifiers::ctrl(), KeyCode::Plus)),
            Some(BrowserAction::ZoomIn)
        );
        assert_eq!(
            win.resolve(KeyChord::new(Modifiers::ctrl(), KeyCode::Minus)),
            Some(BrowserAction::ZoomOut)
        );
        assert_eq!(
            win.resolve(KeyChord::new(Modifiers::ctrl(), KeyCode::Digit0)),
            Some(BrowserAction::ZoomReset)
        );
        assert!(!win.bindings().is_empty());
        assert_eq!(
            win.chord_for(BrowserAction::ReopenClosedTab),
            Some(KeyChord::new(Modifiers::ctrl_shift(), KeyCode::T))
        );
    }
}
