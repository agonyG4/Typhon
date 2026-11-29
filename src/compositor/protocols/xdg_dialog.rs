//! xdg-dialog-v1: lifecycle-scoped modal hints and parent focus policy.
use super::super::*;
use wayland_protocols::xdg::dialog::v1::server::{xdg_dialog_v1 as dialog, xdg_wm_dialog_v1 as manager};

#[derive(Debug)]
pub struct DialogData {
    surface_id: u32,
}

impl GlobalDispatch<manager::XdgWmDialogV1, ()> for CompositorState {
    fn bind(
        _: &mut Self, _: &DisplayHandle, _: &Client,
        resource: New<manager::XdgWmDialogV1>, _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<manager::XdgWmDialogV1, ()> for CompositorState {
    fn request(
        state: &mut Self, client: &Client, resource: &manager::XdgWmDialogV1,
        request: manager::Request, _: &(), _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetXdgDialog { id, toplevel } = request {
            let surface_id = toplevel.data::<XdgToplevelData>()
                .map(|data| compositor_surface_id(&data.surface)).unwrap_or(0);
            let dialog = init.init(id, DialogData { surface_id });
            if state.xdg_dialogs.contains_key(&surface_id) {
                state.post_protocol_error(client, resource, manager::Error::AlreadyUsed,
                    "xdg_toplevel already has a dialog");
                return;
            }
            if state.toplevel_surfaces.get(&surface_id)
                .is_some_and(|record| record.toplevel.id() == toplevel.id()) {
                state.xdg_dialogs.insert(surface_id, (dialog.id(), false));
            }
        }
    }
}

impl Dispatch<dialog::XdgDialogV1, DialogData> for CompositorState {
    fn request(
        state: &mut Self, _: &Client, resource: &dialog::XdgDialogV1,
        request: dialog::Request, data: &DialogData, _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let Some((id, modal)) = state.xdg_dialogs.get_mut(&data.surface_id)
            && *id == resource.id() {
            match request {
                dialog::Request::SetModal => *modal = true,
                dialog::Request::UnsetModal => *modal = false,
                _ => {}
            }
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &dialog::XdgDialogV1, data: &DialogData) {
        if state.xdg_dialogs.get(&data.surface_id)
            .is_some_and(|(id, _)| *id == resource.id()) {
            state.xdg_dialogs.remove(&data.surface_id);
        }
    }
}

impl CompositorState {
    /// Redirect parent activation to its topmost mapped modal descendant.
    /// Unrelated applications and parentless dialogs retain normal focus policy.
    pub(in crate::compositor) fn modal_focus_target(&self, mut target: WindowId) -> WindowId {
        if self.xdg_dialogs.is_empty() {
            return target;
        }
        // Parent links are acyclic; the bound also protects against stale links.
        for _ in 0..self.xdg_dialogs.len() {
            let next = self.window_stacking.iter().rev().copied().find(|id| {
                self.window(*id).is_some_and(|window| {
                    window.relationships.parent == Some(target)
                        && !window.state.is_minimized()
                        && self.xdg_dialogs.get(&window.root_surface_id)
                            .is_some_and(|(_, modal)| *modal)
                        && self.xdg_surface_lifecycle(window.root_surface_id)
                            .is_some_and(|lifecycle| lifecycle.currently_mapped)
                        && self.window_is_visible_in_active_scene(*id)
                })
            });
            match next {
                Some(id) => target = id,
                None => break,
            }
        }
        target
    }
}
