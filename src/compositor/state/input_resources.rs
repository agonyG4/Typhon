use super::hit_testing::PointerFocusUpdate;
use super::*;
use crate::control_snapshots::{
    KeyboardConfigurationPersistence, KeyboardConfigurationSnapshot, KeyboardConfigurationSource,
    KeyboardLayoutEntrySnapshot, KeyboardLayoutSnapshot,
};
use crate::keyboard_persistence::KeyboardConfigurationValue;

fn project_keyboard_layout_snapshot(
    state: crate::compositor::keyboard::KeyboardLayoutState,
) -> KeyboardLayoutSnapshot {
    let layout_count = u32::try_from(state.layouts.len()).unwrap_or(u32::MAX);
    KeyboardLayoutSnapshot {
        effective_index: state.effective_index,
        locked_index: state.locked_index,
        layout_count,
        layouts: state
            .layouts
            .into_iter()
            .map(|layout| KeyboardLayoutEntrySnapshot {
                index: layout.index,
                name: layout.name,
            })
            .collect(),
    }
}

fn map_keyboard_layout_error(
    error: crate::compositor::keyboard::KeyboardLayoutError,
) -> KeyboardLayoutControlError {
    match error {
        crate::compositor::keyboard::KeyboardLayoutError::Unavailable(reason) => {
            KeyboardLayoutControlError::Unavailable(reason)
        }
        crate::compositor::keyboard::KeyboardLayoutError::InvalidIndex { index, count } => {
            KeyboardLayoutControlError::InvalidIndex { index, count }
        }
        crate::compositor::keyboard::KeyboardLayoutError::IndexTooLarge(_) => {
            KeyboardLayoutControlError::Internal("keyboard layout index is not representable")
        }
        crate::compositor::keyboard::KeyboardLayoutError::FfiFailed => {
            KeyboardLayoutControlError::Internal("keyboard layout update failed")
        }
    }
}

fn map_keyboard_configuration_error(error: String) -> KeyboardConfigurationControlError {
    match error.as_str() {
        "keyboard state unavailable" => {
            KeyboardConfigurationControlError::Unavailable("keyboard state unavailable")
        }
        "keyboard configuration mutation is busy" => KeyboardConfigurationControlError::Busy,
        _ => KeyboardConfigurationControlError::InvalidArgument(error),
    }
}

impl CompositorState {
    pub(crate) fn keyboard_binding_translation(
        &self,
        evdev_key: u32,
    ) -> crate::compositor::keyboard::KeyboardBindingTranslation {
        self.keyboard_state.binding_translation(evdev_key)
    }

    pub(in crate::compositor) fn wayland_pointer_dnd_routing_active(&self) -> bool {
        self.implicit_pointer_grab
            .as_ref()
            .is_some_and(|grab| grab.routing == ImplicitPointerRouting::WaylandDnd)
    }

    pub(in crate::compositor) fn wayland_pointer_dnd_session_active(&self) -> bool {
        self.wayland_pointer_dnd_routing_active()
            && self.active_drag.as_ref().is_some_and(|drag| {
                matches!(
                    &drag.id,
                    crate::xwayland::CanonicalDndSessionId::Wayland(_)
                ) && drag.lifecycle_driver
                    == crate::compositor::clipboard_state::DragLifecycleDriver::WaylandImplicitPointerGrab
                    && drag.phase == crate::compositor::clipboard_state::DragSessionPhase::Dragging
            })
    }

    pub(in crate::compositor) fn ensure_keyboard_state(&mut self) -> bool {
        self.keyboard_state.ensure()
    }

    #[cfg(test)]
    pub(crate) fn fail_keyboard_state_for_test(&mut self) {
        self.keyboard_state.fail_for_test();
    }

    pub(in crate::compositor) const fn keyboard_leds(&self) -> crate::compositor::KeyboardLeds {
        self.keyboard_state.leds()
    }

    pub(in crate::compositor) fn keyboard_serialized_state(&self) -> KeyboardSerializedState {
        self.keyboard_state
            .wayland_serialized_state()
            .unwrap_or_default()
    }

    pub(in crate::compositor) fn send_keyboard_initial_state(
        &mut self,
        keyboard: &wl_keyboard::WlKeyboard,
    ) -> bool {
        self.restore_physical_keyboard_for_new_resource(keyboard);
        self.ensure_keyboard_state() && self.keyboard_state.send_initial_state(keyboard)
    }

    pub(crate) fn keyboard_layout_snapshot(
        &mut self,
    ) -> Result<KeyboardLayoutSnapshot, KeyboardLayoutControlError> {
        if !self.ensure_keyboard_state() {
            return Err(KeyboardLayoutControlError::Unavailable(
                "keyboard state unavailable",
            ));
        }
        self.keyboard_state
            .layout_snapshot()
            .map(project_keyboard_layout_snapshot)
            .map_err(map_keyboard_layout_error)
    }

    pub(crate) fn set_keyboard_layout(
        &mut self,
        index: u32,
    ) -> Result<KeyboardLayoutMutation, KeyboardLayoutControlError> {
        if !self.ensure_keyboard_state() {
            return Err(KeyboardLayoutControlError::Unavailable(
                "keyboard state unavailable",
            ));
        }
        let change = self
            .keyboard_state
            .set_locked_layout(index)
            .map_err(map_keyboard_layout_error)?;
        Ok(KeyboardLayoutMutation {
            snapshot: project_keyboard_layout_snapshot(change.snapshot),
            changed: change.changed,
        })
    }

