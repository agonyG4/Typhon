use std::collections::BTreeMap;

use super::*;

impl CompositorState {
    pub(crate) fn has_pending_astrea_toplevel_publication(&self) -> bool {
        self.astrea_toplevel_publisher.has_pending_publication()
    }

    pub(crate) fn reconcile_astrea_toplevels(
        &mut self,
        display: &DisplayHandle,
    ) -> AstreaToplevelPublicationSummary {
        if !self.astrea_toplevel_publisher.should_reconcile() {
            return self.astrea_toplevel_publisher.clean_summary();
        }
        let needs_full = self.astrea_toplevel_publisher.needs_full_reconciliation();
        let needs_foreign = !self.wlr_toplevel_managers.is_empty()
            || !self.ext_toplevel_lists.is_empty()
            || self.has_ext_toplevel_capture_sessions();
        // All three consumers observe the same bounded snapshot. Avoid a
        // full collection when only the incremental Astrea path needs work.
        let shared_collection =
            (needs_full || needs_foreign).then(|| self.collect_astrea_toplevels());
        if let Some(Ok(collection)) = &shared_collection {
            self.sync_wlr_foreign_toplevels(display, &collection.snapshots);
            self.sync_ext_foreign_toplevels(display, &collection.snapshots);
        }
        let dirty_ids = self.astrea_toplevel_publisher.dirty_window_ids();
        let dirty_snapshots = dirty_ids
            .into_iter()
            .map(|window_id| (window_id, self.astrea_toplevel_snapshot(window_id)))
            .collect();
        let collection = if needs_full {
            match shared_collection.expect("full reconciliation requires a collection") {
                Ok(collection) => Some(collection),
                Err(()) => {
                    if self.astrea_toplevel_publisher.has_active_transaction() {
                        // An uncollectable follow-up target must not strand the
                        // already-frozen transaction. Complete the committed
                        // publication and fail closed for the follow-up.
                        let summary = self.astrea_toplevel_publisher.reconcile(
                            display,
                            None,
                            BTreeMap::new(),
                        );
                        self.publish_workspace_presence_if_dirty();
                        return summary;
                    }
                    self.astrea_toplevel_publisher.fail_all_managers();
                    self.astrea_toplevel_publisher
                        .clear_failed_collection_state();
                    let summary = AstreaToplevelPublicationSummary {
                        revision: self.astrea_toplevel_publisher.revision,
                        manager_count: self.astrea_toplevel_publisher.manager_count(),
                        ..AstreaToplevelPublicationSummary::default()
                    };
                    self.publish_workspace_presence_if_dirty();
                    return summary;
                }
            }
        } else {
            None
        };
        let summary =
            self.astrea_toplevel_publisher
                .reconcile(display, collection, dirty_snapshots);
        self.publish_workspace_presence_if_dirty();
        summary
    }

    pub(in crate::compositor) fn mark_astrea_toplevel_dirty(&mut self, window_id: WindowId) {
        self.astrea_toplevel_publisher.mark_window_dirty(window_id);
    }

    pub(in crate::compositor) fn mark_astrea_toplevel_removed(&mut self, window_id: WindowId) {
        self.workspace_presence_dirty = true;
        self.astrea_toplevel_publisher
            .mark_window_removed(window_id);
    }

    pub(in crate::compositor) fn mark_astrea_toplevel_structure_dirty(&mut self) {
        self.workspace_presence_dirty = true;
        self.astrea_toplevel_publisher.mark_structure_dirty();
    }

    fn publish_workspace_presence_if_dirty(&mut self) {
        if self.workspace_presence_dirty {
            self.publish_workspace_state();
        }
    }

    pub(in crate::compositor) fn remove_astrea_toplevel_client(&mut self, client_id: &ClientId) {
        self.astrea_shell_authenticated_clients.remove(client_id);
        self.astrea_toplevel_authorized_clients.remove(client_id);
        self.astrea_toplevel_publisher.remove_client(client_id);
    }
}

impl OwnCompositorServer {
    pub fn begin_native_input_batch(&mut self) {
        self.native_input_batch_active = true;
        self.native_input_batch_flush_pending = false;
    }

