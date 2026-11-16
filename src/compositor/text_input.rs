//! Text input and input methods:
//!
//! - `zwp_text_input_manager_v3` (version 2): text fields in clients. A text
//!   input enters the surface that has keyboard focus; the one that is
//!   enabled on it is the *active* text input of the seat.
//! - `zwp_input_method_manager_v2`: one input method (fcitx5, ibus, a virtual
//!   keyboard) relays its preedit/commit strings to the active text input
//!   and may grab the keyboard while a text input is active. A second input
//!   method gets `unavailable`.
//! - `zwp_virtual_keyboard_manager_v1`: keys from an input method (or an
//!   on-screen keyboard) delivered to the focused client, bypassing the grab
//!   so forwarded keys do not loop back into the input method.
//!
//! Input popup surfaces are accepted and told where the cursor is, but are
//! not drawn yet.

use std::collections::HashSet;
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicBool, Ordering};

use wayland_protocols::wp::text_input::zv3::server::{
    zwp_text_input_manager_v3, zwp_text_input_v3,
};
use wayland_protocols_misc::zwp_input_method_v2::server::{
    zwp_input_method_keyboard_grab_v2, zwp_input_method_manager_v2, zwp_input_method_v2,
    zwp_input_popup_surface_v2,
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::server::{
    zwp_virtual_keyboard_manager_v1, zwp_virtual_keyboard_v1,
};

use super::*;

type CursorRectangle = (i32, i32, i32, i32);

/// Committed state of an enabled text input.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TextFieldState {
    surrounding: Option<(String, i32, i32)>,
    change_cause: zwp_text_input_v3::ChangeCause,
    content_hint: zwp_text_input_v3::ContentHint,
    content_purpose: zwp_text_input_v3::ContentPurpose,
    cursor_rectangle: Option<CursorRectangle>,
}

impl Default for TextFieldState {
    fn default() -> Self {
        Self {
            surrounding: None,
            change_cause: zwp_text_input_v3::ChangeCause::InputMethod,
            content_hint: zwp_text_input_v3::ContentHint::None,
            content_purpose: zwp_text_input_v3::ContentPurpose::Normal,
            cursor_rectangle: None,
        }
    }
}

#[derive(Debug, Default)]
struct TextFieldPending {
    enable: Option<bool>,
    surrounding: Option<(String, i32, i32)>,
    change_cause: Option<zwp_text_input_v3::ChangeCause>,
    content_type: Option<(
        zwp_text_input_v3::ContentHint,
        zwp_text_input_v3::ContentPurpose,
    )>,
    cursor_rectangle: Option<CursorRectangle>,
}

#[derive(Debug)]
struct TextInputRecord {
    resource: zwp_text_input_v3::ZwpTextInputV3,
    entered: Option<wl_surface::WlSurface>,
    enabled: bool,
    state: TextFieldState,
    pending: TextFieldPending,
    commits: u32,
}

#[derive(Debug, Default)]
struct InputMethodPending {
    commit_string: Option<String>,
    preedit: Option<(String, i32, i32)>,
    delete_surrounding: Option<(u32, u32)>,
}

#[derive(Debug)]
struct KeyboardGrab {
    resource: zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2,
    /// Keys whose press went to the grab; their release follows.
    pressed: HashSet<u32>,
}

#[derive(Debug)]
struct InputMethodRecord {
    resource: zwp_input_method_v2::ZwpInputMethodV2,
    pending: InputMethodPending,
    grab: Option<KeyboardGrab>,
    popups: Vec<zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2>,
}

#[derive(Debug, Default)]
pub(super) struct TextInputRuntime {
    text_inputs: Vec<TextInputRecord>,
    /// The enabled text input on the keyboard-focused surface.
    active: Option<ObjectId>,
    input_method: Option<InputMethodRecord>,
    /// Set while a virtual-keyboard key is delivered.
    virtual_key_bypass: bool,
}