    pub(crate) fn next_keyboard_layout(
        &mut self,
    ) -> Result<KeyboardLayoutMutation, KeyboardLayoutControlError> {
        if !self.ensure_keyboard_state() {
            return Err(KeyboardLayoutControlError::Unavailable(
                "keyboard state unavailable",
            ));
        }
        let change = self
            .keyboard_state
            .next_layout()
            .map_err(map_keyboard_layout_error)?;
        Ok(KeyboardLayoutMutation {
            snapshot: project_keyboard_layout_snapshot(change.snapshot),
            changed: change.changed,
        })
    }

    pub(crate) fn previous_keyboard_layout(
        &mut self,
    ) -> Result<KeyboardLayoutMutation, KeyboardLayoutControlError> {
        if !self.ensure_keyboard_state() {
            return Err(KeyboardLayoutControlError::Unavailable(
                "keyboard state unavailable",
            ));
        }
        let change = self
            .keyboard_state
            .previous_layout()
            .map_err(map_keyboard_layout_error)?;
        Ok(KeyboardLayoutMutation {
            snapshot: project_keyboard_layout_snapshot(change.snapshot),
            changed: change.changed,
        })
    }

    pub(crate) fn initialize_keyboard_state_with_config(
        &mut self,
        config: crate::compositor::keyboard::KeyboardConfig,
        source: KeyboardConfigurationSource,
        persistence: KeyboardConfigurationPersistence,
        environment_override_active: bool,
    ) -> Result<(), KeyboardConfigurationControlError> {
        if !self.keyboard_state.ensure_with_config(config) {
            return Err(KeyboardConfigurationControlError::Unavailable(
                "keyboard state unavailable",
            ));
        }
        self.keyboard_configuration_source = source;
        self.keyboard_configuration_persistence = persistence;
        self.keyboard_environment_override_active = environment_override_active;
        Ok(())
    }

    pub(crate) fn keyboard_configuration_snapshot(
        &mut self,
    ) -> Result<KeyboardConfigurationSnapshot, KeyboardConfigurationControlError> {
        if !self.ensure_keyboard_state() {
            return Err(KeyboardConfigurationControlError::Unavailable(
                "keyboard state unavailable",
            ));
        }
        let config = self.keyboard_state.configuration().ok_or(
            KeyboardConfigurationControlError::Unavailable("keyboard state unavailable"),
        )?;
        let layout = self
            .keyboard_state
            .layout_snapshot()
            .map(project_keyboard_layout_snapshot)
            .map_err(|error| {
                KeyboardConfigurationControlError::Internal(match error {
                    crate::compositor::keyboard::KeyboardLayoutError::Unavailable(reason) => reason,
                    _ => "keyboard layout snapshot failed",
                })
            })?;
        Ok(KeyboardConfigurationSnapshot {
            generation: self.keyboard_state.configuration_generation().unwrap_or(0),
            source: self.keyboard_configuration_source,
            persistence: self.keyboard_configuration_persistence,
            environment_override_active: self.keyboard_environment_override_active,
            pending: self.keyboard_state.has_pending_configuration(),
            configuration: KeyboardConfigurationValue::from(&config),
            layout,
        })
    }

    pub(crate) fn prepare_keyboard_configuration(
        &mut self,
        config: crate::compositor::keyboard::KeyboardConfig,
    ) -> Result<
        crate::compositor::keyboard::KeyboardConfigurationPreparation,
        KeyboardConfigurationControlError,
    > {
        if !self.ensure_keyboard_state() {
            return Err(KeyboardConfigurationControlError::Unavailable(
                "keyboard state unavailable",
            ));
        }
        let active_matches = self
            .keyboard_state
            .configuration()
            .is_some_and(|active| active == config);
        let already_persisted = self.keyboard_configuration_source
            == KeyboardConfigurationSource::Persisted
            && self.keyboard_configuration_persistence
                == KeyboardConfigurationPersistence::Persisted;
        let preparation = if active_matches && !already_persisted {
            self.keyboard_state.prepare_persistence_only(config)
        } else {
            self.keyboard_state.prepare_configuration(config)
        };
        preparation.map_err(map_keyboard_configuration_error)
    }

    pub(crate) fn mark_keyboard_configuration_persisted(
        &mut self,
    ) -> Result<(), KeyboardConfigurationControlError> {
        self.keyboard_state
            .mark_pending_configuration_persisted()
            .map_err(|_| KeyboardConfigurationControlError::Internal("keyboard state unavailable"))
    }

    pub(crate) fn abort_keyboard_configuration(&mut self) -> bool {
        self.keyboard_state.abort_prepared_configuration()
    }

    pub(crate) fn keyboard_configuration_pending(&self) -> bool {
        self.keyboard_state.has_pending_configuration()
    }

    pub(crate) fn keyboard_configuration_pending_is_persisted(&self) -> bool {
        self.keyboard_state.pending_configuration_is_persisted()
    }

    pub(crate) fn keyboard_reconfiguration_is_quiescent(&self) -> bool {
        self.keyboard_state.keyboard_physical_keys_quiescent() && self.pressed_keys.is_empty()
    }

    pub(crate) fn commit_keyboard_configuration(
        &mut self,
    ) -> Result<KeyboardConfigurationMutation, KeyboardConfigurationControlError> {
        if !self.keyboard_reconfiguration_is_quiescent() {
            return Err(KeyboardConfigurationControlError::Busy);
        }
        let old_config = self.keyboard_state.configuration().ok_or(
            KeyboardConfigurationControlError::Unavailable("keyboard state unavailable"),
        )?;
        let before_state = self.keyboard_serialized_state();
        self.keyboard_state
            .commit_prepared_configuration()
            .map_err(|_| KeyboardConfigurationControlError::Internal("keyboard commit failed"))?;
        let new_config = self.keyboard_state.configuration().ok_or(
            KeyboardConfigurationControlError::Unavailable("keyboard state unavailable"),
        )?;
        self.keyboard_configuration_source = KeyboardConfigurationSource::Persisted;
        self.keyboard_configuration_persistence = KeyboardConfigurationPersistence::Persisted;
        let snapshot = self.keyboard_configuration_snapshot()?;
        Ok(KeyboardConfigurationMutation {
            snapshot,
            keymap_changed: old_config.has_rmlvo_difference(&new_config),
            repeat_changed: old_config.repeat_rate != new_config.repeat_rate
                || old_config.repeat_delay != new_config.repeat_delay,
            modifiers_changed: before_state != self.keyboard_serialized_state(),
        })
    }

