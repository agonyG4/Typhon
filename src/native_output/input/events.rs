use super::*;
use oblivion_one::wm::{SpecialWorkspaceId, WorkspaceId};

pub(crate) const WAYLAND_SCROLL_LINE_DISTANCE: f64 = 15.0;
pub(crate) const EV_KEY: u16 = 0x01;
pub(crate) const EV_REL: u16 = 0x02;
pub(crate) const KEY_1: u16 = 2;
pub(crate) const KEY_2: u16 = 3;
pub(crate) const KEY_3: u16 = 4;
#[cfg(test)]
pub(crate) const KEY_4: u16 = 5;
#[cfg(test)]
pub(crate) const KEY_0: u16 = 11;
#[cfg(test)]
pub(crate) const KEY_TAB: u16 = 15;
#[cfg(test)]
pub(crate) const KEY_Q: u16 = 16;
#[cfg(test)]
pub(crate) const KEY_E: u16 = 18;
#[cfg(test)]
pub(crate) const KEY_L: u16 = 38;
#[cfg(test)]
pub(crate) const KEY_A: u16 = 30;
#[cfg(test)]
pub(crate) const KEY_P: u16 = 25;
#[cfg(test)]
pub(crate) const KEY_S: u16 = 31;
pub(crate) const KEY_LEFTCTRL: u16 = 29;
#[cfg(test)]
pub(crate) const KEY_F: u16 = 33;
#[cfg(test)]
pub(crate) const KEY_V: u16 = 47;
pub(crate) const KEY_LEFTSHIFT: u16 = 42;
#[cfg(test)]
pub(crate) const KEY_CAPSLOCK: u16 = 58;
#[cfg(test)]
pub(crate) const KEY_Z: u16 = 44;
#[cfg(test)]
pub(crate) const KEY_C: u16 = 46;
pub(crate) const KEY_RIGHTSHIFT: u16 = 54;
pub(crate) const KEY_LEFTALT: u16 = 56;
#[cfg(test)]
pub(crate) const KEY_SYSRQ: u16 = 99;
#[cfg(test)]
pub(crate) const KEY_SPACE: u16 = 57;
pub(crate) const KEY_F1: u16 = 59;
pub(crate) const KEY_F2: u16 = 60;
pub(crate) const KEY_F3: u16 = 61;
pub(crate) const KEY_F4: u16 = 62;
pub(crate) const KEY_F5: u16 = 63;
pub(crate) const KEY_F6: u16 = 64;
pub(crate) const KEY_F7: u16 = 65;
pub(crate) const KEY_F8: u16 = 66;
pub(crate) const KEY_F9: u16 = 67;
pub(crate) const KEY_F10: u16 = 68;
pub(crate) const KEY_F11: u16 = 87;
pub(crate) const KEY_F12: u16 = 88;
pub(crate) const KEY_RIGHTCTRL: u16 = 97;
pub(crate) const KEY_RIGHTALT: u16 = 100;
#[cfg(test)]
pub(crate) const KEY_UP: u16 = 103;
#[cfg(test)]
pub(crate) const KEY_DOWN: u16 = 108;
pub(crate) const KEY_LEFTMETA: u16 = 125;
pub(crate) const KEY_RIGHTMETA: u16 = 126;
pub(crate) const BTN_LEFT: u16 = 0x110;
pub(crate) const BTN_RIGHT: u16 = 0x111;
pub(crate) const BTN_MIDDLE: u16 = 0x112;
pub(crate) const REL_X: u16 = 0x00;
pub(crate) const REL_Y: u16 = 0x01;
pub(crate) const REL_HWHEEL: u16 = 0x06;
pub(crate) const REL_WHEEL: u16 = 0x08;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeKeyboardEvent {
    pub(crate) key: u32,
    pub(crate) pressed: bool,
}