impl TextInputRuntime {
    fn record_mut(&mut self, id: &ObjectId) -> Option<&mut TextInputRecord> {
        self.text_inputs
            .iter_mut()
            .find(|record| record.resource.id() == *id)
    }

    fn input_method(&self) -> Option<&InputMethodRecord> {
        self.input_method
            .as_ref()
            .filter(|input_method| input_method.resource.is_alive())
    }

    fn is_primary_input_method(&self, resource: &zwp_input_method_v2::ZwpInputMethodV2) -> bool {
        self.input_method
            .as_ref()
            .is_some_and(|input_method| input_method.resource.id() == resource.id())
    }
}

#[derive(Debug, Default)]
pub(super) struct VirtualKeyboardData {
    keymap_set: AtomicBool,
}

pub(super) fn register_text_input_globals(display: &DisplayHandle) {
    display
        .create_global::<CompositorState, zwp_text_input_manager_v3::ZwpTextInputManagerV3, _>(
            protocols::versions::ZWP_TEXT_INPUT_MANAGER_V3,
            (),
        );
    display.create_global::<CompositorState, zwp_input_method_manager_v2::ZwpInputMethodManagerV2, _>(
        protocols::versions::ZWP_INPUT_METHOD_MANAGER_V2,
        (),
    );
    display.create_global::<
        CompositorState,
        zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
        _,
    >(protocols::versions::ZWP_VIRTUAL_KEYBOARD_MANAGER_V1, ());
}

fn same_client(a: &impl Resource, b: &impl Resource) -> bool {
    match (a.client(), b.client()) {
        (Some(a), Some(b)) => a.id() == b.id(),
        _ => false,
    }
}

impl CompositorState {
    /// Follow keyboard focus: leave the old surface (deactivating the input
    /// method if its text input was active) and enter the new one.
    pub(in crate::compositor) fn text_input_focus_changed(&mut self) {
        let focus = self.keyboard_surface.clone().filter(Resource::is_alive);
        self.text_input
            .text_inputs
            .retain(|record| record.resource.is_alive());
        let mut deactivate = false;
        for record in &mut self.text_input.text_inputs {
            let Some(entered) = record.entered.as_ref() else {
                continue;
            };
            if focus
                .as_ref()
                .is_some_and(|focus| same_surface_resource(focus, entered))
            {
                continue;
            }
            if entered.is_alive() {
                record.resource.leave(entered);
            }
            record.entered = None;
            record.enabled = false;
            record.state = TextFieldState::default();
            if self.text_input.active.as_ref() == Some(&record.resource.id()) {
                self.text_input.active = None;
                deactivate = true;
            }
        }
        if deactivate {
            self.input_method_deactivate();
        }
        let Some(focus) = focus else {
            return;
        };
        for record in &mut self.text_input.text_inputs {
            if record.entered.is_none() && same_client(&record.resource, &focus) {
                record.resource.enter(&focus);
                record.entered = Some(focus.clone());
            }
        }
    }

    fn text_input_commit(&mut self, id: &ObjectId) {
        let active = self.text_input.active.clone();
        let Some(record) = self.text_input.record_mut(id) else {
            return;
        };
        record.commits = record.commits.wrapping_add(1);
        let pending = std::mem::take(&mut record.pending);
        let mut enabled_now = false;
        if let Some(enable) = pending.enable {
            // Only one text input may be enabled per seat.
            let blocked = enable && active.as_ref().is_some_and(|active| active != id);
            if !blocked {
                record.enabled = enable;
                record.state = TextFieldState::default();
                enabled_now = enable;
            }
        }
        if record.enabled {
            if let Some(surrounding) = pending.surrounding {
                record.state.surrounding = Some(surrounding);
            }
            if let Some(cause) = pending.change_cause {
                record.state.change_cause = cause;
            }
            if let Some((hint, purpose)) = pending.content_type {
                record.state.content_hint = hint;
                record.state.content_purpose = purpose;
            }
            if let Some(rectangle) = pending.cursor_rectangle {
                record.state.cursor_rectangle = Some(rectangle);
            }
        }
        if record.entered.is_none() {
            return;
        }
        let enabled = record.enabled;
        let state = record.state.clone();
        let is_active = active.as_ref() == Some(id);
        if enabled && (enabled_now || !is_active) {
            self.text_input.active = Some(id.clone());
            self.input_method_send_state(true, &state);
        } else if enabled && is_active {
            self.input_method_send_state(false, &state);
        } else if !enabled && is_active {
            self.text_input.active = None;
            self.input_method_deactivate();
        }
    }