    pub(crate) fn publish_keyboard_keymap(&mut self) {
        self.restore_physical_keyboard();
        if !self.ensure_keyboard_state() {
            return;
        }
        self.keyboard_resources.retain(Resource::is_alive);
        for keyboard in &self.keyboard_resources {
            let _ = self.keyboard_state.send_keymap(keyboard);
        }
    }

    pub(crate) fn publish_keyboard_repeat_info(&mut self) {
        if !self.ensure_keyboard_state() {
            return;
        }
        self.keyboard_resources.retain(Resource::is_alive);
        for keyboard in &self.keyboard_resources {
            self.keyboard_state.send_repeat_info(keyboard);
        }
    }

    pub(in crate::compositor) fn clear_pointer_button_state_for_removed_surfaces(
        &mut self,
        removed_surface_ids: &[u32],
        reason: &'static str,
    ) {
        self.cancel_implicit_pointer_grab_for_surface_ids(removed_surface_ids, reason);
        self.held_pointer_buttons.retain(|press| {
            !removed_surface_ids.contains(&compositor_surface_id(&press.surface))
                && !removed_surface_ids.contains(&press.root_surface_id)
        });
        if self.last_pointer_press.as_ref().is_some_and(|press| {
            removed_surface_ids.contains(&compositor_surface_id(&press.surface))
                || removed_surface_ids.contains(&press.root_surface_id)
        }) {
            self.last_pointer_press = None;
        }
    }

    pub(in crate::compositor) fn register_keyboard(&mut self, keyboard: wl_keyboard::WlKeyboard) {
        if self
            .keyboard_resources
            .iter()
            .any(|resource| same_wayland_resource(resource, &keyboard))
        {
            return;
        }
        self.keyboard_resources.push(keyboard);
        if let Some(surface) = self.keyboard_surface.clone() {
            self.ensure_keyboard_focus(&surface);
        }
    }

    pub(in crate::compositor) fn register_pointer(&mut self, pointer: wl_pointer::WlPointer) {
        if self
            .pointer_resources
            .iter()
            .any(|resource| same_wayland_resource(resource, &pointer))
        {
            return;
        }
        self.pointer_resources.push(pointer.clone());
        self.synchronize_pointer_resource_focus(&pointer);
    }

    pub(in crate::compositor) fn unregister_keyboard(
        &mut self,
        keyboard: &wl_keyboard::WlKeyboard,
    ) {
        self.keyboard_resources
            .retain(|resource| !same_wayland_resource(resource, keyboard));
    }

    pub(in crate::compositor) fn unregister_pointer(&mut self, pointer: &wl_pointer::WlPointer) {
        let owned_active_cursor = self
            .focused_client_cursor
            .as_ref()
            .is_some_and(|choice| same_wayland_resource(choice.pointer(), pointer));
        let preserve_client_cursor_claim = owned_active_cursor;
        if owned_active_cursor {
            // Retire the destroyed resource without revealing the theme.
            self.focused_client_cursor = Some(ClientCursorChoice::Hidden {
                pointer: pointer.clone(),
            });
            self.advance_render_generation(RenderGenerationCause::CursorState);
        }
        self.pointer_resources
            .retain(|resource| !same_wayland_resource(resource, pointer));
        self.pointer_entered_surfaces
            .retain(|(resource, _)| !same_wayland_resource(resource, pointer));
        self.pointer_enter_serials
            .retain(|entry| !same_wayland_resource(&entry.pointer, pointer));
        let before = self.relative_pointer_resources.len();
        self.relative_pointer_resources
            .retain(|resource| !same_wayland_resource(&resource.source_pointer, pointer));
        if self.relative_pointer_resources.len() != before {
            self.advance_relative_pointer_resources_generation();
        }
        self.deactivate_pointer_constraints_for_pointer(pointer, false);
        if owned_active_cursor {
            pointer_debug_log_lazy(|| {
                format!(
                    "cursor cleanup pointer={} reason=owning-pointer-destroyed",
                    pointer.id().protocol_id()
                )
            });
        }
        if preserve_client_cursor_claim {
            self.sync_cursor_visibility_request();
        }
    }