    pub fn end_native_input_batch(&mut self) -> Result<bool, CompositorError> {
        self.native_input_batch_active = false;
        let flush_pending = std::mem::take(&mut self.native_input_batch_flush_pending);
        if flush_pending {
            self.state.sync_xdg_toplevel_activation();
            self.flush_wire_clients()?;
        }
        Ok(flush_pending)
    }

    /// Close the write-side batch on both success and ordinary error paths.
    /// Do not replace the original operation error with a flush error.
    pub fn with_native_input_batch<E>(
        &mut self,
        run: impl FnOnce(&mut Self) -> Result<(), E>,
    ) -> Result<bool, E>
    where
        E: From<CompositorError>,
    {
        self.begin_native_input_batch();
        let operation = run(self);
        let flush = self.end_native_input_batch();
        operation?;
        flush.map_err(E::from)
    }

    pub fn flush_wayland_clients(&mut self) -> Result<(), CompositorError> {
        if self.defer_input_wire_flush() {
            return Ok(());
        }
        self.state.sync_xdg_toplevel_activation();
        self.flush_wire_clients()?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn wayland_flush_count_for_tests(&self) -> u64 {
        self.wayland_flush_count
    }

    pub fn has_pending_astrea_toplevel_publication(&self) -> bool {
        self.state.has_pending_astrea_toplevel_publication()
    }

    pub(crate) fn publish_astrea_toplevel_updates(&mut self) -> AstreaToplevelPublicationSummary {
        let display = self.display.handle();
        self.state.reconcile_astrea_toplevels(&display)
    }

    pub fn service_pending_astrea_toplevel_updates(&mut self) {
        if !self.has_pending_astrea_toplevel_publication() {
            return;
        }
        self.publish_astrea_toplevel_updates();
    }

    pub fn send_keyboard_key(&mut self, key: u32, pressed: bool) {
        self.state.send_keyboard_key(key, pressed);
        self.publish_astrea_toplevel_updates();
        let _ = self.flush_wayland_clients();
    }

    pub fn send_keyboard_key_without_publication(&mut self, key: u32, pressed: bool) {
        self.state.send_keyboard_key(key, pressed);
        let _ = self.flush_wayland_clients();
    }

    pub fn update_keyboard_state_without_publication(&mut self, key: u32, pressed: bool) -> bool {
        self.state.update_keyboard_physical_state(key, pressed)
    }

    #[doc(hidden)]
    pub fn keyboard_binding_translation(
        &self,
        key: u32,
    ) -> crate::compositor::keyboard::KeyboardBindingTranslation {
        self.state.keyboard_binding_translation(key)
    }

    #[cfg(test)]
    pub(crate) fn fail_keyboard_state_for_test(&mut self) {
        self.state.fail_keyboard_state_for_test();
    }

    pub fn send_keyboard_key_after_state_update_without_publication(
        &mut self,
        key: u32,
        pressed: bool,
        modifiers_changed: bool,
    ) {
        self.state
            .send_keyboard_key_after_state_update(key, pressed, modifiers_changed);
        let _ = self.flush_wayland_clients();
    }

    pub fn send_keyboard_key_without_state_update(&mut self, key: u32, pressed: bool) {
        self.state
            .send_keyboard_key_without_state_update(key, pressed);
        let _ = self.flush_wayland_clients();
    }

    pub fn send_keyboard_modifiers_without_key(&mut self) {
        self.state.send_keyboard_modifiers_without_key();
        let _ = self.flush_wayland_clients();
    }

    pub fn keyboard_layout_snapshot(
        &mut self,
    ) -> Result<crate::control_snapshots::KeyboardLayoutSnapshot, KeyboardLayoutControlError> {
        self.state.keyboard_layout_snapshot()
    }

    pub fn set_keyboard_layout(
        &mut self,
        index: u32,
    ) -> Result<crate::control_snapshots::KeyboardLayoutSnapshot, KeyboardLayoutControlError> {
        let mutation = self.state.set_keyboard_layout(index)?;
        if mutation.changed {
            self.send_keyboard_modifiers_without_key();
        }
        Ok(mutation.snapshot)
    }

    pub fn next_keyboard_layout(
        &mut self,
    ) -> Result<crate::control_snapshots::KeyboardLayoutSnapshot, KeyboardLayoutControlError> {
        let mutation = self.state.next_keyboard_layout()?;
        if mutation.changed {
            self.send_keyboard_modifiers_without_key();
        }
        Ok(mutation.snapshot)
    }

    pub fn previous_keyboard_layout(
        &mut self,
    ) -> Result<crate::control_snapshots::KeyboardLayoutSnapshot, KeyboardLayoutControlError> {
        let mutation = self.state.previous_keyboard_layout()?;
        if mutation.changed {
            self.send_keyboard_modifiers_without_key();
        }
        Ok(mutation.snapshot)
    }

    pub fn initialize_keyboard_state_with_config(
        &mut self,
        config: crate::compositor::keyboard::KeyboardConfig,
        source: crate::control_snapshots::KeyboardConfigurationSource,
        persistence: crate::control_snapshots::KeyboardConfigurationPersistence,
        environment_override_active: bool,
    ) -> Result<(), KeyboardConfigurationControlError> {
        self.state.initialize_keyboard_state_with_config(
            config,
            source,
            persistence,
            environment_override_active,
        )
    }

    pub fn keyboard_leds(&self) -> crate::compositor::KeyboardLeds {
        self.state.keyboard_leds()
    }

    pub fn keyboard_configuration_snapshot(
        &mut self,
    ) -> Result<
        crate::control_snapshots::KeyboardConfigurationSnapshot,
        KeyboardConfigurationControlError,
    > {
        self.state.keyboard_configuration_snapshot()
    }

    pub fn prepare_keyboard_configuration(
        &mut self,
        config: crate::compositor::keyboard::KeyboardConfig,
    ) -> Result<
        crate::compositor::keyboard::KeyboardConfigurationPreparation,
        KeyboardConfigurationControlError,
    > {
        self.state.prepare_keyboard_configuration(config)
    }

    pub fn mark_keyboard_configuration_persisted(
        &mut self,
    ) -> Result<(), KeyboardConfigurationControlError> {
        self.state.mark_keyboard_configuration_persisted()
    }

    pub fn abort_keyboard_configuration(&mut self) -> bool {
        self.state.abort_keyboard_configuration()
    }

    pub fn keyboard_configuration_pending(&self) -> bool {
        self.state.keyboard_configuration_pending()
    }

    pub fn keyboard_configuration_pending_is_persisted(&self) -> bool {
        self.state.keyboard_configuration_pending_is_persisted()
    }

    pub fn keyboard_reconfiguration_is_quiescent(&self) -> bool {
        self.state.keyboard_reconfiguration_is_quiescent()
    }

    pub fn commit_keyboard_configuration(
        &mut self,
    ) -> Result<KeyboardConfigurationMutation, KeyboardConfigurationControlError> {
        let mutation = self.state.commit_keyboard_configuration()?;
        if mutation.keymap_changed {
            self.state.publish_keyboard_keymap();
        }
        if mutation.repeat_changed {
            self.state.publish_keyboard_repeat_info();
        }
        if mutation.modifiers_changed {
            self.state.send_keyboard_modifiers_without_key();
        }
        let _ = self.flush_wayland_clients();
        Ok(mutation)
    }

    pub fn clear_keyboard_transient_state_for_session_switch(&mut self) {
        self.state
            .clear_keyboard_transient_state_for_session_switch();
        let _ = self.flush_wayland_clients();
    }

    pub fn restore_keyboard_focus_after_session_switch(&mut self) {
        self.state.restore_keyboard_focus_after_session_switch();
        let _ = self.flush_wayland_clients();
    }

    pub fn send_pointer_motion(&mut self, x: f64, y: f64) {
        self.state.send_pointer_motion(x, y);
        self.publish_astrea_toplevel_updates();
        let _ = self.flush_wayland_clients();
    }

    pub fn update_pointer_position_without_client_dispatch(&mut self, x: f64, y: f64) -> bool {
        self.state
            .update_pointer_position_without_client_dispatch(x, y)
    }

    pub fn update_interaction_pointer_position_without_client_dispatch(
        &mut self,
        x: f64,
        y: f64,
    ) -> bool {
        self.state
            .update_interaction_pointer_position_without_client_dispatch(x, y)
    }

    pub fn send_pointer_motion_sample(&mut self, sample: PointerMotionSample) {
        self.state.send_pointer_motion_sample(sample);
        self.publish_astrea_toplevel_updates();
        let _ = self.flush_wayland_clients();
    }

    pub fn send_pointer_motion_sample_without_publication(&mut self, sample: PointerMotionSample) {
        self.state.send_pointer_motion_sample(sample);
        let _ = self.flush_wayland_clients();
    }

    pub fn send_window_interaction_pointer_motion(
        &mut self,
        timestamp_usec: u64,
        x: f64,
        y: f64,
    ) -> usize {
        let dispatched = self
            .state
            .send_window_interaction_pointer_motion(timestamp_usec, x, y);
        self.publish_astrea_toplevel_updates();
        let _ = self.flush_wayland_clients();
        dispatched
    }

    pub fn send_window_interaction_pointer_motion_without_publication(
        &mut self,
        timestamp_usec: u64,
        x: f64,
        y: f64,
    ) -> usize {
        let dispatched = self
            .state
            .send_window_interaction_pointer_motion(timestamp_usec, x, y);
        let _ = self.flush_wayland_clients();
        dispatched
    }

    pub fn send_pointer_button(&mut self, button: u32, pressed: bool) {
        self.state.send_pointer_button(button, pressed);
        self.publish_astrea_toplevel_updates();
        let _ = self.flush_wayland_clients();
    }

    pub fn send_pointer_button_without_publication(&mut self, button: u32, pressed: bool) {
        self.state.send_pointer_button(button, pressed);
        let _ = self.flush_wayland_clients();
    }

    pub fn minimize_focused_window(&mut self) -> bool {
        let minimized = self.state.minimize_focused_window();
        self.publish_astrea_toplevel_updates();
        let _ = self.flush_wayland_clients();
        minimized
    }

    pub fn close_focused_window(&mut self) -> bool {
        let closed = self.state.close_focused_window();
        self.publish_astrea_toplevel_updates();
        let _ = self.flush_wayland_clients();
        closed
    }

    pub fn restore_next_minimized_window(&mut self) -> bool {
        let restored = self.state.restore_next_minimized_window();
        self.publish_astrea_toplevel_updates();
        let _ = self.flush_wayland_clients();
        restored
    }

    pub fn activate_window(&mut self, surface_id: u32) -> bool {
        let activated = self.state.activate_root_window(surface_id);
        self.publish_astrea_toplevel_updates();
        let _ = self.flush_wayland_clients();
        activated
    }

    /// Activates the topmost managed window with the configured application ID.
    pub fn activate_application_window(&mut self, app_id: &str) -> bool {
        let root_surface_id = self.state.window_stacking.iter().rev().find_map(|id| {
            let window = self.state.window(*id)?;
            (window.kind == DesktopWindowKind::Managed
                && window.is_normal_x11_role()
                && window.metadata.app_id.as_deref() == Some(app_id)
                && (window.state.is_minimized()
                    || self
                        .state
                        .current_root_window_geometry(window.root_surface_id)
                        .is_some()))
            .then_some(window.root_surface_id)
        });
        root_surface_id.is_some_and(|surface_id| self.activate_window(surface_id))
    }

    pub fn toggle_maximize_focused_window(&mut self) -> bool {
        let changed = self.state.toggle_maximize_focused_window();
        self.publish_astrea_toplevel_updates();
        let _ = self.flush_wayland_clients();
        changed
    }

    pub fn decoration_theme_status(&self) -> (String, String, u32, u64, String, Option<String>) {
        self.state.decoration_theme_status()
    }

    pub fn decoration_theme_list(&self) -> Vec<String> {
        self.state.available_decoration_themes()
    }

    pub fn set_decoration_theme(&mut self, name: &str) -> Result<(), String> {
        let result = self.state.set_decoration_theme(name);
        let _ = self.flush_wire_clients();
        result
    }

    pub fn reload_decoration_theme(&mut self) -> Result<(), String> {
        let result = self.state.reload_decoration_theme();
        let _ = self.flush_wire_clients();
        result
    }

    pub fn toggle_fullscreen_focused_window(&mut self) -> bool {
        let changed = self.state.toggle_fullscreen_focused_window();
        self.publish_astrea_toplevel_updates();
        let _ = self.flush_wire_clients();
        changed
    }
}