    fn remove_text_input(&mut self, id: &ObjectId) {
        self.text_input
            .text_inputs
            .retain(|record| record.resource.id() != *id);
        if self.text_input.active.as_ref() == Some(id) {
            self.text_input.active = None;
            self.input_method_deactivate();
        }
    }

    fn active_text_field_state(&self) -> Option<TextFieldState> {
        let active = self.text_input.active.as_ref()?;
        self.text_input
            .text_inputs
            .iter()
            .find(|record| record.resource.id() == *active)
            .map(|record| record.state.clone())
    }

    fn input_method_send_state(&mut self, activate: bool, state: &TextFieldState) {
        let Some(input_method) = self.text_input.input_method() else {
            return;
        };
        let resource = &input_method.resource;
        if activate {
            resource.activate();
        }
        if let Some((text, cursor, anchor)) = &state.surrounding {
            resource.surrounding_text(text.clone(), *cursor as u32, *anchor as u32);
        }
        resource.text_change_cause(state.change_cause);
        resource.content_type(state.content_hint, state.content_purpose);
        resource.done();
        if let Some((x, y, width, height)) = state.cursor_rectangle {
            for popup in input_method.popups.iter().filter(|popup| popup.is_alive()) {
                popup.text_input_rectangle(x, y, width, height);
            }
        }
    }

    fn input_method_deactivate(&mut self) {
        if let Some(input_method) = self.text_input.input_method() {
            input_method.resource.deactivate();
            input_method.resource.done();
        }
    }

    fn input_method_commit(&mut self) {
        let Some(input_method) = self.text_input.input_method.as_mut() else {
            return;
        };
        let pending = std::mem::take(&mut input_method.pending);
        let Some(active) = self.text_input.active.clone() else {
            return;
        };
        let Some(record) = self.text_input.record_mut(&active) else {
            return;
        };
        let resource = &record.resource;
        if let Some((text, begin, end)) = pending.preedit {
            resource.preedit_string(Some(text), begin, end);
        }
        if let Some((before, after)) = pending.delete_surrounding {
            resource.delete_surrounding_text(before, after);
        }
        if let Some(text) = pending.commit_string {
            resource.commit_string(Some(text));
        }
        resource.done(record.commits);
    }

    fn remove_input_method(&mut self, id: &ObjectId) {
        if self
            .text_input
            .input_method
            .as_ref()
            .is_some_and(|input_method| input_method.resource.id() == *id)
        {
            self.text_input.input_method = None;
        }
    }

    fn input_method_grab_send_modifiers(&self, grab: &KeyboardGrab, serial: u32) {
        let state = self.keyboard_serialized_state();
        grab.resource
            .modifiers(serial, state.depressed, state.latched, state.locked, state.group);
    }