    pub(in crate::compositor) fn set_pointer_cursor(
        &mut self,
        pointer: &wl_pointer::WlPointer,
        serial: u32,
        surface: Option<wl_surface::WlSurface>,
        hotspot_x: i32,
        hotspot_y: i32,
    ) {
        let Some(pointer_surface) = self.pointer_surface.as_ref() else {
            return;
        };
        let focused_client = resource_belongs_to_surface_client(pointer, pointer_surface);
        let exact_serial = self.pointer_has_current_enter_serial(pointer, serial, pointer_surface);
        let valid = focused_client && exact_serial;
        pointer_debug_log_lazy(|| {
            format!(
                "cursor request pointer={} client={} serial={} valid={} exact_serial={} focused_client={} null={}",
                pointer.id().protocol_id(),
                wayland_resource_client_label(pointer),
                serial,
                valid,
                exact_serial,
                focused_client,
                surface.is_none()
            )
        });
        if !valid {
            pointer_debug_log("cursor request ignored reason=invalid-focus-or-enter-serial");
            return;
        }
        let Some(surface) = surface else {
            let choice = ClientCursorChoice::Hidden {
                pointer: pointer.clone(),
            };
            let changed = self
                .focused_client_cursor
                .as_ref()
                .is_none_or(|current| !current.is_same_as(&choice));
            self.focused_client_cursor = Some(choice);


            if changed {
                self.advance_render_generation(RenderGenerationCause::CursorState);
            }
            self.sync_cursor_visibility_request();
            return;
        };
        let surface_id = compositor_surface_id(&surface);
        let role_before_assignment = self.surface_role(surface_id);
        if let Err(error) = self.assign_surface_role(surface_id, SurfaceRole::Cursor) {
            pointer_debug_log_lazy(|| {
                format!(
                    "cursor request rejected pointer={} surface={} reason={}",
                    pointer.id().protocol_id(),
                    surface_id,
                    error.message()
                )
            });
            return;
        }
        debug_assert!(matches!(
            role_before_assignment,
            SurfaceRole::Unassigned | SurfaceRole::Cursor
        ));
        self.cursor_surface_ids.insert(surface_id);
        let choice = ClientCursorChoice::Surface(ActiveClientCursor {
            pointer: pointer.clone(),
            surface_id,
            hotspot_x,
            hotspot_y,
        });
        let changed = self
            .focused_client_cursor
            .as_ref()
            .is_none_or(|current| !current.is_same_as(&choice));
        self.focused_client_cursor = Some(choice);


        let adopted_current_content = self.adopt_current_cursor_surface_content(surface_id);
        pointer_debug_log_lazy(|| {
            format!(
                "cursor request client_surface pointer={} surface={} hotspot=({}, {})",
                pointer.id().protocol_id(),
                surface_id,
                hotspot_x,
                hotspot_y
            )
        });
        if changed && !adopted_current_content {
            self.advance_render_generation(RenderGenerationCause::CursorState);
        }
        self.sync_cursor_visibility_request();
    }

    pub(in crate::compositor) fn set_pointer_shape(
        &mut self,
        pointer: &wl_pointer::WlPointer,
        serial: u32,
        shape: u32,
    ) {
        let Some(pointer_surface) = self.pointer_surface.as_ref() else {
            return;
        };
        let focused_client = resource_belongs_to_surface_client(pointer, pointer_surface);
        let exact_serial = self.pointer_has_current_enter_serial(pointer, serial, pointer_surface);
        if !focused_client || !exact_serial {
            pointer_debug_log("shape request ignored reason=invalid-focus-or-enter-serial");
            return;
        }
        let choice = ClientCursorChoice::Shape {
            pointer: pointer.clone(),
            shape,
        };
        let changed = self
            .focused_client_cursor
            .as_ref()
            .is_none_or(|current| !current.is_same_as(&choice));
        self.focused_client_cursor = Some(choice);


        pointer_debug_log_lazy(|| {
            format!(
                "cursor request client_shape pointer={} shape={} serial={}",
                pointer.id().protocol_id(),
                shape,
                serial
            )
        });
        if changed {
            self.advance_render_generation(RenderGenerationCause::CursorState);
        }
        self.sync_cursor_visibility_request();
    }

    pub(in crate::compositor) fn set_cursor_magnifier_active(&mut self, active: bool) {
        if self.cursor_magnifier_active == active {
            return;
        }
        self.cursor_magnifier_active = active;
        self.advance_render_generation(RenderGenerationCause::CursorState);
    }

    pub(in crate::compositor) fn cursor_magnifier_active(&self) -> bool {
        self.cursor_magnifier_active && !self.client_cursor_suppresses_shake()
    }

    /// Whether the client under the pointer owns the cursor in a way the shake
    /// magnifier must not replace with the theme arrow: it hid the cursor, or
    /// it draws its own image over a fullscreen window (a game).
    pub(in crate::compositor) fn client_cursor_suppresses_shake(&self) -> bool {
        if self.client_cursor_explicitly_hidden()
            || self.active_locked_pointer_binding().is_some()
            || self.active_confined_pointer_binding().is_some()
        {
            return true;
        }
        // Fullscreen presentation may draw a cursor directly into its scene.
        // Disable only the magnifier, not normal client cursor presentation.
        self.pointer_surface.as_ref().is_some_and(|surface| {
            let root = self.presentation_owner_root_for_surface(compositor_surface_id(surface));
            self.window_id_for_surface(root)
                .and_then(|id| self.window(id))
                .is_some_and(|window| window.state.mode() == ToplevelMode::Fullscreen)
        })
    }

    pub(in crate::compositor) fn is_cursor_surface(&self, surface_id: u32) -> bool {
        self.cursor_surface_ids.contains(&surface_id)
    }

