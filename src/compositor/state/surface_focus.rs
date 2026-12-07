use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowFocusReason {
    PointerEnter,
    PointerPress,
    ShellActivation,
    InitialMap,
    #[expect(
        dead_code,
        reason = "keyboard navigation has no caller in the current input policy"
    )]
    KeyboardNavigation,
    Restore,
}

impl WindowFocusReason {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::PointerEnter => "pointer-enter",
            Self::PointerPress => "pointer-press",
            Self::ShellActivation => "shell-activation",
            Self::InitialMap => "initial-map",
            Self::KeyboardNavigation => "keyboard-navigation",
            Self::Restore => "restore",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowFocusOutcome {
    Changed,
    NoChange,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowActivationOutcome {
    Changed,
    NoChange,
    Unavailable,
}

impl CompositorState {
    pub(in crate::compositor) fn window_id_for_focus_surface(
        &self,
        surface_id: u32,
    ) -> Option<WindowId> {
        // A popup can take its grab before its first configure installs a
        // placement. Its role already identifies the owning desktop window.
        let root = self.root_surface_id_for_surface(surface_id);
        let owner = self
            .popup_nodes
            .get(&root)
            .map_or(root, |popup| popup.owner_root_id);
        self.window_id_for_surface(owner)
    }

    pub(in crate::compositor) fn focus_surface(&mut self, surface: wl_surface::WlSurface) {
        self.set_desktop_focus(surface, "focus");
    }

    pub(in crate::compositor) fn set_desktop_focus(
        &mut self,
        surface: wl_surface::WlSurface,
        reason: &'static str,
    ) {
        let surface = self.window_id_for_focus_surface(compositor_surface_id(&surface))
            .and_then(|window_id| {
                let target = self.modal_focus_target(window_id);
                (target != window_id).then(|| self.window(target)).flatten()
            })
            .and_then(|window| self.surface_resource_by_id(window.root_surface_id))
            .unwrap_or(surface);
        let old_surface_id = self.focused_surface.as_ref().map(compositor_surface_id);
        let new_surface_id = compositor_surface_id(&surface);
        let old_window_id = self.focused_window_id;
        if !self.session_lock_allows_input(new_surface_id) {
            return;
        }
        let new_window_id = self.window_id_for_focus_surface(new_surface_id);
        if new_window_id.is_some_and(|window_id| !self.window_is_visible_in_active_scene(window_id))
        {
            return;
        }
        let desktop_window_changed = old_window_id != new_window_id;
        let old_foreground_app = old_surface_id
            .filter(|_| desktop_window_changed)
            .and_then(|root| self.fullscreen_owner_for_scene_root(root))
            .and_then(|owner| self.focused_application_over_fullscreen(owner));
        let changed = !self
            .focused_surface
            .as_ref()
            .is_some_and(|current| same_surface_resource(current, &surface));
        if changed && desktop_window_changed {
            self.focus_generation = advance_nonzero_serial(self.focus_generation);
            self.vrr_owner_generation.fetch_add(1, std::sync::atomic::Ordering::Release);
            pointer_debug_log(format!(
                "focus change reason={} old={:?} new={}",
                reason, old_surface_id, new_surface_id
            ));
            focus_debug_log(|| {
                format!("focus_enter reason={reason} old={old_surface_id:?} new={new_surface_id}")
            });
        }
        self.focused_surface = Some(surface.clone());
        self.focused_window_id = self.update_desktop_focus_window(new_surface_id, changed);
        // Focusing a window shown on another output focuses that output.
        if let Some(workspace) = self
            .focused_window_id
            .and_then(|window_id| self.workspace_owner_window_id(window_id))
            .and_then(|window_id| self.window(window_id))
            .and_then(|window| window.management)
            .and_then(|management| management.regular_workspace())
            && let Some(output_id) = self.workspace_manager.workspace_output(workspace)
            && self.workspace_manager.output_workspace(output_id) == Some(workspace)
            && self.workspace_manager.focus_output(output_id)
        {
            self.publish_workspace_state();
        }
        let focus_generation = self.focus_generation;
        if desktop_window_changed
            && let Some(window_id) = self.focused_window_id
            && self.astrea_toplevel_snapshot(window_id).is_some()
            && let Some(window) = self.window_mut(window_id)
        {
            window.last_focus_serial = focus_generation;
        }
        if desktop_window_changed {
            self.xdg_activation_sync_pending = true;
            if let Some(window_id) = old_window_id {
                self.mark_astrea_toplevel_dirty(window_id);
            }
            if let Some(window_id) = self.focused_window_id {
                self.mark_astrea_toplevel_dirty(window_id);
            }
        }
        if desktop_window_changed
            && self
                .fullscreen_owner_for_scene_root(new_surface_id)
                .and_then(|owner| self.focused_application_over_fullscreen(owner))
                != old_foreground_app
        {
            self.restack_for_window_raise_change();
        }
        self.ensure_keyboard_focus(&surface);
        crate::xwayland::trace::emit("focus_wayland_keyboard", || {
            crate::xwayland::trace::TraceFields::new()
                .field("source", "compositor")
                .field("surface_id", new_surface_id)
                .field("focus_generation", self.focus_generation)
                .field("changed", changed)
        });
        self.reevaluate_pointer_constraint_activation_for_surface(new_surface_id);
        if desktop_window_changed && (old_window_id.is_some_and(|id| self.vrr_focus_relevant(id))
            || new_window_id.is_some_and(|id| self.vrr_focus_relevant(id))) {
            // A focus-only transition can disable VRR even if neither client
            // submits another frame. Invalidate stale cursor/owner evidence.
            self.advance_render_generation(RenderGenerationCause::OutputChange);
        }
        if !self
            .layer_surfaces
            .contains_key(&self.root_surface_id_for_surface(new_surface_id))
        {
            self.last_application_keyboard_focus = Some(surface);
        }
    }

    pub(in crate::compositor) fn keyboard_focused_client_id(&self) -> Option<ClientId> {
        self.keyboard_surface
            .as_ref()
            .and_then(Resource::client)
            .map(|client| client.id())
    }

    pub(in crate::compositor) fn client_has_keyboard_focus(&self, client_id: &ClientId) -> bool {
        self.keyboard_focused_client_id()
            .as_ref()
            .is_some_and(|focused_client_id| focused_client_id == client_id)
    }

    pub(in crate::compositor) fn assign_focus_serial_if_needed(&mut self, window_id: WindowId) {
        if self.focused_window_id != Some(window_id)
            || self.astrea_toplevel_snapshot(window_id).is_none()
        {
            return;
        }
        let focus_generation = self.focus_generation;
        if let Some(window) = self.window_mut(window_id)
            && window.last_focus_serial == 0
        {
            window.last_focus_serial = focus_generation;
        }
    }
}

pub(crate) const fn advance_nonzero_serial(value: u64) -> u64 {
    let next = value.wrapping_add(1);
    if next == 0 { 1 } else { next }
}

pub(in crate::compositor) fn focus_debug_log(message: impl FnOnce() -> String) {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ENABLED.get_or_init(|| std::env::var_os("OBLIVION_ONE_FOCUS_DEBUG").is_some()) {
        eprintln!("oblivion-one focus: {}", message());
    }
}

#[cfg(test)]
mod tests {
    use super::advance_nonzero_serial;

    #[test]
    fn focus_serial_never_uses_zero_when_wrapping() {
        assert_eq!(advance_nonzero_serial(0), 1);
        assert_eq!(advance_nonzero_serial(u64::MAX - 1), u64::MAX);
        assert_eq!(advance_nonzero_serial(u64::MAX), 1);
    }
}