    /// Deliver a key to the input method keyboard grab instead of the
    /// focused client. Presses go to the grab only while a text input is
    /// active; a release follows its press. Returns whether the key was
    /// consumed.
    pub(in crate::compositor) fn route_key_to_input_method(
        &mut self,
        key: u32,
        pressed: bool,
        modifiers_changed: bool,
    ) -> bool {
        if self.text_input.virtual_key_bypass {
            return false;
        }
        let active = self.text_input.active.is_some();
        let Some(grab) = self
            .text_input
            .input_method
            .as_ref()
            .and_then(|input_method| input_method.grab.as_ref())
            .filter(|grab| grab.resource.is_alive())
        else {
            return false;
        };
        let to_grab = if pressed {
            active
        } else {
            grab.pressed.contains(&key)
        };
        if !to_grab {
            if modifiers_changed {
                let serial = self.next_configure_serial();
                if let Some(grab) = self.input_method_grab() {
                    self.input_method_grab_send_modifiers(grab, serial);
                }
            }
            return false;
        }
        let serial = self.next_configure_serial();
        let time = wayland_event_time();
        let Some(grab) = self
            .text_input
            .input_method
            .as_mut()
            .and_then(|input_method| input_method.grab.as_mut())
        else {
            return false;
        };
        if pressed {
            grab.pressed.insert(key);
        } else {
            grab.pressed.remove(&key);
        }
        let state = if pressed {
            wl_keyboard::KeyState::Pressed
        } else {
            wl_keyboard::KeyState::Released
        };
        grab.resource.key(serial, time, key, state);
        if modifiers_changed {
            if let Some(grab) = self.input_method_grab() {
                self.input_method_grab_send_modifiers(grab, serial);
            }
            // The focused client keeps an accurate modifier state so keys
            // forwarded back through the virtual keyboard keep their meaning.
            if let Some(surface) = self.keyboard_surface.clone() {
                let serialized = self.keyboard_serialized_state();
                self.send_keyboard_modifiers(&surface, serial, serialized);
            }
        }
        true
    }

    fn input_method_grab(&self) -> Option<&KeyboardGrab> {
        self.text_input
            .input_method()?
            .grab
            .as_ref()
            .filter(|grab| grab.resource.is_alive())
    }

    fn send_virtual_keyboard_key(&mut self, key: u32, pressed: bool) {
        self.text_input.virtual_key_bypass = true;
        self.send_keyboard_key_after_state_update(key, pressed, false);
        self.text_input.virtual_key_bypass = false;
    }
}

// --- zwp_text_input_manager_v3 / zwp_text_input_v3 -------------------------

impl GlobalDispatch<zwp_text_input_manager_v3::ZwpTextInputManagerV3, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<zwp_text_input_manager_v3::ZwpTextInputManagerV3>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<zwp_text_input_manager_v3::ZwpTextInputManagerV3, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &zwp_text_input_manager_v3::ZwpTextInputManagerV3,
        request: zwp_text_input_manager_v3::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_text_input_manager_v3::Request::GetTextInput { id, seat: _ } = request {
            let resource = data_init.init(id, ());
            let mut record = TextInputRecord {
                resource,
                entered: None,
                enabled: false,
                state: TextFieldState::default(),
                pending: TextFieldPending::default(),
                commits: 0,
            };
            if let Some(focus) = state
                .keyboard_surface
                .clone()
                .filter(|focus| focus.is_alive() && same_client(&record.resource, focus))
            {
                record.resource.enter(&focus);
                record.entered = Some(focus);
            }
            state.text_input.text_inputs.push(record);
        }
    }
}