    pub(in crate::compositor) fn client_cursor_render_state(
        &self,
    ) -> Option<ClientCursorRenderState<'_>> {
        match self.cursor_presentation() {
            CursorPresentation::ClientSurface(surface) => Some(surface),
            _ => None,
        }
    }

    fn selected_cursor_surface(&self) -> Option<ClientCursorRenderState<'_>> {
        let active = self.focused_client_cursor.as_ref()?.surface()?;
        if self.client_cursor_explicitly_hidden() {
            return None;
        }
        let surface = self.client_cursor_surfaces.get(&active.surface_id)?;
        let scene_node_id = self
            .scene_node_id_for_surface(active.surface_id)
            .expect("client cursor surface has no canonical scene node");
        Some(ClientCursorRenderState {
            surface,
            scene_node_id,
            logical_x: (self.last_pointer_x.round() as i32).saturating_sub(active.hotspot_x),
            logical_y: (self.last_pointer_y.round() as i32).saturating_sub(active.hotspot_y),
            hotspot_x: active.hotspot_x,
            hotspot_y: active.hotspot_y,
        })
    }

    pub(in crate::compositor) fn client_cursor_surface_active(&self) -> bool {
        !self.cursor_magnifier_active()
            && self
                .focused_client_cursor
                .as_ref()
                .and_then(ClientCursorChoice::surface)
                .is_some()
    }

    pub(in crate::compositor) fn client_cursor_explicitly_hidden(&self) -> bool {
        self.focused_client_cursor
                .as_ref()
                .is_some_and(ClientCursorChoice::is_hidden)
            || self.focused_client_cursor.as_ref().and_then(ClientCursorChoice::surface)
                .is_some_and(|active| {
                    // A blank, transparent, or not-yet-populated surface is an
                    // intentional client cursor claim. Never reveal the theme.
                    self.transparent_cursor_surfaces.contains(&active.surface_id)
                        || self.client_cursor_surfaces.get(&active.surface_id)
                            .is_none_or(|surface| surface.alpha_multiplier == 0)
                })
    }

    /// Derive the compatibility signal only from the owner, never from a
    /// separately mutable collection of visibility flags.
    pub(in crate::compositor) fn theme_cursor_fallback_visible(&self) -> bool {
        self.focused_client_cursor.is_none()
    }

    pub(in crate::compositor) fn cursor_presentation(&self) -> CursorPresentation<'_> {
        if self.interaction_cursor_override_active() {
            return CursorPresentation::InteractionOverride(self.compositor_cursor_shape());
        }
        if self.wayland_pointer_dnd_session_active() {
            return CursorPresentation::WaylandDnd(self.wayland_pointer_dnd_cursor_shape());
        }
        if self.client_cursor_explicitly_hidden() {
            return CursorPresentation::Hidden;
        }
        if self.cursor_magnifier_active() {
            return CursorPresentation::Magnifier;
        }
        match self.focused_client_cursor.as_ref() {
            Some(ClientCursorChoice::Surface(_)) => self.selected_cursor_surface()
                .map_or(CursorPresentation::Hidden, CursorPresentation::ClientSurface),
            Some(ClientCursorChoice::Shape { shape, .. }) => CursorPresentation::ClientShape(*shape),
            Some(ClientCursorChoice::Hidden { .. }) => CursorPresentation::Hidden,
            None => CursorPresentation::Theme(self.compositor_cursor_shape()),
        }
    }

    pub(in crate::compositor) fn client_cursor_shape(&self) -> Option<u32> {
        match self.focused_client_cursor.as_ref()? {
            ClientCursorChoice::Shape { shape, .. } => Some(*shape),
            ClientCursorChoice::Hidden { .. } | ClientCursorChoice::Surface(_) => None,
        }
    }

    pub(in crate::compositor) fn send_keyboard_key(&mut self, key: u32, pressed: bool) {
        let physical_changed = self.update_keyboard_physical_state(key, pressed);
        self.send_keyboard_key_after_state_update(key, pressed, physical_changed);
    }

    pub(in crate::compositor) fn update_keyboard_physical_state(
        &mut self,
        key: u32,
        pressed: bool,
    ) -> bool {
        if !self.ensure_keyboard_state() {
            return false;
        }
        self.restore_physical_keyboard();
        self.keyboard_state.update_physical_key(key, pressed)
    }

    pub(in crate::compositor) fn send_keyboard_key_after_state_update(
        &mut self,
        key: u32,
        pressed: bool,
        modifiers_changed: bool,
    ) {
        if !self.ensure_keyboard_state() {
            return;
        }
        self.restore_physical_keyboard();
        if self.workspace_overview_key(key, pressed) {
            return;
        }
        if pressed {
            self.pressed_keys.insert(key);
        } else {
            self.pressed_keys.remove(&key);
        }
        if self.route_key_to_input_method(key, pressed, modifiers_changed) {
            return;
        }
        let Some(surface) = self.focused_surface.clone() else {
            return;
        };
        if pressed {
            let root = self.presentation_owner_root_for_surface(compositor_surface_id(&surface));
            self.cancel_pending_close(root);
        }
        let state = if pressed {
            wl_keyboard::KeyState::Pressed
        } else {
            wl_keyboard::KeyState::Released
        };
        let time = wayland_event_time();

        self.ensure_keyboard_focus(&surface);

        let serialized_state = self.keyboard_serialized_state();
        let serial = self.next_configure_serial();
        self.remember_input_serial(
            serial,
            surface.clone(),
            InputSerialKind::KeyboardKeyPress { key },
        );
        for keyboard in self
            .keyboard_resources
            .iter()
            .filter(|keyboard| resource_belongs_to_surface_client(*keyboard, &surface))
        {
            let _ = keyboard.send_event(wl_keyboard::Event::Key {
                serial,
                time,
                key,
                state: WEnum::Value(state),
            });
        }
        if modifiers_changed {
            self.send_keyboard_modifiers(&surface, serial, serialized_state);
        }
    }

    pub(in crate::compositor) fn send_keyboard_key_without_state_update(
        &mut self,
        key: u32,
        pressed: bool,
    ) {
        self.send_keyboard_key_after_state_update(key, pressed, false);
    }

    pub(in crate::compositor) fn send_keyboard_modifiers_without_key(&mut self) {
        self.restore_physical_keyboard();
        if !self.ensure_keyboard_state() {
            return;
        }
        let Some(surface) = self.focused_surface.clone() else {
            return;
        };
        self.ensure_keyboard_focus(&surface);
        let serial = self.next_configure_serial();
        self.send_keyboard_modifiers(&surface, serial, self.keyboard_serialized_state());
    }

    pub(in crate::compositor) fn clear_keyboard_transient_state_for_session_switch(&mut self) {
        if self.keyboard_surface.is_some() {
            self.keyboard_surface_to_restore = self.keyboard_surface.clone();
            self.clear_keyboard_focus();
        }
        self.keyboard_state.clear_transient_key_state();
        self.pressed_keys.clear();
    }

    pub(in crate::compositor) fn restore_keyboard_focus_after_session_switch(&mut self) {
        let Some(surface) = self.keyboard_surface_to_restore.take() else {
            return;
        };
        if !surface.is_alive()
            || !self
                .focused_surface
                .as_ref()
                .is_some_and(|focused| same_surface_resource(focused, &surface))
        {
            return;
        }
        self.ensure_keyboard_focus(&surface);
    }

    pub(in crate::compositor) fn ensure_keyboard_focus(&mut self, surface: &wl_surface::WlSurface) {
        if !self.session_lock_allows_input(compositor_surface_id(surface)) {
            // A locked session delivers keys to lock surfaces only.
            if self.keyboard_surface.is_some() {
                self.clear_keyboard_focus();
            }
            return;
        }
        if self
            .keyboard_surface_to_restore
            .as_ref()
            .is_some_and(|remembered| !same_surface_resource(remembered, surface))
        {
            self.keyboard_surface_to_restore = None;
        }
        if self.pointer_hit_instrumentation_enabled {
            self.pointer_hit_metrics.keyboard_focus_reconciliations += 1;
        }
        if self
            .keyboard_surface
            .as_ref()
            .is_some_and(|current| same_surface_resource(current, surface))
        {
            return;
        }

        self.agent_yield_to_user(surface);
        self.clear_keyboard_focus();
        self.keyboard_resources.retain(Resource::is_alive);
        let keyboards = self
            .keyboard_resources
            .iter()
            .filter(|keyboard| resource_belongs_to_surface_client(*keyboard, surface))
            .cloned()
            .collect::<Vec<_>>();
        if keyboards.is_empty() {
            return;
        }

        let target_client_id = surface.client().map(|client| client.id());
        if let Some(target_client_id) = target_client_id.as_ref() {
            // Canonical selections survive focus movement. Reoffer the current
            // per-channel state to the newly focused recipient without
            // creating a broker mutation or touching data-control clients.
            self.publish_clipboard_to_client(target_client_id);
            self.publish_primary_to_client(target_client_id);
        }

        let serialized_state = self.keyboard_serialized_state();
        let serial = self.next_configure_serial();
        for keyboard in keyboards {
            let _ = keyboard.send_event(wl_keyboard::Event::Enter {
                serial,
                surface: surface.clone(),
                keys: self
                    .pressed_keys
                    .iter()
                    .flat_map(|key| key.to_ne_bytes())
                    .collect(),
            });
            let _ = keyboard.send_event(wl_keyboard::Event::Modifiers {
                serial,
                mods_depressed: serialized_state.depressed,
                mods_latched: serialized_state.latched,
                mods_locked: serialized_state.locked,
                group: serialized_state.group,
            });
        }
        pointer_debug_log(format!(
            "keyboard enter surface={} client={}",
            compositor_surface_id(surface),
            wayland_resource_client_label(surface)
        ));
        self.keyboard_surface = Some(surface.clone());
        self.text_input_focus_changed();
        self.refresh_keyboard_shortcut_inhibition();
    }

    pub(in crate::compositor) fn send_keyboard_modifiers(
        &mut self,
        surface: &wl_surface::WlSurface,
        serial: u32,
        serialized_state: KeyboardSerializedState,
    ) {
        self.keyboard_resources.retain(Resource::is_alive);
        for keyboard in self
            .keyboard_resources
            .iter()
            .filter(|keyboard| resource_belongs_to_surface_client(*keyboard, surface))
        {
            let _ = keyboard.send_event(wl_keyboard::Event::Modifiers {
                serial,
                mods_depressed: serialized_state.depressed,
                mods_latched: serialized_state.latched,
                mods_locked: serialized_state.locked,
                group: serialized_state.group,
            });
        }
    }

    pub(in crate::compositor) fn clear_keyboard_focus(&mut self) {
        self.restore_physical_keyboard();
        let Some(surface) = self.keyboard_surface.take() else {
            return;
        };
        self.text_input_focus_changed();
        if let Some(client_id) = surface.client().map(|client| client.id()) {
            self.retire_clipboard_selection_offers_for_client(&client_id);
            self.retire_primary_selection_offers_for_client(&client_id);
            self.publish_clipboard_clear_to_client(&client_id);
            self.publish_primary_clear_to_client(&client_id);
        }
        self.keyboard_resources.retain(Resource::is_alive);
        let keyboards = self
            .keyboard_resources
            .iter()
            .filter(|keyboard| resource_belongs_to_surface_client(*keyboard, &surface))
            .cloned()
            .collect::<Vec<_>>();
        if keyboards.is_empty() {
            self.refresh_keyboard_shortcut_inhibition();
            return;
        }

        let serial = self.next_configure_serial();
        for keyboard in keyboards {
            let _ = keyboard.send_event(wl_keyboard::Event::Leave {
                serial,
                surface: surface.clone(),
            });
        }
        pointer_debug_log(format!(
            "keyboard leave surface={} client={}",
            compositor_surface_id(&surface),
            wayland_resource_client_label(&surface)
        ));
        self.refresh_keyboard_shortcut_inhibition();
    }

    pub(in crate::compositor) fn send_pointer_motion(&mut self, x: f64, y: f64) {
        if self.workspace_overview_owns_input() {
            self.update_pointer_position_state(x, y);
            return;
        }
        self.pointer_hit_metrics.raw_pointer_motion_samples = self
            .pointer_hit_metrics
            .raw_pointer_motion_samples
            .saturating_add(1);
        if self.wayland_pointer_dnd_routing_active() {
            self.update_pointer_position_state(x, y);
            if self.wayland_pointer_dnd_session_active() {
                let hit = self.pointer_scene_hit_at(x, y);
                self.update_drag_target_at(x, y);
                self.refresh_dnd_cursor_shape();
                self.update_decoration_hover_for_scene_hit(&hit);
            }
            return;
        }
        if let Some(active) = self.active_locked_pointer_binding() {
            pointer_debug_log_lazy(|| {
                format!(
                    "pointer.motion locked=true absolute_suppressed=true requested_output=({},{}) anchor_output=({},{})",
                    x, y, active.activation_anchor.x, active.activation_anchor.y
                )
            });
            self.pin_locked_pointer_focus(&active);
            return;
        }
        if self.active_confined_pointer_binding().is_some() {
            self.send_confined_pointer_motion(x, y);
            return;
        }
        if self.handle_pending_titlebar_motion(x, y) {
            self.update_interaction_pointer_position_without_client_dispatch(x, y);
            return;
        }
        if self.window_interaction_active() {
            self.update_window_interaction(x, y);
            self.update_interaction_pointer_position_without_client_dispatch(x, y);
            let _ = self.send_window_interaction_pointer_motion(
                u64::from(wayland_event_time()).saturating_mul(1_000),
                x,
                y,
            );
            return;
        }
        self.update_pointer_position_state(x, y);
        let hit = self.pointer_scene_hit_at(x, y);
        self.update_drag_target_at(x, y);
        self.refresh_dnd_cursor_shape();
        if self.send_implicit_pointer_grab_motion(x, y) {
            self.update_decoration_hover_for_scene_hit(&hit);
            return;
        }
        self.update_decoration_hover_for_scene_hit(&hit);
        if !self.pointer_scene_hit_allowed_by_popup_grab(&hit) {
            self.clear_pointer_focus();
            return;
        }
        let PointerSceneHit::Client { target } = hit else {
            self.focus_desktop_window_at_pointer_scene_hit(&hit);
            self.clear_pointer_focus();
            return;
        };
        self.focus_desktop_window_for_pointer_motion_target(&target);
        let time = wayland_event_time();
        let focus_is_unchanged = self
            .pointer_surface
            .as_ref()
            .is_some_and(|current| same_surface_resource(current, &target.surface));
        let focus_update = if focus_is_unchanged {
            PointerFocusUpdate::Unchanged
        } else {
            self.ensure_pointer_focus(&target.surface)
        };
        match focus_update {
            PointerFocusUpdate::Unchanged => {
                if self.pointer_hit_instrumentation_enabled {
                    self.pointer_hit_metrics.pointer_enter_same_surface_skips = self
                        .pointer_hit_metrics
                        .pointer_enter_same_surface_skips
                        .saturating_add(1);
                }
            }
            PointerFocusUpdate::Changed => self.send_pointer_enter_if_needed(&target),
            PointerFocusUpdate::Suppressed => {}
        }

        for pointer in self
            .pointer_resources
            .iter()
            .filter(|pointer| resource_belongs_to_surface_client(*pointer, &target.surface))
        {
            let _ = pointer.send_event(wl_pointer::Event::Motion {
                time,
                surface_x: target.surface_x,
                surface_y: target.surface_y,
            });
            send_pointer_frame_if_supported(pointer);
        }
    }

    pub(in crate::compositor) fn send_window_interaction_pointer_motion(
        &mut self,
        timestamp_usec: u64,
        x: f64,
        y: f64,
    ) -> usize {
        let Some((interaction_id, root_surface_id, pointer_motion_surface_id)) =
            self.window_interaction.map(|interaction| {
                (
                    interaction.id,
                    interaction.root_surface_id,
                    interaction.pointer_motion_surface_id,
                )
            })
        else {
            return 0;
        };
        let Some(surface_id) = pointer_motion_surface_id else {
            pointer_debug_log_lazy(|| {
                format!(
                    "pointer.interaction_motion interaction={} target=none dispatched=0 relative_suppressed=true",
                    interaction_id.get(),
                )
            });
            return 0;
        };
        let Some(surface) = self.surface_resource_by_id(surface_id) else {
            pointer_debug_log_lazy(|| {
                format!(
                    "pointer.interaction_motion interaction={} target={} dispatched=0 reason=surface-missing relative_suppressed=true",
                    interaction_id.get(),
                    surface_id,
                )
            });
            return 0;
        };
        if !surface.is_alive() || self.root_surface_id_for_surface(surface_id) != root_surface_id {
            pointer_debug_log_lazy(|| {
                format!(
                    "pointer.interaction_motion interaction={} target={} dispatched=0 reason=target-not-owned relative_suppressed=true",
                    interaction_id.get(),
                    surface_id,
                )
            });
            return 0;
        }
        let Some(target) = self.pointer_target_for_grabbed_surface_at_output(&surface, x, y) else {
            pointer_debug_log_lazy(|| {
                format!(
                    "pointer.interaction_motion interaction={} target={} dispatched=0 reason=surface-not-renderable relative_suppressed=true",
                    interaction_id.get(),
                    surface_id,
                )
            });
            return 0;
        };

        self.last_pointer_motion_usec = Some(timestamp_usec);
        let time = wayland_event_time();
        self.pointer_resources.retain(Resource::is_alive);
        let mut dispatched = 0;
        for pointer in self.pointer_resources.iter().filter(|pointer| {
            resource_belongs_to_surface_client(*pointer, &target.surface)
                && self.pointer_resource_entered_surface(pointer, &target.surface)
        }) {
            let _ = pointer.send_event(wl_pointer::Event::Motion {
                time,
                surface_x: target.surface_x,
                surface_y: target.surface_y,
            });
            send_pointer_frame_if_supported(pointer);
            dispatched += 1;
        }
        self.pointer_hit_metrics
            .interaction_pointer_resource_iterations = self
            .pointer_hit_metrics
            .interaction_pointer_resource_iterations
            .saturating_add(dispatched as u64);
        pointer_debug_log_lazy(|| {
            format!(
                "pointer.interaction_motion interaction={} root={} target={} output=({x},{y}) local=({},{}) dispatched={} relative_suppressed=true",
                interaction_id.get(),
                root_surface_id,
                surface_id,
                target.surface_x,
                target.surface_y,
                dispatched,
            )
        });
        dispatched
    }

    pub(in crate::compositor) fn update_pointer_position(&mut self, x: f64, y: f64) {
        self.update_pointer_position_state(x, y);
        self.update_decoration_hover();
    }

    fn update_pointer_position_state(&mut self, x: f64, y: f64) {
        let changed = self.last_pointer_x != x || self.last_pointer_y != y;
        let moves_visible_cursor = changed
            && (self.compositor_cursor_override_shape().is_some()
                || self.wayland_pointer_dnd_session_active()
                || self.client_cursor_render_state().is_some());
        self.last_pointer_x = x;
        self.last_pointer_y = y;
        if changed {
            self.workspace_overview_pointer_moved();
            self.desktop_reveal_on_pointer_motion();
            self.update_active_drag_icon_position();
            self.update_toplevel_drag_position();
            if !self.workspace_overview_owns_input() {
                self.follow_pointer_to_output(x, y);
            }
            self.update_ext_capture_cursor_sessions();
        }
        if moves_visible_cursor {
            self.advance_cursor_generation();
        }
    }

    /// Output focus follows the pointer, so new windows and workspace
    /// keybindings act on the output under the cursor.
    fn follow_pointer_to_output(&mut self, x: f64, y: f64) {
        if self.workspace_manager.outputs().nth(1).is_none() {
            return;
        }
        let (x, y) = (x.floor() as i64, y.floor() as i64);
        let Some(output_id) = self
            .logical_outputs
            .iter()
            .find(|(output_id, output)| {
                self.workspace_manager
                    .output_workspace(**output_id)
                    .is_some()
                    && output.intersects(x, y, x + 1, y + 1)
            })
            .map(|(output_id, _)| *output_id)
        else {
            return;
        };
        let previous_output = self.workspace_manager.focused_output();
        if self.workspace_manager.focus_output(output_id) {
            self.invalidate_vrr_output_focus(previous_output,Some(output_id));
            self.publish_workspace_state();
        }
    }

    pub(in crate::compositor) fn update_pointer_position_without_client_dispatch(
        &mut self,
        x: f64,
        y: f64,
    ) -> bool {
        let changed = self.last_pointer_x != x || self.last_pointer_y != y;
        let moves_visible_cursor = changed
            && (self.compositor_cursor_override_shape().is_some()
                || self.wayland_pointer_dnd_session_active()
                || self.client_cursor_render_state().is_some());
        self.update_pointer_position(x, y);
        moves_visible_cursor
    }

    pub(in crate::compositor) fn update_interaction_pointer_position_without_client_dispatch(
        &mut self,
        x: f64,
        y: f64,
    ) -> bool {
        self.pointer_hit_metrics.interaction_pointer_local_updates = self
            .pointer_hit_metrics
            .interaction_pointer_local_updates
            .saturating_add(1);
        self.pointer_hit_metrics
            .interaction_generic_hover_hit_tests_avoided = self
            .pointer_hit_metrics
            .interaction_generic_hover_hit_tests_avoided
            .saturating_add(1);
        let changed = self.last_pointer_x != x || self.last_pointer_y != y;
        let moves_visible_cursor = changed
            && (self.compositor_cursor_override_shape().is_some()
                || self.wayland_pointer_dnd_session_active()
                || self.client_cursor_render_state().is_some());
        self.update_pointer_position_state(x, y);
        moves_visible_cursor
    }

    pub(in crate::compositor) fn send_pointer_motion_sample(
        &mut self,
        sample: PointerMotionSample,
    ) {
        self.last_pointer_motion_usec = Some(sample.timestamp_usec);
        if self.workspace_overview_owns_input() {
            if let Some(position) = sample.absolute {
                self.update_pointer_position_state(position.x, position.y);
            }
            return;
        }
        if let Some(relative) = sample.relative {
            self.last_relative_pointer_motion = Some(relative);
            self.send_relative_pointer_motion(sample.timestamp_usec, relative);
        }
        if let Some(position) = sample.absolute {
            let locked_surface_id = self
                .pointer_surface
                .as_ref()
                .map(compositor_surface_id)
                .filter(|surface_id| {
                    self.effective_locked_pointer_surface_for_absolute_motion() == Some(*surface_id)
                });
            if self.wayland_pointer_dnd_routing_active() || locked_surface_id.is_none() {
                self.send_pointer_motion(position.x, position.y);
            } else if let Some(surface_id) = locked_surface_id {
                pointer_debug_log_lazy(|| {
                    format!(
                        "pointer.motion locked=true absolute_suppressed=true output=({},{}) surface={}",
                        position.x, position.y, surface_id
                    )
                });
            }
        }
    }
}
