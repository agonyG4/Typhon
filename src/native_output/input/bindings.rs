use super::*;
use crate::system_action::AstreaSystemAction;
use oblivion_one::default_app::DefaultApp;
use oblivion_one::shortcut_control::{Modifier, SHORTCUTS, ShortcutConfiguration};
use oblivion_one::wm::{SpecialWorkspaceId, WorkspaceId};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ModifierMask(u8);

impl ModifierMask {
    pub(crate) const EMPTY: Self = Self(0);
    pub(crate) const ALT: Self = Self(1 << 0);
    pub(crate) const SHIFT: Self = Self(1 << 1);
    pub(crate) const SUPER: Self = Self(1 << 2);
    pub(crate) const CTRL: Self = Self(1 << 3);

    pub(crate) const fn matches(self, active: Self) -> bool {
        self.0 == active.0
    }

    pub(crate) const fn contains(self, family: Self) -> bool {
        self.0 & family.0 == family.0
    }

    pub(crate) const fn without(self, family: Self) -> Self {
        Self(self.0 & !family.0)
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for ModifierMask {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

/// evdev `KEY_ENTER` and `KEY_ESC`.
const AGENT_CONFIRM_KEY: u16 = 28;
const AGENT_STOP_KEY: u16 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum BindingTrigger {
    Press,
    Release,
    PointerPress,
    PointerRelease,
}

#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct BindingKeySym(u32);

impl BindingKeySym {
    pub(crate) const fn new(keysym: u32) -> Self {
        Self(keysym)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum BindingInput {
    PhysicalKey(u16),
    KeySym(BindingKeySym),
    PointerButton(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BindingActionDefinition {
    ExitCompositor,
    LockSession,
    /// Grants the application an agent asked for.
    AgentConfirm,
    /// Withdraws all agent access at once.
    AgentStop,
    CloseActiveWindow,
    ToggleFullscreen,
    ToggleFocusedWindowLayout,
    ToggleDesktopReveal,
    ToggleWorkspaceOverview {
        application: bool,
    },
    SwitchWorkspace(WorkspaceId),
    MoveFocusedWindowToWorkspace(WorkspaceId),
    ToggleSpecialWorkspace(SpecialWorkspaceId),
    MoveFocusedWindowToOrFromSpecialWorkspace(SpecialWorkspaceId),
    LaunchCommand(Vec<String>),
    /// The app the user chose, or `factory` without a choice.
    LaunchDefaultApp {
        app: DefaultApp,
        factory: Vec<String>,
    },
    LaunchSessionCommand {
        index: u8,
        command: Option<Vec<String>>,
    },
    SystemAction(AstreaSystemAction),
    BeginMove,
    BeginResize,
    EmitShortcut {
        namespace: String,
        name: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepeatPolicy {
    Disabled,
    Enabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InhibitionPolicy {
    Respect,
    Bypass,
}

/// Cold definition input. Compiled bindings retain only their action ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BindingSpec {
    pub(crate) modifiers: ModifierMask,
    pub(crate) trigger: BindingTrigger,
    pub(crate) input: BindingInput,
    pub(crate) action: BindingActionDefinition,
    pub(crate) repeat: RepeatPolicy,
    pub(crate) inhibition: InhibitionPolicy,
    pub(crate) reserved: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ActiveBindingState {
    /// What the window switcher waits on: releasing any of these picks the
    /// window. Empty while it is closed.
    pub(crate) switcher_held: ModifierMask,
    /// Super went down on its own and nothing else happened yet: releasing
    /// it toggles the Start menu, like the Windows key.
    pub(crate) super_tap_armed: bool,
}

#[cfg(test)]
pub(super) fn modifier_release_index(family: ModifierMask) -> Option<usize> {
    if family == ModifierMask::ALT {
        Some(0)
    } else if family == ModifierMask::CTRL {
        Some(1)
    } else if family == ModifierMask::SHIFT {
        Some(2)
    } else if family == ModifierMask::SUPER {
        Some(3)
    } else {
        None
    }
}

pub(super) const fn shortcut_phase(trigger: BindingTrigger, repeated: bool) -> AstreaShortcutPhase {
    match trigger {
        BindingTrigger::Press | BindingTrigger::PointerPress => {
            if repeated {
                AstreaShortcutPhase::Repeated
            } else {
                AstreaShortcutPhase::Pressed
            }
        }
        BindingTrigger::Release | BindingTrigger::PointerRelease => AstreaShortcutPhase::Released,
    }
}

/// Command spawned when a special workspace is shown while it holds no
/// managed windows (Hyprland's `on-created-empty`). Ids without an entry
/// start empty.
pub(crate) fn special_workspace_launch_on_empty(id: SpecialWorkspaceId) -> Option<Vec<String>> {
    match id.get() {
        2 => Some(vec!["kitty".to_string()]),
        _ => None,
    }
}

/// Command vector for the Super+E Astrea Explorer launcher.
///
/// `LaunchCommand` argv is spawned directly (no shell), so `$HOME` is resolved
/// here. `ASTREA_ROOT` is removed from the child environment so the launcher
/// selects its installed root instead of an inherited development root.
pub(crate) fn astrea_explorer_launch_command() -> Vec<String> {
    let launcher = match std::env::var_os("HOME") {
        Some(home) if !home.is_empty() => std::path::Path::new(&home)
            .join(".local/share/Astrea/bin/astrea-explorer-open")
            .display()
            .to_string(),
        _ => "astrea-explorer-open".to_string(),
    };
    vec![
        "env".to_string(),
        "-u".to_string(),
        "ASTREA_ROOT".to_string(),
        launcher,
    ]
}

/// Agent access is granted and withdrawn only from here: these never reach a
/// client, and agent input never passes through the binding manager.
fn agent_binding(key: u16, action: BindingActionDefinition) -> BindingSpec {
    BindingSpec {
        modifiers: ModifierMask::SUPER | ModifierMask::SHIFT,
        trigger: BindingTrigger::Press,
        input: BindingInput::PhysicalKey(key),
        action,
        repeat: RepeatPolicy::Disabled,
        inhibition: InhibitionPolicy::Bypass,
        reserved: true,
    }
}

/// What a changeable shortcut runs. `number` is the workspace of a numbered
/// shortcut, or 2 for the backward half of the window switcher.
fn shortcut_action(id: &str, number: u16) -> Option<BindingActionDefinition> {
    use BindingActionDefinition as Action;
    let shell = |name: &str| Action::EmitShortcut {
        namespace: "astrea-shell".to_string(),
        name: name.to_string(),
    };
    let workspace = || WorkspaceId::new(u32::from(number));
    let special = || SpecialWorkspaceId::new(u32::from(number));
    Some(match id {
        "start_menu" => shell("start_menu_toggle"),
        "spotlight" => shell("spotlight_toggle"),
        "terminal" => Action::LaunchDefaultApp {
            app: DefaultApp::Terminal,
            factory: vec!["kitty".to_string()],
        },
        "files" => Action::LaunchDefaultApp {
            app: DefaultApp::Files,
            factory: astrea_explorer_launch_command(),
        },
        "quick_note" => {
            Action::LaunchCommand(vec!["astrea-editor".to_string(), "--quick".to_string()])
        }
        "close_window" => Action::CloseActiveWindow,
        "fullscreen" => Action::ToggleFullscreen,
        "window_layout" => Action::ToggleFocusedWindowLayout,
        "switch_windows" if number == 2 => shell("alt_tab_previous"),
        "switch_windows" => shell("alt_tab_next"),
        "show_desktop" => Action::ToggleDesktopReveal,
        "overview" => Action::ToggleWorkspaceOverview { application: false },
        "app_overview" => Action::ToggleWorkspaceOverview { application: true },
        "workspace" => Action::SwitchWorkspace(workspace()?),
        "workspace_move" => Action::MoveFocusedWindowToWorkspace(workspace()?),
        "special" => Action::ToggleSpecialWorkspace(SpecialWorkspaceId::DEFAULT),
        "special_move" => {
            Action::MoveFocusedWindowToOrFromSpecialWorkspace(SpecialWorkspaceId::DEFAULT)
        }
        "special_number" => Action::ToggleSpecialWorkspace(special()?),
        "special_number_move" => Action::MoveFocusedWindowToOrFromSpecialWorkspace(special()?),
        "screenshot" => shell("screenshot_quick"),
        "screenshot_region" => shell("screenshot_region_frozen"),
        "screenshot_live" => shell("screenshot_region_live"),
        "lock" => Action::LockSession,
        "exit" => Action::ExitCompositor,
        _ => return None,
    })
}

/// These keep working while an app has asked for every shortcut.
fn shortcut_is_reserved(id: &str) -> bool {
    matches!(
        id,
        "screenshot" | "screenshot_region" | "screenshot_live" | "lock" | "exit"
    )
}

fn modifier_mask(modifiers: &[Modifier]) -> ModifierMask {
    modifiers.iter().fold(ModifierMask::EMPTY, |mask, modifier| {
        mask | match modifier {
            Modifier::Super => ModifierMask::SUPER,
            Modifier::Ctrl => ModifierMask::CTRL,
            Modifier::Alt => ModifierMask::ALT,
            Modifier::Shift => ModifierMask::SHIFT,
        }
    })
}

fn shortcut_specs(configuration: &ShortcutConfiguration) -> Vec<BindingSpec> {
    let mut specs = Vec::new();
    for shortcut in SHORTCUTS {
        let reserved = shortcut_is_reserved(shortcut.id);
        let chords = configuration.chords(shortcut);
        // Super alone is a modifier release, not a binding.
        for chord in chords.iter().filter(|chord| !chord.is_super_tap()) {
            for (number, keys) in shortcut.combinations(chord) {
                let Some(action) = shortcut_action(shortcut.id, number) else {
                    continue;
                };
                specs.push(BindingSpec {
                    modifiers: modifier_mask(&keys.modifiers),
                    trigger: BindingTrigger::Press,
                    input: BindingInput::PhysicalKey(keys.key),
                    action,
                    repeat: RepeatPolicy::Disabled,
                    inhibition: if reserved {
                        InhibitionPolicy::Bypass
                    } else {
                        InhibitionPolicy::Respect
                    },
                    reserved,
                });
            }
        }
    }
    for own in configuration.custom() {
        specs.extend(own.chords.iter().map(|chord| BindingSpec {
            modifiers: modifier_mask(&chord.modifiers),
            trigger: BindingTrigger::Press,
            input: BindingInput::PhysicalKey(chord.key),
            action: BindingActionDefinition::LaunchCommand(own.argv()),
            repeat: RepeatPolicy::Disabled,
            inhibition: InhibitionPolicy::Respect,
            reserved: false,
        }));
    }
    specs
}

#[cfg(test)]
pub(crate) fn default_astrea_binding_specs() -> Vec<BindingSpec> {
    astrea_binding_specs(&ShortcutConfiguration::default())
}

pub(crate) fn astrea_binding_specs(configuration: &ShortcutConfiguration) -> Vec<BindingSpec> {
    let mut specs = vec![
        agent_binding(AGENT_CONFIRM_KEY, BindingActionDefinition::AgentConfirm),
        agent_binding(AGENT_STOP_KEY, BindingActionDefinition::AgentStop),
        BindingSpec {
            modifiers: ModifierMask::SUPER,
            trigger: BindingTrigger::PointerPress,
            input: BindingInput::PointerButton(u32::from(BTN_LEFT)),
            action: BindingActionDefinition::BeginMove,
            repeat: RepeatPolicy::Disabled,
            inhibition: InhibitionPolicy::Respect,
            reserved: false,
        },
        BindingSpec {
            modifiers: ModifierMask::SUPER,
            trigger: BindingTrigger::PointerPress,
            input: BindingInput::PointerButton(u32::from(BTN_RIGHT)),
            action: BindingActionDefinition::BeginResize,
            repeat: RepeatPolicy::Disabled,
            inhibition: InhibitionPolicy::Respect,
            reserved: false,
        },
        BindingSpec {
            modifiers: ModifierMask::CTRL | ModifierMask::SHIFT | ModifierMask::ALT,
            trigger: BindingTrigger::Press,
            input: BindingInput::PhysicalKey(KEY_1),
            action: BindingActionDefinition::LaunchSessionCommand {
                index: 1,
                command: None,
            },
            repeat: RepeatPolicy::Disabled,
            inhibition: InhibitionPolicy::Bypass,
            reserved: true,
        },
        BindingSpec {
            modifiers: ModifierMask::CTRL | ModifierMask::SHIFT | ModifierMask::ALT,
            trigger: BindingTrigger::Press,
            input: BindingInput::PhysicalKey(KEY_2),
            action: BindingActionDefinition::LaunchSessionCommand {
                index: 2,
                command: None,
            },
            repeat: RepeatPolicy::Disabled,
            inhibition: InhibitionPolicy::Bypass,
            reserved: true,
        },
        BindingSpec {
            modifiers: ModifierMask::CTRL | ModifierMask::SHIFT | ModifierMask::ALT,
            trigger: BindingTrigger::Press,
            input: BindingInput::PhysicalKey(KEY_3),
            action: BindingActionDefinition::LaunchSessionCommand {
                index: 3,
                command: None,
            },
            repeat: RepeatPolicy::Disabled,
            inhibition: InhibitionPolicy::Bypass,
            reserved: true,
        },
    ];
    specs.extend(shortcut_specs(configuration));

    use xkbcommon::xkb::keysyms;
    for (keysym, action, repeat) in [
        (
            keysyms::KEY_XF86AudioRaiseVolume,
            AstreaSystemAction::OutputVolumeUp,
            RepeatPolicy::Enabled,
        ),
        (
            keysyms::KEY_XF86AudioLowerVolume,
            AstreaSystemAction::OutputVolumeDown,
            RepeatPolicy::Enabled,
        ),
        (
            keysyms::KEY_XF86AudioMute,
            AstreaSystemAction::ToggleOutputMute,
            RepeatPolicy::Disabled,
        ),
        (
            keysyms::KEY_XF86AudioMicMute,
            AstreaSystemAction::ToggleMicrophoneMute,
            RepeatPolicy::Disabled,
        ),
        (
            keysyms::KEY_XF86AudioPlay,
            AstreaSystemAction::MediaPlayPause,
            RepeatPolicy::Disabled,
        ),
        (
            keysyms::KEY_XF86AudioPause,
            AstreaSystemAction::MediaPause,
            RepeatPolicy::Disabled,
        ),
        (
            keysyms::KEY_XF86AudioStop,
            AstreaSystemAction::MediaStop,
            RepeatPolicy::Disabled,
        ),
        (
            keysyms::KEY_XF86AudioNext,
            AstreaSystemAction::MediaNext,
            RepeatPolicy::Disabled,
        ),
        (
            keysyms::KEY_XF86AudioPrev,
            AstreaSystemAction::MediaPrevious,
            RepeatPolicy::Disabled,
        ),
        (
            keysyms::KEY_XF86AudioRewind,
            AstreaSystemAction::MediaRewind,
            RepeatPolicy::Disabled,
        ),
        (
            keysyms::KEY_XF86AudioForward,
            AstreaSystemAction::MediaFastForward,
            RepeatPolicy::Disabled,
        ),
        (
            keysyms::KEY_XF86MonBrightnessUp,
            AstreaSystemAction::DisplayBrightnessUp,
            RepeatPolicy::Enabled,
        ),
        (
            keysyms::KEY_XF86MonBrightnessDown,
            AstreaSystemAction::DisplayBrightnessDown,
            RepeatPolicy::Enabled,
        ),
        (
            keysyms::KEY_XF86KbdBrightnessUp,
            AstreaSystemAction::KeyboardBrightnessUp,
            RepeatPolicy::Enabled,
        ),
        (
            keysyms::KEY_XF86KbdBrightnessDown,
            AstreaSystemAction::KeyboardBrightnessDown,
            RepeatPolicy::Enabled,
        ),
        (
            keysyms::KEY_XF86KbdLightOnOff,
            AstreaSystemAction::ToggleKeyboardBacklight,
            RepeatPolicy::Disabled,
        ),
        (
            keysyms::KEY_XF86TouchpadToggle,
            AstreaSystemAction::ToggleTouchpad,
            RepeatPolicy::Disabled,
        ),
    ] {
        specs.push(BindingSpec {
            modifiers: ModifierMask::EMPTY,
            trigger: BindingTrigger::Press,
            input: BindingInput::KeySym(BindingKeySym::new(keysym)),
            action: BindingActionDefinition::SystemAction(action),
            repeat,
            inhibition: InhibitionPolicy::Bypass,
            reserved: true,
        });
    }

    specs
}

#[cfg(test)]
mod tests {
    use super::*;
    use oblivion_one::shortcut_control::Chord;
    use oblivion_one::wm::SPECIAL_WORKSPACE_COUNT;

    fn action_for_match<'a>(
        manager: &'a AstreaBindingManager,
        matched: AstreaBindingMatch,
    ) -> Option<&'a BindingActionDefinition> {
        match matched {
            AstreaBindingMatch::Consumed { action, .. } => manager.action_catalog().action(action),
            AstreaBindingMatch::Pass => None,
        }
    }

    #[test]
    fn agent_shortcuts_are_reserved_and_press_only() {
        for (key, action) in [
            (AGENT_CONFIRM_KEY, BindingActionDefinition::AgentConfirm),
            (AGENT_STOP_KEY, BindingActionDefinition::AgentStop),
        ] {
            let mut manager = AstreaBindingManager::default();
            let held = ModifierMask::SUPER | ModifierMask::SHIFT;
            // Reserved bindings survive a shortcut inhibitor.
            let matched = manager.handle_key(held, key, true, false, true);
            assert_eq!(action_for_match(&manager, matched), Some(&action));
            for modifiers in [ModifierMask::EMPTY, ModifierMask::SUPER, ModifierMask::SHIFT] {
                let mut manager = AstreaBindingManager::default();
                assert_eq!(
                    manager.handle_key(modifiers, key, true, false, false),
                    AstreaBindingMatch::Pass
                );
            }
        }
    }

    #[test]
    fn lock_shortcut_is_reserved_press_only_and_disabled_while_locked() {
        let mut manager = AstreaBindingManager::default();
        let matched = manager.handle_key(ModifierMask::SUPER, KEY_L, true, false, true);
        assert_eq!(action_for_match(&manager, matched), Some(&BindingActionDefinition::LockSession));
        for (modifiers, pressed, repeat) in [
            (ModifierMask::SUPER, false, false),
            (ModifierMask::SUPER, true, true),
            (ModifierMask::SUPER | ModifierMask::SHIFT, true, false),
            (ModifierMask::EMPTY, true, false),
        ] {
            assert_eq!(manager.handle_key(modifiers, KEY_L, pressed, repeat, false), AstreaBindingMatch::Pass);
        }
        manager.set_session_locked(true);
        assert_eq!(manager.handle_key(ModifierMask::SUPER, KEY_L, true, false, true), AstreaBindingMatch::Pass);
    }

    #[test]
    fn default_workspace_bindings_are_typed_non_repeating_and_not_reserved() {
        let mut manager = AstreaBindingManager::default();
        let matched = manager.handle_key(ModifierMask::SUPER, KEY_0, true, false, false);
        assert_eq!(
            action_for_match(&manager, matched),
            Some(&BindingActionDefinition::SwitchWorkspace(
                WorkspaceId::new(10).unwrap()
            ))
        );
        assert_eq!(
            manager.handle_key(ModifierMask::SUPER, KEY_0, true, true, false),
            AstreaBindingMatch::Pass
        );
        let matched = manager.handle_key(
            ModifierMask::SUPER | ModifierMask::SHIFT,
            KEY_4,
            true,
            false,
            false,
        );
        assert_eq!(
            action_for_match(&manager, matched),
            Some(&BindingActionDefinition::MoveFocusedWindowToWorkspace(
                WorkspaceId::new(4).unwrap()
            ))
        );
    }

    #[test]
    fn default_pointer_bindings_keep_move_resize_and_inhibition_policy() {
        let mut manager = AstreaBindingManager::default();

        for (button, expected) in [
            (BTN_LEFT, BindingActionDefinition::BeginMove),
            (BTN_RIGHT, BindingActionDefinition::BeginResize),
        ] {
            let matched =
                manager.handle_pointer_button(ModifierMask::SUPER, u32::from(button), true, false);
            assert_eq!(action_for_match(&manager, matched), Some(&expected));
            assert_eq!(
                manager.handle_pointer_button(ModifierMask::SUPER, u32::from(button), true, true,),
                AstreaBindingMatch::Pass
            );
        }
    }

    #[test]
    fn session_switch_bindings_keep_their_reserved_modifier_boundary() {
        let mut manager = AstreaBindingManager::default();
        let matched = manager.handle_key(
            ModifierMask::CTRL | ModifierMask::SHIFT | ModifierMask::ALT,
            KEY_1,
            true,
            false,
            true,
        );
        assert!(matches!(
            action_for_match(&manager, matched),
            Some(BindingActionDefinition::LaunchSessionCommand { index: 1, .. })
        ));
    }

    #[test]
    fn numbered_special_workspace_bindings_use_super_alt_digits() {
        let mut manager = AstreaBindingManager::default();
        let special_three = SpecialWorkspaceId::new(3).expect("non-zero special workspace");
        let special_four = SpecialWorkspaceId::new(4).expect("non-zero special workspace");

        let matched = manager.handle_key(
            ModifierMask::SUPER | ModifierMask::ALT,
            KEY_3,
            true,
            false,
            false,
        );
        assert_eq!(
            action_for_match(&manager, matched),
            Some(&BindingActionDefinition::ToggleSpecialWorkspace(
                special_three
            ))
        );
        let matched = manager.handle_key(
            ModifierMask::SUPER | ModifierMask::ALT | ModifierMask::SHIFT,
            KEY_4,
            true,
            false,
            false,
        );
        assert_eq!(
            action_for_match(&manager, matched),
            Some(&BindingActionDefinition::MoveFocusedWindowToOrFromSpecialWorkspace(special_four))
        );
        for special_number in 2..=SPECIAL_WORKSPACE_COUNT {
            let special = SpecialWorkspaceId::new(special_number).expect("non-zero special");
            let key = KEY_1 + u16::try_from(special_number - 1).unwrap();
            let matched = manager.handle_key(
                ModifierMask::SUPER | ModifierMask::ALT,
                key,
                true,
                false,
                false,
            );
            assert_eq!(
                action_for_match(&manager, matched),
                Some(&BindingActionDefinition::ToggleSpecialWorkspace(special))
            );
        }
        assert_eq!(
            manager.handle_key(
                ModifierMask::SUPER | ModifierMask::ALT,
                KEY_3,
                true,
                true,
                false
            ),
            AstreaBindingMatch::Pass
        );
    }

    #[test]
    fn special_workspace_bindings_are_press_only_exact_and_inhibition_aware() {
        let mut manager = AstreaBindingManager::default();
        let matched = manager.handle_key(ModifierMask::SUPER, KEY_S, true, false, false);
        assert_eq!(
            action_for_match(&manager, matched),
            Some(&BindingActionDefinition::ToggleSpecialWorkspace(
                SpecialWorkspaceId::DEFAULT
            ))
        );
        assert_eq!(
            manager.handle_key(ModifierMask::SUPER, KEY_S, true, true, false),
            AstreaBindingMatch::Pass
        );
        let matched = manager.handle_key(
            ModifierMask::SUPER | ModifierMask::SHIFT,
            KEY_S,
            true,
            false,
            false,
        );
        assert_eq!(
            action_for_match(&manager, matched),
            Some(
                &BindingActionDefinition::MoveFocusedWindowToOrFromSpecialWorkspace(
                    SpecialWorkspaceId::DEFAULT
                )
            )
        );
        assert_eq!(
            manager.handle_key(ModifierMask::SUPER, KEY_S, true, false, true),
            AstreaBindingMatch::Pass
        );
        assert_eq!(
            manager.handle_key(ModifierMask::SUPER, KEY_S, false, false, false),
            AstreaBindingMatch::Pass
        );
    }

    #[test]
    fn every_changeable_shortcut_runs_something() {
        for shortcut in SHORTCUTS {
            for chord in shortcut.defaults() {
                for (number, _) in shortcut.combinations(&chord) {
                    assert!(shortcut_action(shortcut.id, number).is_some(), "{}", shortcut.id);
                }
            }
        }
    }

    fn changed(id: &str, modifiers: Vec<Modifier>, key: u16) -> AstreaBindingManager {
        let configuration = ShortcutConfiguration::default()
            .with(id, Some(vec![Chord { modifiers, key }]), true)
            .unwrap();
        let mut manager = AstreaBindingManager::default();
        manager.set_shortcuts(&configuration);
        manager
    }

    #[test]
    fn a_moved_shortcut_leaves_its_old_keys_free() {
        let mut manager = changed("files", vec![Modifier::Ctrl, Modifier::Super], KEY_F);
        assert_eq!(
            manager.handle_key(ModifierMask::SUPER, KEY_E, true, false, false),
            AstreaBindingMatch::Pass
        );
        let held = ModifierMask::CTRL | ModifierMask::SUPER;
        let matched = manager.handle_key(held, KEY_F, true, false, false);
        assert_eq!(
            action_for_match(&manager, matched),
            Some(&BindingActionDefinition::LaunchDefaultApp {
                app: DefaultApp::Files,
                factory: astrea_explorer_launch_command(),
            })
        );
    }

    #[test]
    fn ones_own_shortcut_runs_its_command_but_not_while_locked() {
        let chord = Chord {
            modifiers: vec![Modifier::Super],
            key: KEY_E,
        };
        let configuration = ShortcutConfiguration::default()
            .with_custom(None, "Mine", "notify-send hi")
            .and_then(|own| own.with("custom-1", Some(vec![chord]), true))
            .unwrap();
        let mut manager = AstreaBindingManager::default();
        manager.set_shortcuts(&configuration);
        let matched = manager.handle_key(ModifierMask::SUPER, KEY_E, true, false, false);
        assert_eq!(
            action_for_match(&manager, matched),
            Some(&BindingActionDefinition::LaunchCommand(vec![
                "notify-send".to_string(),
                "hi".to_string()
            ]))
        );
        manager.handle_key(ModifierMask::SUPER, KEY_E, false, false, false);
        manager.set_session_locked(true);
        let locked = manager.handle_key(ModifierMask::SUPER, KEY_E, true, false, false);
        assert_eq!(action_for_match(&manager, locked), None);
    }

    #[test]
    fn super_n_writes_a_quick_note() {
        const KEY_N: u16 = 49;
        let mut manager = AstreaBindingManager::default();
        let matched = manager.handle_key(ModifierMask::SUPER, KEY_N, true, false, false);
        assert_eq!(
            action_for_match(&manager, matched),
            Some(&BindingActionDefinition::LaunchCommand(vec![
                "astrea-editor".to_string(),
                "--quick".to_string()
            ]))
        );
    }

    #[test]
    fn the_switcher_waits_on_the_modifier_it_was_opened_with() {
        let mut manager = changed("switch_windows", vec![Modifier::Super], KEY_TAB);
        let back = ModifierMask::SUPER | ModifierMask::SHIFT;
        for held in [ModifierMask::SUPER, back] {
            assert!(matches!(
                manager.handle_key(held, KEY_TAB, true, false, false),
                AstreaBindingMatch::Consumed { .. }
            ));
        }
        for other in [ModifierMask::SHIFT, ModifierMask::ALT] {
            assert_eq!(manager.handle_modifier_release(other), AstreaBindingMatch::Pass);
        }
        let matched = manager.handle_modifier_release(ModifierMask::SUPER);
        assert!(matches!(
            action_for_match(&manager, matched),
            Some(BindingActionDefinition::EmitShortcut { name, .. }) if name == "alt_tab_commit"
        ));
    }

    #[test]
    fn super_alone_opens_nothing_once_the_start_menu_has_other_keys() {
        let mut manager = changed("start_menu", vec![Modifier::Super], KEY_Z);
        manager.arm_super_tap(false, false);
        assert_eq!(
            manager.handle_modifier_release(ModifierMask::SUPER),
            AstreaBindingMatch::Pass
        );
        let matched = manager.handle_key(ModifierMask::SUPER, KEY_Z, true, false, false);
        assert!(matches!(
            action_for_match(&manager, matched),
            Some(BindingActionDefinition::EmitShortcut { name, .. }) if name == "start_menu_toggle"
        ));
    }

    #[test]
    fn special_workspace_launch_on_empty_table_only_launches_kitty_on_special_two() {
        let special = |value| SpecialWorkspaceId::new(value).expect("non-zero special workspace");
        assert_eq!(
            special_workspace_launch_on_empty(special(2)),
            Some(vec!["kitty".to_string()])
        );
        for value in [1, 3, 4] {
            assert_eq!(special_workspace_launch_on_empty(special(value)), None);
        }
    }
}