impl Dispatch<zwp_text_input_v3::ZwpTextInputV3, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &zwp_text_input_v3::ZwpTextInputV3,
        request: zwp_text_input_v3::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let id = resource.id();
        if matches!(request, zwp_text_input_v3::Request::Commit) {
            state.text_input_commit(&id);
            return;
        }
        if matches!(request, zwp_text_input_v3::Request::Destroy) {
            state.remove_text_input(&id);
            return;
        }
        let Some(record) = state.text_input.record_mut(&id) else {
            return;
        };
        let pending = &mut record.pending;
        match request {
            zwp_text_input_v3::Request::Enable => {
                *pending = TextFieldPending {
                    enable: Some(true),
                    ..TextFieldPending::default()
                };
            }
            zwp_text_input_v3::Request::Disable => pending.enable = Some(false),
            zwp_text_input_v3::Request::SetSurroundingText {
                text,
                cursor,
                anchor,
            } => pending.surrounding = Some((text, cursor, anchor)),
            zwp_text_input_v3::Request::SetTextChangeCause { cause } => {
                if let WEnum::Value(cause) = cause {
                    pending.change_cause = Some(cause);
                }
            }
            zwp_text_input_v3::Request::SetContentType { hint, purpose } => {
                let hint = match hint {
                    WEnum::Value(hint) => hint,
                    WEnum::Unknown(bits) => zwp_text_input_v3::ContentHint::from_bits_truncate(bits),
                };
                let purpose = match purpose {
                    WEnum::Value(purpose) => purpose,
                    WEnum::Unknown(_) => zwp_text_input_v3::ContentPurpose::Normal,
                };
                pending.content_type = Some((hint, purpose));
            }
            zwp_text_input_v3::Request::SetCursorRectangle {
                x,
                y,
                width,
                height,
            } => pending.cursor_rectangle = Some((x, y, width, height)),
            // Version 2 actions and input panel visibility have no input
            // method v2 counterpart.
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &zwp_text_input_v3::ZwpTextInputV3,
        _data: &(),
    ) {
        state.remove_text_input(&resource.id());
    }
}

// --- zwp_input_method_manager_v2 / zwp_input_method_v2 ---------------------

impl GlobalDispatch<zwp_input_method_manager_v2::ZwpInputMethodManagerV2, ()>
    for CompositorState
{
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<zwp_input_method_manager_v2::ZwpInputMethodManagerV2>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<zwp_input_method_manager_v2::ZwpInputMethodManagerV2, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
        request: zwp_input_method_manager_v2::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let zwp_input_method_manager_v2::Request::GetInputMethod { seat: _, input_method } =
            request
        else {
            return;
        };
        let resource = data_init.init(input_method, ());
        if state.text_input.input_method().is_some() {
            resource.unavailable();
            return;
        }
        state.text_input.input_method = Some(InputMethodRecord {
            resource,
            pending: InputMethodPending::default(),
            grab: None,
            popups: Vec::new(),
        });
        if let Some(field) = state.active_text_field_state() {
            state.input_method_send_state(true, &field);
        }
    }
}

impl Dispatch<zwp_input_method_v2::ZwpInputMethodV2, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &zwp_input_method_v2::ZwpInputMethodV2,
        request: zwp_input_method_v2::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let primary = state.text_input.is_primary_input_method(resource);
        match request {
            zwp_input_method_v2::Request::GetInputPopupSurface { id, surface: _ } => {
                let popup = data_init.init(id, ());
                if !primary {
                    return;
                }
                if let Some((x, y, width, height)) = state
                    .active_text_field_state()
                    .and_then(|field| field.cursor_rectangle)
                {
                    popup.text_input_rectangle(x, y, width, height);
                }
                if let Some(input_method) = state.text_input.input_method.as_mut() {
                    input_method.popups.retain(Resource::is_alive);
                    input_method.popups.push(popup);
                }
            }
            zwp_input_method_v2::Request::GrabKeyboard { keyboard } => {
                let grab = data_init.init(keyboard, ());
                if !primary {
                    return;
                }
                if state.ensure_keyboard_state() {
                    if let Some((file, size)) = state.keyboard_state.keymap_file() {
                        grab.keymap(wl_keyboard::KeymapFormat::XkbV1, file.as_fd(), size);
                    }
                    if let Some((rate, delay)) = state.keyboard_state.repeat_info() {
                        grab.repeat_info(rate, delay);
                    }
                }
                let serial = state.next_configure_serial();
                let grab = KeyboardGrab {
                    resource: grab,
                    pressed: HashSet::new(),
                };
                state.input_method_grab_send_modifiers(&grab, serial);
                if let Some(input_method) = state.text_input.input_method.as_mut() {
                    input_method.grab = Some(grab);
                }
            }
            zwp_input_method_v2::Request::Destroy => {
                state.remove_input_method(&resource.id());
            }
            request => {
                if !primary {
                    return;
                }
                let Some(input_method) = state.text_input.input_method.as_mut() else {
                    return;
                };
                match request {
                    zwp_input_method_v2::Request::CommitString { text } => {
                        input_method.pending.commit_string = Some(text);
                    }
                    zwp_input_method_v2::Request::SetPreeditString {
                        text,
                        cursor_begin,
                        cursor_end,
                    } => input_method.pending.preedit = Some((text, cursor_begin, cursor_end)),
                    zwp_input_method_v2::Request::DeleteSurroundingText {
                        before_length,
                        after_length,
                    } => {
                        input_method.pending.delete_surrounding = Some((before_length, after_length));
                    }
                    zwp_input_method_v2::Request::Commit { serial: _ } => {
                        state.input_method_commit();
                    }
                    _ => {}
                }
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &zwp_input_method_v2::ZwpInputMethodV2,
        _data: &(),
    ) {
        state.remove_input_method(&resource.id());
    }
}