impl NativeKeyboardEvent {
    pub(crate) const fn new(key: u16, pressed: bool) -> Self {
        Self {
            key: key as u32,
            pressed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativePointerButtonDelivery {
    Client,
    Compositor,
}

impl NativePointerButtonDelivery {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Client => "client",
            Self::Compositor => "compositor",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct NativePointerButtonEvent {
    pub(crate) button: u32,
    pub(crate) pressed: bool,
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) output_width: u32,
    pub(crate) output_height: u32,
    pub(crate) delivery: NativePointerButtonDelivery,
}

impl NativePointerButtonEvent {
    #[cfg(test)]
    pub(crate) const fn new_at(
        button: u32,
        pressed: bool,
        x: f64,
        y: f64,
        output_width: u32,
        output_height: u32,
    ) -> Self {
        Self::new_at_with_delivery(
            button,
            pressed,
            x,
            y,
            output_width,
            output_height,
            NativePointerButtonDelivery::Client,
        )
    }

    pub(crate) const fn new_at_with_delivery(
        button: u32,
        pressed: bool,
        x: f64,
        y: f64,
        output_width: u32,
        output_height: u32,
        delivery: NativePointerButtonDelivery,
    ) -> Self {
        Self {
            button,
            pressed,
            x,
            y,
            output_width,
            output_height,
            delivery,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RelativeMotion {
    pub(crate) dx: f64,
    pub(crate) dy: f64,
    pub(crate) dx_unaccelerated: f64,
    pub(crate) dy_unaccelerated: f64,
}

impl RelativeMotion {
    pub(crate) const fn accelerated_only(dx: f64, dy: f64) -> Self {
        Self {
            dx,
            dy,
            dx_unaccelerated: dx,
            dy_unaccelerated: dy,
        }
    }

    pub(crate) const fn is_zero(self) -> bool {
        self.dx == 0.0
            && self.dy == 0.0
            && self.dx_unaccelerated == 0.0
            && self.dy_unaccelerated == 0.0
    }

    pub(crate) const fn add(self, other: Self) -> Self {
        Self {
            dx: self.dx + other.dx,
            dy: self.dy + other.dy,
            dx_unaccelerated: self.dx_unaccelerated + other.dx_unaccelerated,
            dy_unaccelerated: self.dy_unaccelerated + other.dy_unaccelerated,
        }
    }
}

impl From<RelativeMotion> for CompositorRelativePointerMotion {
    fn from(motion: RelativeMotion) -> Self {
        Self {
            dx: motion.dx,
            dy: motion.dy,
            dx_unaccelerated: motion.dx_unaccelerated,
            dy_unaccelerated: motion.dy_unaccelerated,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PointerMotionSample {
    pub(crate) timestamp_usec: u64,
    pub(crate) absolute: Option<(f64, f64)>,
    pub(crate) relative: Option<RelativeMotion>,
}

impl PointerMotionSample {
    pub(crate) const fn relative(timestamp_usec: u64, relative: RelativeMotion) -> Self {
        Self {
            timestamp_usec,
            absolute: None,
            relative: Some(relative),
        }
    }

    pub(crate) const fn absolute(timestamp_usec: u64, x: f64, y: f64) -> Self {
        Self {
            timestamp_usec,
            absolute: Some((x, y)),
            relative: None,
        }
    }

    pub(crate) fn coalesce(self, other: Self) -> Option<Self> {
        match (self.absolute, self.relative, other.absolute, other.relative) {
            (None, Some(left), None, Some(right)) => {
                Some(Self::relative(other.timestamp_usec, left.add(right)))
            }
            (Some(_), None, Some((x, y)), None) => Some(Self::absolute(other.timestamp_usec, x, y)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeKeyboardInputEvent {
    Key {
        device: KeyboardDeviceId,
        code: u16,
        pressed: bool,
    },
    SourceRemoved {
        device: KeyboardDeviceId,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum NativeHardwareInputEvent {
    Keyboard(NativeKeyboardInputEvent),
    PointerButton { button: u32, pressed: bool },
    PointerMotion(PointerMotionSample),
    PointerAxis(PointerAxisFrame),
    PointerGesture(oblivion_one::compositor::PointerGestureEvent),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum NativeWindowAction {
    BeginMove {
        x: f64,
        y: f64,
        trigger_button: Option<u32>,
    },
    BeginResize {
        x: f64,
        y: f64,
        trigger_button: Option<u32>,
    },
    UpdateInteraction {
        x: f64,
        y: f64,
    },
    EndInteraction,
    EndModifierInteraction { trigger_button: u32 },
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
    MoveFocusedWindowBetweenSpecialWorkspaces(SpecialWorkspaceId),
}

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AstreaShortcutEvent {
    pub(crate) namespace: String,
    pub(crate) name: String,
    pub(crate) phase: AstreaShortcutPhase,
}

#[cfg(test)]
impl AstreaShortcutEvent {
    pub(crate) fn pressed(namespace: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            namespace: namespace.into(),
            name: name.into(),
            phase: AstreaShortcutPhase::Pressed,
        }
    }
}

impl NativeHardwareInputEvent {
    pub(crate) fn is_meaningful_user_activity(self) -> bool {
        match self {
            Self::Keyboard(NativeKeyboardInputEvent::Key { .. }) => true,
            Self::Keyboard(NativeKeyboardInputEvent::SourceRemoved { .. }) => false,
            Self::PointerButton { .. } => true,
            Self::PointerMotion(sample) => {
                sample.absolute.is_some() || sample.relative.is_some_and(|motion| !motion.is_zero())
            }
            Self::PointerAxis(frame) => {
                pointer_axis_component_has_activity(frame.horizontal)
                    || pointer_axis_component_has_activity(frame.vertical)
            }
            Self::PointerGesture(_) => true,
        }
    }

    pub(crate) const fn may_change_pointer_constraints(self) -> bool {
        matches!(self, Self::Keyboard(_) | Self::PointerButton { .. })
    }

    pub(crate) const fn timestamp_usec(self) -> Option<u64> {
        match self {
            Self::PointerMotion(sample) => Some(sample.timestamp_usec),
            Self::Keyboard(_) | Self::PointerButton { .. } => None,
            Self::PointerAxis(frame) => Some(frame.timestamp_usec),
            Self::PointerGesture(event) => Some(event.timestamp_usec()),
        }
    }

    pub(crate) fn from_linux_event(
        event: LinuxInputEvent,
        keyboard_device: Option<KeyboardDeviceId>,
    ) -> Option<Self> {
        match event.type_ {
            EV_KEY if event.value == 2 => None,
            EV_KEY if is_pointer_button(event.code) => Some(Self::PointerButton {
                button: u32::from(event.code),
                pressed: event.value != 0,
            }),
            EV_KEY => Some(Self::Keyboard(NativeKeyboardInputEvent::Key {
                device: keyboard_device?,
                code: event.code,
                pressed: event.value != 0,
            })),
            EV_REL => match event.code {
                REL_X => Some(Self::PointerMotion(PointerMotionSample::relative(
                    linux_input_event_time_usec(event),
                    RelativeMotion::accelerated_only(f64::from(event.value), 0.0),
                ))),
                REL_Y => Some(Self::PointerMotion(PointerMotionSample::relative(
                    linux_input_event_time_usec(event),
                    RelativeMotion::accelerated_only(0.0, f64::from(event.value)),
                ))),
                REL_WHEEL => Some(Self::PointerAxis(PointerAxisFrame {
                    timestamp_usec: linux_input_event_time_usec(event),
                    source: PointerAxisSource::Wheel,
                    horizontal: PointerAxisComponent::absent(),
                    vertical: PointerAxisComponent::continuous(
                        -f64::from(event.value) * WAYLAND_SCROLL_LINE_DISTANCE,
                    ),
                })),
                REL_HWHEEL => Some(Self::PointerAxis(PointerAxisFrame {
                    timestamp_usec: linux_input_event_time_usec(event),
                    source: PointerAxisSource::WheelTilt,
                    horizontal: PointerAxisComponent::continuous(
                        f64::from(event.value) * WAYLAND_SCROLL_LINE_DISTANCE,
                    ),
                    vertical: PointerAxisComponent::absent(),
                })),
                _ => None,
            },
            _ => None,
        }
    }
}

fn pointer_axis_component_has_activity(component: PointerAxisComponent) -> bool {
    component.continuous.is_some_and(|value| value != 0.0)
        || component.value120.is_some_and(|value| value != 0)
        || component.discrete.is_some_and(|value| value != 0)
        || component.stopped
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct NativeInputEffect {
    pub(crate) redraw_requested: bool,
    pub(crate) visual_redraw_requested: bool,
    pub(crate) exit_requested: bool,
    pub(crate) cursor_moved: bool,
    pub(crate) cursor_position: Option<(i32, i32)>,
    pub(crate) keyboard_events: Vec<NativeKeyboardEvent>,
    pub(crate) keyboard_actions: Vec<NativeKeyboardAction>,
    pub(crate) pointer_motion: Option<(f64, f64)>,
    pub(crate) pointer_motion_usec: Option<u64>,
    pub(crate) relative_motion: Option<RelativeMotion>,
    pub(crate) pointer_buttons: Vec<NativePointerButtonEvent>,
    pub(crate) pointer_axis: Option<PointerAxisFrame>,
    pub(crate) pointer_gestures: Vec<oblivion_one::compositor::PointerGestureEvent>,
    pub(crate) window_actions: Vec<NativeWindowAction>,
    pub(crate) binding_action_invocations: BindingActionInvocations,
    pub(crate) launch_command: Option<Vec<String>>,
    pub(crate) launch_source: Option<NativeLaunchSource>,
    pub(crate) vt_switch: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeKeyboardAction {
    PhysicalOnly(NativeKeyboardEvent),
    PhysicalAndClient(NativeKeyboardEvent),
    ClientOnly(NativeKeyboardEvent),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) enum NativePointerConstraintState {
    #[default]
    None,
    Locked {
        anchor: CompositorOutputPosition,
    },
    Confined {
        region: OutputRegion,
    },
}

impl NativePointerConstraintState {
    pub(crate) const fn locked(&self) -> bool {
        matches!(self, Self::Locked { .. })
    }

    pub(crate) fn constrain_position(
        &self,
        position: CompositorOutputPosition,
    ) -> CompositorOutputPosition {
        match self {
            Self::None | Self::Locked { .. } => position,
            Self::Confined { region } => region.closest_point(position),
        }
    }
}

impl NativeInputEffect {
    pub(crate) fn append(&mut self, mut other: Self) {
        self.redraw_requested |= other.redraw_requested;
        self.visual_redraw_requested |= other.visual_redraw_requested;
        self.exit_requested |= other.exit_requested;
        self.cursor_moved |= other.cursor_moved;
        if other.cursor_position.is_some() {
            self.cursor_position = other.cursor_position;
        }
        if self.keyboard_actions.is_empty() && !self.keyboard_events.is_empty() {
            self.keyboard_actions = self
                .keyboard_events
                .iter()
                .copied()
                .map(NativeKeyboardAction::PhysicalAndClient)
                .collect();
        }
        if other.keyboard_actions.is_empty() && !other.keyboard_events.is_empty() {
            other.keyboard_actions = other
                .keyboard_events
                .iter()
                .copied()
                .map(NativeKeyboardAction::PhysicalAndClient)
                .collect();
        }
        self.keyboard_events.append(&mut other.keyboard_events);
        self.keyboard_actions.append(&mut other.keyboard_actions);
        if other.pointer_motion.is_some() {
            self.pointer_motion = other.pointer_motion;
        }
        if other.pointer_motion_usec.is_some() {
            self.pointer_motion_usec = other.pointer_motion_usec;
        }
        if other.relative_motion.is_some() {
            self.relative_motion = other.relative_motion;
        }
        self.pointer_buttons.append(&mut other.pointer_buttons);
        if other.pointer_axis.is_some() {
            self.pointer_axis = other.pointer_axis;
        }
        self.pointer_gestures.append(&mut other.pointer_gestures);
        self.window_actions.append(&mut other.window_actions);
        self.binding_action_invocations
            .append(&mut other.binding_action_invocations);
        if other.launch_command.is_some() {
            self.launch_command = other.launch_command;
            self.launch_source = other.launch_source;
        }
        if other.vt_switch.is_some() {
            self.vt_switch = other.vt_switch;
        }
    }

    pub(crate) fn record_keyboard_physical_event(&mut self, event: NativeKeyboardEvent) -> usize {
        let index = self.keyboard_actions.len();
        self.keyboard_actions
            .push(NativeKeyboardAction::PhysicalOnly(event));
        index
    }

    pub(crate) fn forward_keyboard_event(
        &mut self,
        event: NativeKeyboardEvent,
        current_state_action: Option<usize>,
    ) {
        if let Some(index) = current_state_action {
            debug_assert!(matches!(
                self.keyboard_actions.get(index),
                Some(NativeKeyboardAction::PhysicalOnly(_))
            ));
            let state_event = self.keyboard_actions.remove(index);
            let NativeKeyboardAction::PhysicalOnly(state_event) = state_event else {
                unreachable!("current keyboard action must be a physical transition");
            };
            debug_assert_eq!(state_event, event);
            self.keyboard_actions
                .push(NativeKeyboardAction::PhysicalAndClient(event));
        } else {
            self.keyboard_actions
                .push(NativeKeyboardAction::ClientOnly(event));
        }
        self.keyboard_events.push(event);
    }

    pub(crate) fn forward_keyboard_event_client_only(&mut self, event: NativeKeyboardEvent) {
        self.keyboard_actions
            .push(NativeKeyboardAction::ClientOnly(event));
        self.keyboard_events.push(event);
    }

    pub(crate) fn request_redraw(&mut self) {
        self.redraw_requested = true;
    }

    pub(crate) fn request_visual_redraw(&mut self) {
        self.redraw_requested = true;
        self.visual_redraw_requested = true;
    }

    pub(crate) fn mark_cursor_moved(&mut self, cursor_x: f64, cursor_y: f64) {
        self.cursor_moved = true;
        self.cursor_position = Some((cursor_x.round() as i32, cursor_y.round() as i32));
        self.request_redraw();
    }

    pub(crate) fn requires_frame_repaint(&self, cursor_mode: NativeCursorRenderMode) -> bool {
        if !self.redraw_requested {
            return false;
        }
        self.visual_redraw_requested || (cursor_mode.is_software() && self.cursor_moved)
    }
}

#[cfg(test)]
mod user_activity_tests {
    use super::*;

    #[test]
    fn normalized_key_transitions_are_activity_and_raw_repeat_is_dropped() {
        let device = KeyboardDeviceId::from_raw(1).unwrap();
        let key_event = |pressed| {
            NativeHardwareInputEvent::Keyboard(NativeKeyboardInputEvent::Key {
                device,
                code: 30,
                pressed,
            })
        };
        assert!(key_event(true).is_meaningful_user_activity());
        assert!(key_event(false).is_meaningful_user_activity());
        let repeat = LinuxInputEvent {
            _time: libc::timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            type_: EV_KEY,
            code: 30,
            value: 2,
        };
        assert!(NativeHardwareInputEvent::from_linux_event(repeat, Some(device)).is_none());
        assert!(
            !NativeHardwareInputEvent::Keyboard(NativeKeyboardInputEvent::SourceRemoved { device })
                .is_meaningful_user_activity()
        );
    }

    #[test]
    fn native_input_activity_ignores_zero_motion_and_axis_samples() {
        assert!(
            !NativeHardwareInputEvent::PointerMotion(PointerMotionSample::relative(
                0,
                RelativeMotion::accelerated_only(0.0, 0.0),
            ))
            .is_meaningful_user_activity()
        );
        assert!(
            NativeHardwareInputEvent::PointerMotion(PointerMotionSample::relative(
                0,
                RelativeMotion::accelerated_only(1.0, 0.0),
            ))
            .is_meaningful_user_activity()
        );
        assert!(
            !NativeHardwareInputEvent::PointerAxis(PointerAxisFrame::unknown(0, 0.0, 0.0))
                .is_meaningful_user_activity()
        );
        assert!(
            NativeHardwareInputEvent::PointerAxis(PointerAxisFrame::unknown(0, 1.0, 0.0))
                .is_meaningful_user_activity()
        );
    }
}
