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
//! Input popup surfaces (the candidate window) get the `input_popup` role and
//! are drawn below the active text input's cursor rectangle, above every
//! window and shell layer but below the session lock, while a text input is
//! active. They take no pointer input.

use std::collections::HashSet;
use std::os::fd::AsFd;
use std::{fs::File, io, os::unix::fs::FileExt, sync::Mutex};
use xkbcommon::xkb;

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

fn valid_surrounding_text(text: &str, cursor: i32, anchor: i32) -> bool {
    text.len() <= 4000
        && [cursor, anchor]
            .into_iter()
            .all(|offset| usize::try_from(offset).is_ok_and(|offset| text.is_char_boundary(offset)))
}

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
    popups: Vec<InputPopupRecord>,
}

#[derive(Debug)]
struct InputPopupRecord {
    resource: zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2,
    surface_id: u32,
}

/// Where an input popup goes: its root position and the text cursor
/// rectangle relative to the popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) struct InputPopupPlacement {
    pub(in crate::compositor) x: i32,
    pub(in crate::compositor) y: i32,
    pub(in crate::compositor) cursor: CursorRectangle,
}

/// Below the cursor, flipped above it when it would leave the output, and
/// shifted horizontally to stay inside.
pub(in crate::compositor) fn place_input_popup(
    cursor: CursorRectangle,
    popup_size: Option<(i32, i32)>,
    output: Option<(i32, i32, i32, i32)>,
) -> InputPopupPlacement {
    let (cursor_x, cursor_y, cursor_width, cursor_height) = cursor;
    let mut x = cursor_x;
    let mut y = cursor_y.saturating_add(cursor_height);
    if let (Some((width, height)), Some((out_x, out_y, out_width, out_height))) =
        (popup_size, output)
    {
        let out_right = out_x.saturating_add(out_width);
        let out_bottom = out_y.saturating_add(out_height);
        if y.saturating_add(height) > out_bottom && cursor_y.saturating_sub(height) >= out_y {
            y = cursor_y.saturating_sub(height);
        }
        x = x.min(out_right.saturating_sub(width)).max(out_x);
    }
    InputPopupPlacement {
        x,
        y,
        cursor: (
            cursor_x.saturating_sub(x),
            cursor_y.saturating_sub(y),
            cursor_width,
            cursor_height,
        ),
    }
}