impl Dispatch<zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2,
        _request: zwp_input_popup_surface_v2::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        // Destroy is the only request.
        if let Some(input_method) = state.text_input.input_method.as_mut() {
            input_method
                .popups
                .retain(|popup| popup.id() != resource.id());
        }
    }
}

impl Dispatch<zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2, ()>
    for CompositorState
{
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2,
        _request: zwp_input_method_keyboard_grab_v2::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        // Release is the only request.
        state.release_input_method_grab(&resource.id());
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2,
        _data: &(),
    ) {
        state.release_input_method_grab(&resource.id());
    }
}

impl CompositorState {
    fn release_input_method_grab(&mut self, id: &ObjectId) {
        if let Some(input_method) = self.text_input.input_method.as_mut()
            && input_method
                .grab
                .as_ref()
                .is_some_and(|grab| grab.resource.id() == *id)
        {
            input_method.grab = None;
        }
    }
}

// --- zwp_virtual_keyboard_manager_v1 / zwp_virtual_keyboard_v1 -------------

impl GlobalDispatch<zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, ()>
    for CompositorState
{
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, ()>
    for CompositorState
{
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
        request: zwp_virtual_keyboard_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_virtual_keyboard_manager_v1::Request::CreateVirtualKeyboard { seat: _, id } =
            request
        {
            data_init.init(id, VirtualKeyboardData::default());
        }
    }
}

impl Dispatch<zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1, VirtualKeyboardData>
    for CompositorState
{
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
        request: zwp_virtual_keyboard_v1::Request,
        data: &VirtualKeyboardData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            // The keymap is not applied: keys are delivered with the seat
            // keymap, which is what an input method forwarding grabbed keys
            // sends back.
            zwp_virtual_keyboard_v1::Request::Keymap { .. } => {
                data.keymap_set.store(true, Ordering::Relaxed);
            }
            zwp_virtual_keyboard_v1::Request::Key { key, state: key_state, .. } => {
                if !data.keymap_set.load(Ordering::Relaxed) {
                    resource.post_error(
                        zwp_virtual_keyboard_v1::Error::NoKeymap,
                        "key sent before keymap",
                    );
                    return;
                }
                state.send_virtual_keyboard_key(key, key_state != 0);
            }
            zwp_virtual_keyboard_v1::Request::Modifiers { .. } => {
                // Modifiers follow the physical keyboard state.
                if !data.keymap_set.load(Ordering::Relaxed) {
                    resource.post_error(
                        zwp_virtual_keyboard_v1::Error::NoKeymap,
                        "modifiers sent before keymap",
                    );
                }
            }
            _ => {}
        }
    }
}
