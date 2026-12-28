//! `astrea_outside_press_v1`: shell popups hear about presses outside them
//! while those presses reach whatever is underneath.

use crate::astrea_outside_press::server::astrea_outside_press_watch_v1::AstreaOutsidePressWatchV1;

use super::super::*;

#[derive(Debug)]
pub(in crate::compositor) struct OutsidePressWatch {
    resource: AstreaOutsidePressWatchV1,
    surfaces: Vec<wl_surface::WlSurface>,
}

impl CompositorState {
    /// The shell's authenticated connection, or another connection of the same
    /// process (Qt draws the shell's windows on its own).
    pub(in crate::compositor) fn astrea_shell_process_allowed(
        &self,
        client: &Client,
        handle: &DisplayHandle,
    ) -> bool {
        if self.astrea_shell_client_allowed(client, handle) {
            return true;
        }
        let Ok(credentials) = client.get_credentials(handle) else {
            return false;
        };
        let backend = handle.backend_handle();
        self.astrea_shell_authenticated_clients.iter().any(|id| {
            backend
                .get_client_credentials(id.clone())
                .is_ok_and(|shell| shell.pid == credentials.pid && shell.uid == credentials.uid)
        })
    }

    pub(in crate::compositor) fn add_outside_press_watch(
        &mut self,
        resource: AstreaOutsidePressWatchV1,
    ) {
        self.outside_press_watches.push(OutsidePressWatch {
            resource,
            surfaces: Vec::new(),
        });
    }

    pub(in crate::compositor) fn remove_outside_press_watch(
        &mut self,
        resource: &AstreaOutsidePressWatchV1,
    ) {
        self.outside_press_watches
            .retain(|watch| watch.resource != *resource);
    }

    pub(in crate::compositor) fn add_outside_press_surface(
        &mut self,
        resource: &AstreaOutsidePressWatchV1,
        surface: wl_surface::WlSurface,
    ) {
        if let Some(watch) = self
            .outside_press_watches
            .iter_mut()
            .find(|watch| watch.resource == *resource)
        {
            watch
                .surfaces
                .retain(|kept| kept.is_alive() && *kept != surface);
            watch.surfaces.push(surface);
        }
    }

    pub(in crate::compositor) fn clear_outside_press_surfaces(
        &mut self,
        resource: &AstreaOutsidePressWatchV1,
    ) {
        if let Some(watch) = self
            .outside_press_watches
            .iter_mut()
            .find(|watch| watch.resource == *resource)
        {
            watch.surfaces.clear();
        }
    }

    /// Called for every press, before anything consumes it.
    pub(in crate::compositor) fn notify_outside_press(&mut self) {
        if self
            .outside_press_watches
            .iter()
            .all(|watch| watch.surfaces.is_empty())
        {
            return;
        }
        let target = self
            .pointer_target_at(self.last_pointer_x, self.last_pointer_y)
            .map(|target| compositor_surface_id(&target.surface));
        let mut notified = false;
        for watch in &self.outside_press_watches {
            let inside = watch.surfaces.is_empty()
                || target.is_some_and(|target| {
                    let owner = self.presentation_owner_root_for_surface(target);
                    watch.surfaces.iter().any(|surface| {
                        surface.is_alive() && {
                            let inside = compositor_surface_id(surface);
                            owner == inside || self.surface_is_descendant_of(target, inside)
                        }
                    })
                });
            if !inside {
                watch.resource.pressed();
                notified = true;
            }
        }
        // A popup holding the keyboard gives it back to the window focused
        // before it once it closes; a press on a window moves that target.
        if notified
            && self.exclusive_keyboard_layer_surface.is_some()
            && let Some(target) = target
        {
            let root = self.presentation_owner_root_for_surface(target);
            if self.toplevel_surfaces.contains_key(&root)
                && let Some(surface) = self.surface_resource_by_id(root)
            {
                self.last_application_keyboard_focus = Some(surface);
            }
        }
    }
}