#[derive(Debug, Default)]
pub(super) struct TextInputRuntime {
    text_inputs: Vec<TextInputRecord>,
    /// The enabled text input on the keyboard-focused surface.
    active: Option<ObjectId>,
    input_method: Option<InputMethodRecord>,
    virtual_keyboard: Option<ActiveVirtualKeyboard>,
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

const MAX_VIRTUAL_KEYMAP_BYTES: u32 = 1024 * 1024;

#[derive(Debug)]
struct VirtualKeymap {
    text: Arc<str>,
    min_key: u32,
    max_key: u32,
    modifier_mask: u32,
    groups: u32,
}

impl VirtualKeymap {
    fn read(format: u32, fd: std::os::fd::OwnedFd, size: u32) -> io::Result<Self> {
        let file = File::from(fd);
        let metadata = file.metadata()?;
        if format != 1
            || !(2..=MAX_VIRTUAL_KEYMAP_BYTES).contains(&size)
            || !metadata.is_file()
            || metadata.len() < u64::from(size)
        {
            return Err(io::Error::other(
                "invalid virtual keyboard keymap descriptor",
            ));
        }
        let mut bytes = vec![0; size as usize];
        file.read_exact_at(&mut bytes, 0)?;
        let text = std::ffi::CStr::from_bytes_with_nul(&bytes)
            .map_err(io::Error::other)?
            .to_str()
            .map_err(io::Error::other)?;
        // A wire keymap must be self-contained, not resolve user-controlled
        // includes or inherit XKB environment settings in the compositor.
        let context =
            xkb::Context::new(xkb::CONTEXT_NO_DEFAULT_INCLUDES | xkb::CONTEXT_NO_ENVIRONMENT_NAMES);
        let keymap = xkb::Keymap::new_from_string(
            &context,
            text.to_owned(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .ok_or_else(|| io::Error::other("invalid XKB keymap"))?;
        let groups = keymap.num_layouts();
        if groups == 0 {
            return Err(io::Error::other("virtual keymap has no layouts"));
        }
        let modifier_mask = if keymap.num_mods() >= 32 {
            u32::MAX
        } else {
            (1u32 << keymap.num_mods()) - 1
        };
        let min_key = keymap.min_keycode().raw().saturating_sub(8);
        let max_key = keymap.max_keycode().raw().saturating_sub(8);
        if max_key > 65535 || max_key < min_key {
            return Err(io::Error::other("virtual keymap keycode range unsupported"));
        }
        let serialized = keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
        if serialized.len() >= MAX_VIRTUAL_KEYMAP_BYTES as usize {
            return Err(io::Error::other("serialized virtual keymap is too large"));
        }
        Ok(Self {
            text: Arc::from(serialized),
            min_key,
            max_key,
            modifier_mask,
            groups,
        })
    }

    fn valid_modifiers(&self, mods: KeyboardSerializedState) -> bool {
        (mods.depressed | mods.latched | mods.locked) & !self.modifier_mask == 0
            && mods.group < self.groups
    }
}

#[derive(Debug, Default)]
struct VirtualKeyboardState {
    keymap: Option<VirtualKeymap>,
    modifiers: KeyboardSerializedState,
}

#[derive(Debug, Default)]
pub(super) struct VirtualKeyboardData {
    state: Mutex<VirtualKeyboardState>,
}

#[derive(Debug)]
struct ActiveVirtualKeyboard {
    owner: ObjectId,
    surface: wl_surface::WlSurface,
    keymap: Arc<str>,
    pressed: HashSet<u32>,
    modifiers: KeyboardSerializedState,
}

pub(super) fn register_text_input_globals(display: &DisplayHandle) {
    display.create_global::<CompositorState, zwp_text_input_manager_v3::ZwpTextInputManagerV3, _>(
        protocols::versions::ZWP_TEXT_INPUT_MANAGER_V3,
        (),
    );
    display
        .create_global::<CompositorState, zwp_input_method_manager_v2::ZwpInputMethodManagerV2, _>(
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
        let focus = self
            .keyboard_surface
            .clone()
            .filter(Resource::is_alive)
            .filter(|_| !self.session_lock.hides_content());
        self.text_input
            .text_inputs
            .retain(|record| record.resource.is_alive());
        let mut deactivate = self.text_input.active.as_ref().is_some_and(|active| {
            !self
                .text_input
                .text_inputs
                .iter()
                .any(|record| record.resource.id() == *active)
        });
        if deactivate {
            self.text_input.active = None;
        }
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
            // A pending request belongs to the surface that received enter.
            record.pending = TextFieldPending::default();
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
        let locked = self.session_lock.hides_content();
        let Some(record) = self.text_input.record_mut(id) else {
            return;
        };
        record.commits = record.commits.wrapping_add(1);
        if locked || record.entered.is_none() {
            record.pending = TextFieldPending::default();
            return;
        }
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
            // This field is reset on every commit, unlike surrounding text.
            record.state.change_cause = pending
                .change_cause
                .unwrap_or(zwp_text_input_v3::ChangeCause::InputMethod);
            if let Some((hint, purpose)) = pending.content_type {
                record.state.content_hint = hint;
                record.state.content_purpose = purpose;
            }
            if let Some(rectangle) = pending.cursor_rectangle {
                record.state.cursor_rectangle = Some(rectangle);
            }
        }
        let enabled = record.enabled;
        let is_active = active.as_ref() == Some(id);
        if enabled && (enabled_now || !is_active) {
            self.text_input.active = Some(id.clone());
            self.input_method_send_state(true);
        } else if enabled && is_active {
            self.input_method_send_state(false);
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

    fn input_method_send_state(&mut self, activate: bool) {
        if self.session_lock.hides_content() {
            return;
        }
        let Some(active) = self.text_input.active.as_ref() else {
            return;
        };
        let Some(record) = self
            .text_input
            .text_inputs
            .iter()
            .find(|record| record.resource.id() == *active && record.resource.is_alive())
        else {
            return;
        };
        let Some(input_method) = self
            .text_input
            .input_method
            .as_mut()
            .filter(|method| method.resource.is_alive())
        else {
            return;
        };
        let state = &record.state;
        let resource = &input_method.resource;
        if activate {
            // Activation resets double-buffered requests from the old context,
            // including requests accumulated while the method was inactive.
            input_method.pending = InputMethodPending::default();
            resource.activate();
        }
        if let Some((text, cursor, anchor)) = &state.surrounding {
            resource.surrounding_text(text.clone(), *cursor as u32, *anchor as u32);
        }
        resource.text_change_cause(state.change_cause);
        resource.content_type(state.content_hint, state.content_purpose);
        resource.done();
        self.refresh_input_popups();
    }

    fn input_method_deactivate(&mut self) {
        if let Some(input_method) = self.text_input.input_method.as_mut()
            && input_method.resource.is_alive()
        {
            input_method.pending = InputMethodPending::default();
            input_method.resource.deactivate();
            input_method.resource.done();
        }
        self.refresh_input_popups();
    }

    /// Whether an input popup surface is shown right now.
    pub(in crate::compositor) fn input_popup_visible(&self, surface_id: u32) -> bool {
        self.text_input.active.is_some()
            && self.text_input.input_method().is_some_and(|input_method| {
                input_method
                    .popups
                    .iter()
                    .any(|popup| popup.surface_id == surface_id && popup.resource.is_alive())
            })
    }

    /// Input popup surfaces shown right now.
    pub(in crate::compositor) fn visible_input_popup_surface_ids(&self) -> Vec<u32> {
        if self.text_input.active.is_none() {
            return Vec::new();
        }
        self.text_input
            .input_method()
            .map(|input_method| {
                input_method
                    .popups
                    .iter()
                    .filter(|popup| popup.resource.is_alive())
                    .map(|popup| popup.surface_id)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Global cursor rectangle of the active text input.
    fn active_text_cursor_global(&self) -> Option<CursorRectangle> {
        let active = self.text_input.active.as_ref()?;
        let record = self
            .text_input
            .text_inputs
            .iter()
            .find(|record| record.resource.id() == *active)?;
        let surface_id = compositor_surface_id(record.entered.as_ref()?);
        let index = self
            .active_scene_surfaces()
            .iter()
            .position(|surface| surface.surface_id == surface_id)?;
        let (origin_x, origin_y) = *self.active_scene_surface_origins().get(index)?;
        let (x, y, width, height) = record.state.cursor_rectangle.unwrap_or((0, 0, 0, 0));
        Some((
            origin_x.saturating_add(x),
            origin_y.saturating_add(y),
            width,
            height,
        ))
    }

    fn logical_output_rect_containing(&self, x: i32, y: i32) -> Option<(i32, i32, i32, i32)> {
        let rects = self.logical_outputs.values().map(|output| {
            let (width, height) = output.logical_size();
            (output.position.0, output.position.1, width, height)
        });
        let mut fallback = None;
        for rect @ (out_x, out_y, width, height) in rects {
            if x >= out_x && y >= out_y && x < out_x + width && y < out_y + height {
                return Some(rect);
            }
            fallback.get_or_insert(rect);
        }
        fallback
    }

    /// Show, move or hide every input popup to match the active text input.
    pub(in crate::compositor) fn refresh_input_popups(&mut self) {
        let surface_ids: Vec<(u32, zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2)> = self
            .text_input
            .input_method
            .as_mut()
            .map(|input_method| {
                input_method
                    .popups
                    .retain(|popup| popup.resource.is_alive());
                input_method
                    .popups
                    .iter()
                    .map(|popup| (popup.surface_id, popup.resource.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let cursor = self.active_text_cursor_global();
        for (surface_id, resource) in surface_ids {
            match cursor.filter(|_| self.input_popup_visible(surface_id)) {
                Some(cursor) => self.show_input_popup(surface_id, &resource, cursor),
                None => {
                    self.hide_renderable_surface_subtree(surface_id);
                }
            }
        }
    }

    fn show_input_popup(
        &mut self,
        surface_id: u32,
        resource: &zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2,
        cursor: CursorRectangle,
    ) {
        let popup_size = self.renderable_surface_index(surface_id).map(|index| {
            let surface = &self.renderable_surfaces[index];
            (surface.width as i32, surface.height as i32)
        });
        let output = self.logical_output_rect_containing(cursor.0, cursor.1);
        let placement = place_input_popup(cursor, popup_size, output);
        self.set_surface_placement_with_cause(
            surface_id,
            SurfacePlacement::absolute_root_at(placement.x, placement.y),
            RenderGenerationCause::SurfacePlacement,
        );
        let (x, y, width, height) = placement.cursor;
        resource.text_input_rectangle(x, y, width, height);
        if popup_size.is_none() {
            self.adopt_current_surface_content_for_role(surface_id);
        }
    }

    /// After a popup buffer is published its size is known: place it again
    /// so it stays on the output.
    pub(in crate::compositor) fn input_popup_committed(&mut self, surface_id: u32) {
        let Some(resource) = self.text_input.input_method().and_then(|input_method| {
            input_method
                .popups
                .iter()
                .find(|popup| popup.surface_id == surface_id)
                .map(|popup| popup.resource.clone())
        }) else {
            return;
        };
        if let Some(cursor) = self
            .active_text_cursor_global()
            .filter(|_| self.input_popup_visible(surface_id))
        {
            self.show_input_popup(surface_id, &resource, cursor);
        }
    }

    fn retire_input_popup(&mut self, surface_id: u32) {
        self.hide_renderable_surface_subtree(surface_id);
        self.deactivate_role_instance(surface_id);
    }

    fn input_method_commit(&mut self) {
        let Some(input_method) = self.text_input.input_method.as_mut() else {
            return;
        };
        let pending = std::mem::take(&mut input_method.pending);
        if self.session_lock.hides_content() {
            return;
        }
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
            && let Some(input_method) = self.text_input.input_method.take()
        {
            for popup in input_method.popups {
                self.retire_input_popup(popup.surface_id);
            }
        }
    }

    fn input_method_grab_send_modifiers(&self, grab: &KeyboardGrab, serial: u32) {
        let state = self.keyboard_serialized_state();
        grab.resource.modifiers(
            serial,
            state.depressed,
            state.latched,
            state.locked,
            state.group,
        );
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
        if self.session_lock.hides_content() {
            if let Some(grab) = self
                .text_input
                .input_method
                .as_mut()
                .and_then(|im| im.grab.as_mut())
            {
                grab.pressed.clear();
            }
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

    fn virtual_keyboard_target(&mut self) -> Option<wl_surface::WlSurface> {
        if self.session_lock.hides_content() || self.workspace_overview_owns_input() {
            return None;
        }
        let surface = self.focused_surface.clone().filter(Resource::is_alive)?;
        self.ensure_keyboard_focus(&surface);
        self.keyboard_surface
            .clone()
            .filter(|focused| same_surface_resource(focused, &surface))
    }

    fn activate_virtual_keyboard(
        &mut self,
        owner: &ObjectId,
        map: &VirtualKeymap,
        modifiers: KeyboardSerializedState,
    ) -> bool {
        // A physical key already delivered to the application must keep its
        // original mapping until released. Forwarded IM-grab keys are exempt:
        // they have not yet been delivered to the application.
        let grab = self.input_method_grab();
        if self.pressed_keys.iter().any(|key| {
            !grab.is_some_and(|grab| {
                grab.pressed.contains(key) && owner.same_client_as(&grab.resource.id())
            })
        }) {
            return false;
        }
        let Some(surface) = self.virtual_keyboard_target() else {
            return false;
        };
        let same = self
            .text_input
            .virtual_keyboard
            .as_ref()
            .is_some_and(|active| {
                active.owner == *owner
                    && same_surface_resource(&active.surface, &surface)
                    && Arc::ptr_eq(&active.keymap, &map.text)
            });
        if !same {
            self.restore_physical_keyboard();
            let Ok((file, size)) = super::keyboard::virtual_keymap_file(&map.text) else {
                return false;
            };
            for keyboard in self.keyboard_resources.iter().filter(|keyboard| {
                keyboard.is_alive() && resource_belongs_to_surface_client(*keyboard, &surface)
            }) {
                keyboard.keymap(wl_keyboard::KeymapFormat::XkbV1, file.as_fd(), size);
            }
            self.text_input.virtual_keyboard = Some(ActiveVirtualKeyboard {
                owner: owner.clone(),
                surface: surface.clone(),
                keymap: map.text.clone(),
                pressed: HashSet::new(),
                modifiers,
            });
            let serial = self.next_configure_serial();
            self.send_keyboard_modifiers(&surface, serial, modifiers);
        } else if let Some(active) = self.text_input.virtual_keyboard.as_mut()
            && active.modifiers != modifiers
        {
            active.modifiers = modifiers;
            let serial = self.next_configure_serial();
            self.send_keyboard_modifiers(&surface, serial, modifiers);
        }
        true
    }

    fn send_virtual_keyboard_key(
        &mut self,
        owner: &ObjectId,
        map: &VirtualKeymap,
        modifiers: KeyboardSerializedState,
        time: u32,
        key: u32,
        pressed: bool,
    ) {
        // Late releases from a superseded virtual keyboard must never land in
        // another client's focus or release a physical key.
        if !pressed
            && !self
                .text_input
                .virtual_keyboard
                .as_ref()
                .is_some_and(|active| active.owner == *owner && active.pressed.contains(&key))
        {
            return;
        }
        if !self.activate_virtual_keyboard(owner, map, modifiers) {
            return;
        }
        let Some(active) = self.text_input.virtual_keyboard.as_mut() else {
            return;
        };
        let changed = if pressed {
            active.pressed.insert(key)
        } else {
            active.pressed.remove(&key)
        };
        if !changed {
            return;
        }
        let surface = active.surface.clone();
        let serial = self.next_configure_serial();
        let key_state = if pressed {
            wl_keyboard::KeyState::Pressed
        } else {
            wl_keyboard::KeyState::Released
        };
        // Deliver only to the focused application. No shortcut processing,
        // physical pressed-key mutation, input-method loop or activation grant.
        for keyboard in self.keyboard_resources.iter().filter(|keyboard| {
            keyboard.is_alive() && resource_belongs_to_surface_client(*keyboard, &surface)
        }) {
            keyboard.key(serial, time, key, key_state);
        }
    }

    pub(in crate::compositor) fn restore_physical_keyboard_for_new_resource(
        &mut self,
        keyboard: &wl_keyboard::WlKeyboard,
    ) {
        if self
            .text_input
            .virtual_keyboard
            .as_ref()
            .is_some_and(|active| resource_belongs_to_surface_client(keyboard, &active.surface))
        {
            self.restore_physical_keyboard();
        }
    }

    pub(in crate::compositor) fn restore_physical_keyboard(&mut self) {
        let Some(active) = self.text_input.virtual_keyboard.take() else {
            return;
        };
        let serial = self.next_configure_serial();
        let time = wayland_event_time();
        let surface = active.surface;
        for keyboard in self.keyboard_resources.iter().filter(|keyboard| {
            keyboard.is_alive() && resource_belongs_to_surface_client(*keyboard, &surface)
        }) {
            for key in &active.pressed {
                keyboard.key(serial, time, *key, wl_keyboard::KeyState::Released);
            }
            let _ = self.keyboard_state.send_keymap(keyboard);
        }
        self.send_keyboard_modifiers(&surface, serial, self.keyboard_serialized_state());
    }

    fn retire_virtual_keyboard(&mut self, owner: &ObjectId) {
        if self
            .text_input
            .virtual_keyboard
            .as_ref()
            .is_some_and(|active| active.owner == *owner)
        {
            self.restore_physical_keyboard();
        }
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
            if let Some(focus) = state.keyboard_surface.clone().filter(|focus| {
                !state.session_lock.hides_content()
                    && focus.is_alive()
                    && same_client(&record.resource, focus)
            }) {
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
        if state.session_lock.hides_content() {
            return;
        }
        let Some(record) = state.text_input.record_mut(&id) else {
            return;
        };
        // text-input-v3 requires ignoring requests between leave and enter.
        if record.entered.is_none() {
            return;
        }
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
            } => {
                // The wire offsets are signed UTF-8 byte offsets. Do not
                // forward negative, out-of-range or split-codepoint offsets.
                if valid_surrounding_text(&text, cursor, anchor) {
                    pending.surrounding = Some((text, cursor, anchor));
                }
            }
            zwp_text_input_v3::Request::SetTextChangeCause { cause } => {
                if let WEnum::Value(cause) = cause {
                    pending.change_cause = Some(cause);
                }
            }
            zwp_text_input_v3::Request::SetContentType { hint, purpose } => {
                let hint = match hint {
                    WEnum::Value(hint) => hint,
                    WEnum::Unknown(bits) => {
                        zwp_text_input_v3::ContentHint::from_bits_truncate(bits)
                    }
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

impl GlobalDispatch<zwp_input_method_manager_v2::ZwpInputMethodManagerV2, ()> for CompositorState {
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

    fn can_view(client: Client, _global_data: &()) -> bool {
        !crate::compositor::security_context::client_is_sandboxed(&client)
    }
}

impl Dispatch<zwp_input_method_manager_v2::ZwpInputMethodManagerV2, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
        request: zwp_input_method_manager_v2::Request,
        _data: &(),
        handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let zwp_input_method_manager_v2::Request::GetInputMethod {
            seat: _,
            input_method,
        } = request
        else {
            return;
        };
        let resource = data_init.init(input_method, ());
        if !super::security_context::trusted_input_client(client, handle)
            && !(state.astrea_shell_mutation_allowed(client)
                && !super::security_context::client_is_sandboxed(client))
            || state.text_input.input_method().is_some()
        {
            resource.unavailable();
            return;
        }
        state.text_input.input_method = Some(InputMethodRecord {
            resource,
            pending: InputMethodPending::default(),
            grab: None,
            popups: Vec::new(),
        });
        state.input_method_send_state(true);
    }
}

impl Dispatch<zwp_input_method_v2::ZwpInputMethodV2, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &zwp_input_method_v2::ZwpInputMethodV2,
        request: zwp_input_method_v2::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let primary = state.text_input.is_primary_input_method(resource);
        match request {
            zwp_input_method_v2::Request::GetInputPopupSurface { id, surface } => {
                let popup = data_init.init(id, ());
                if !primary {
                    return;
                }
                let surface_id = compositor_surface_id(&surface);
                if state
                    .assign_surface_role(surface_id, SurfaceRole::InputPopup)
                    .is_err()
                {
                    state.post_protocol_error_deferred(
                        client,
                        resource,
                        0u32,
                        "input popup surface already has a role",
                    );
                    return;
                }
                if let Some(input_method) = state.text_input.input_method.as_mut() {
                    input_method
                        .popups
                        .retain(|popup| popup.resource.is_alive());
                    input_method.popups.push(InputPopupRecord {
                        resource: popup,
                        surface_id,
                    });
                }
                state.refresh_input_popups();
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
                        input_method.pending.delete_surrounding =
                            Some((before_length, after_length));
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
        state.remove_input_popup(&resource.id());
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2,
        _data: &(),
    ) {
        state.remove_input_popup(&resource.id());
    }
}

impl CompositorState {
    fn remove_input_popup(&mut self, id: &ObjectId) {
        let Some(input_method) = self.text_input.input_method.as_mut() else {
            return;
        };
        let Some(index) = input_method
            .popups
            .iter()
            .position(|popup| popup.resource.id() == *id)
        else {
            return;
        };
        let popup = input_method.popups.remove(index);
        self.retire_input_popup(popup.surface_id);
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

    fn can_view(client: Client, _global_data: &()) -> bool {
        !crate::compositor::security_context::client_is_sandboxed(&client)
    }
}

impl Dispatch<zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, ()>
    for CompositorState
{
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
        request: zwp_virtual_keyboard_manager_v1::Request,
        _data: &(),
        handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_virtual_keyboard_manager_v1::Request::CreateVirtualKeyboard { seat: _, id } =
            request
        {
            if !super::security_context::trusted_input_client(client, handle)
                && !(state.astrea_shell_mutation_allowed(client)
                    && !super::security_context::client_is_sandboxed(client))
            {
                data_init.init(id, VirtualKeyboardData::default());
                state.post_protocol_error(
                    client,
                    resource,
                    zwp_virtual_keyboard_manager_v1::Error::Unauthorized,
                    "virtual keyboard requires a trusted input executable or authenticated shell",
                );
                return;
            }
            data_init.init(id, VirtualKeyboardData::default());
        }
    }
}

impl Dispatch<zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1, VirtualKeyboardData>
    for CompositorState
{
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
        request: zwp_virtual_keyboard_v1::Request,
        data: &VirtualKeyboardData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let mut record = data.state.lock().unwrap_or_else(|e| e.into_inner());
        match request {
            zwp_virtual_keyboard_v1::Request::Keymap { format, fd, size } => {
                match VirtualKeymap::read(format, fd, size) {
                    Ok(map) => {
                        state.retire_virtual_keyboard(&resource.id());
                        record.keymap = Some(map);
                        record.modifiers = KeyboardSerializedState::default();
                    }
                    Err(error) => {
                        state.retire_virtual_keyboard(&resource.id());
                        record.keymap = None;
                        state.post_protocol_error(
                            client,
                            resource,
                            zwp_virtual_keyboard_v1::Error::NoKeymap,
                            error.to_string(),
                        );
                    }
                }
            }
            zwp_virtual_keyboard_v1::Request::Key {
                time,
                key,
                state: key_state,
            } => {
                let Some(map) = record.keymap.as_ref() else {
                    state.post_protocol_error(
                        client,
                        resource,
                        zwp_virtual_keyboard_v1::Error::NoKeymap,
                        "key sent before keymap",
                    );
                    return;
                };
                if key_state <= 1 && (map.min_key..=map.max_key).contains(&key) {
                    state.send_virtual_keyboard_key(
                        &resource.id(),
                        map,
                        record.modifiers,
                        time,
                        key,
                        key_state == 1,
                    );
                }
            }
            zwp_virtual_keyboard_v1::Request::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            } => {
                let Some(map) = record.keymap.as_ref() else {
                    state.post_protocol_error(
                        client,
                        resource,
                        zwp_virtual_keyboard_v1::Error::NoKeymap,
                        "modifiers sent before keymap",
                    );
                    return;
                };
                let mods = KeyboardSerializedState {
                    depressed: mods_depressed,
                    latched: mods_latched,
                    locked: mods_locked,
                    group,
                };
                if map.valid_modifiers(mods) {
                    state.activate_virtual_keyboard(&resource.id(), map, mods);
                    record.modifiers = mods;
                }
            }
            zwp_virtual_keyboard_v1::Request::Destroy => {
                state.retire_virtual_keyboard(&resource.id())
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _: ClientId,
        resource: &zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
        _: &VirtualKeyboardData,
    ) {
        state.retire_virtual_keyboard(&resource.id());
    }
}
