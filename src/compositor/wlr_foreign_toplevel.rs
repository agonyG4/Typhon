//! `zwlr_foreign_toplevel_manager_v1` mirror of the Astrea toplevel snapshots.
//!
//! xdg-desktop-portal-hyprland requires this global before it starts a
//! ScreenCast session, and taskbars use it for window lists.

use std::collections::BTreeMap;

use wayland_protocols_wlr::foreign_toplevel::v1::server::{
    zwlr_foreign_toplevel_handle_v1, zwlr_foreign_toplevel_manager_v1,
};
use wayland_server::backend::ObjectId;

use super::toplevel_publication::{AstreaToplevelSnapshot, AstreaToplevelStates};
use super::*;

const HANDLE_PARENT_SINCE: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PublishedToplevel {
    title: String,
    app_id: String,
    states: AstreaToplevelStates,
    parent: Option<WindowId>,
}

impl PublishedToplevel {
    fn from_snapshot(snapshot: &AstreaToplevelSnapshot) -> Self {
        Self {
            title: snapshot.title.clone(),
            app_id: snapshot.app_id.clone(),
            states: snapshot.states,
            parent: None,
        }
    }
}

#[derive(Debug)]
pub(in crate::compositor) struct WlrToplevelManagerBinding {
    manager: zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1,
    client_id: ClientId,
    handles: BTreeMap<
        WindowId,
        (
            zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1,
            PublishedToplevel,
        ),
    >,
}

#[derive(Debug)]
pub struct WlrToplevelHandleData {
    window_id: WindowId,
}

fn wire_states(states: AstreaToplevelStates, version: u32) -> Vec<u8> {
    use zwlr_foreign_toplevel_handle_v1::State;
    [
        (AstreaToplevelStates::MAXIMIZED, State::Maximized),
        (AstreaToplevelStates::MINIMIZED, State::Minimized),
        (AstreaToplevelStates::ACTIVE, State::Activated),
        (AstreaToplevelStates::FULLSCREEN, State::Fullscreen),
    ]
    .into_iter()
    .filter(|(flag, _)| {
        states.contains(*flag) && (*flag != AstreaToplevelStates::FULLSCREEN || version >= 2)
    })
    .flat_map(|(_, state)| (state as u32).to_ne_bytes())
    .collect()
}

fn send_published(
    handle: &zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1,
    previous: Option<&PublishedToplevel>,
    next: &PublishedToplevel,
) {
    if previous.is_none_or(|previous| previous.title != next.title) {
        handle.title(next.title.clone());
    }
    if previous.is_none_or(|previous| previous.app_id != next.app_id) {
        handle.app_id(next.app_id.clone());
    }
    if previous.is_none_or(|previous| previous.states != next.states) {
        handle.state(wire_states(next.states, handle.version()));
    }

}

impl GlobalDispatch<zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1, ()>
    for CompositorState
{
    fn bind(
        state: &mut Self,
        handle: &DisplayHandle,
        client: &Client,
        resource: New<zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        let mut binding = WlrToplevelManagerBinding {
            manager,
            client_id: client.id(),
            handles: BTreeMap::new(),
        };
        if let Ok(collection) = state.collect_astrea_toplevels() {
            state.sync_wlr_toplevel_binding(handle, client, &mut binding, &collection.snapshots);
        }
        state.wlr_toplevel_managers.push(binding);
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        !crate::compositor::security_context::client_is_sandboxed(&client)
    }
}

impl Dispatch<zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1, ()>
    for CompositorState
{
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, zwlr_foreign_toplevel_manager_v1::Request::Stop) {
            state.remove_wlr_toplevel_manager(&resource.id());
            resource.finished();
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        resource: &zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1,
        _data: &(),
    ) {
        state.remove_wlr_toplevel_manager(&resource.id());
    }
}

impl Dispatch<zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1, WlrToplevelHandleData>
    for CompositorState
{
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        data: &WlrToplevelHandleData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        use zwlr_foreign_toplevel_handle_v1::Request;
        let window_id = data.window_id;
        let maximized = || {
            state
                .astrea_toplevel_snapshot(window_id)
                .is_some_and(|snapshot| snapshot.states.contains(AstreaToplevelStates::MAXIMIZED))
        };
        match request {
            Request::Activate { .. } => {
                let _ = state.activate_desktop_window_action(window_id);
            }
            Request::Close => {
                let _ = state.close_desktop_window_outcome(window_id);
            }
            Request::SetMinimized => {
                let _ = state.minimize_desktop_window_outcome(window_id);
            }
            Request::UnsetMinimized => {
                let _ = state.restore_minimized_desktop_window_outcome(window_id);
            }
            Request::SetMaximized if !maximized() => {
                state.toggle_maximize_desktop_window(window_id);
            }
            Request::UnsetMaximized if maximized() => {
                state.toggle_maximize_desktop_window(window_id);
            }
            Request::SetFullscreen { .. } => {
                state.set_foreign_toplevel_fullscreen(window_id, true);
            }
            Request::UnsetFullscreen => {
                state.set_foreign_toplevel_fullscreen(window_id, false);
            }
            Request::SetRectangle { surface, x, y, width, height } => {
                if width < 0 || height < 0 {
                    state.post_protocol_error(client, resource,
                        zwlr_foreign_toplevel_handle_v1::Error::InvalidRectangle,
                        "negative toplevel rectangle dimensions");
                    return;
                }
                if width == 0 && height == 0 {
                    state.clear_wlr_minimize_hint(window_id, &resource.id());
                } else if width > 0 && height > 0
                    && width as u32 <= super::toplevel_publication::MAX_MINIMIZE_ANCHOR_DIMENSION
                    && height as u32 <= super::toplevel_publication::MAX_MINIMIZE_ANCHOR_DIMENSION
                    && state.window(window_id).is_some()
                {
                    state.wlr_minimize_hints.insert(window_id, WlrMinimizeHint {
                        owner: resource.id(), surface: surface.downgrade(),
                        x, y, width, height,
                    });
                }
            }
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _: ClientId,
        resource: &zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1,
        data: &WlrToplevelHandleData,
    ) {
        state.clear_wlr_minimize_hint(data.window_id, &resource.id());
    }
}

#[derive(Debug)]
pub(super) struct WlrMinimizeHint {
    owner: ObjectId,
    surface: wayland_server::Weak<wl_surface::WlSurface>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl CompositorState {
    fn clear_wlr_minimize_hint(&mut self, window_id: WindowId, owner: &ObjectId) {
        if self.wlr_minimize_hints.get(&window_id).is_some_and(|hint| &hint.owner == owner) {
            self.wlr_minimize_hints.remove(&window_id);
        }
    }

    pub(in crate::compositor) fn wlr_minimize_anchor(&self, window_id: WindowId)
        -> Option<crate::presentation_animation::PresentationRect>
    {
        let hint = self.wlr_minimize_hints.get(&window_id)?;
        let surface = hint.surface.upgrade().ok()?;
        let surface_id = compositor_surface_id(&surface);
        let index = self.active_scene_surfaces().iter().position(|s| s.surface_id == surface_id)?;
        let (x, y) = *self.active_scene_surface_origins().get(index)?;
        crate::presentation_animation::PresentationRect::new(
            f64::from(x) + f64::from(hint.x),
            f64::from(y) + f64::from(hint.y),
            f64::from(hint.width), f64::from(hint.height),
        )
    }

    fn sync_wlr_toplevel_binding(
        &self,
        display: &DisplayHandle,
        client: &Client,
        binding: &mut WlrToplevelManagerBinding,
        snapshots: &BTreeMap<WindowId, AstreaToplevelSnapshot>,
    ) {
        binding.handles.retain(|window_id, (handle, _)| {
            let keep = snapshots.contains_key(window_id);
            if !keep && handle.is_alive() {
                handle.closed();
            }
            keep
        });
        let mut changed = std::collections::BTreeSet::new();
        for (window_id, snapshot) in snapshots {
            if let Some((handle, previous)) = binding.handles.get_mut(window_id) {
                if previous.title != snapshot.title
                    || previous.app_id != snapshot.app_id
                    || previous.states != snapshot.states
                {
                    let mut next = PublishedToplevel::from_snapshot(snapshot);
                    next.parent = previous.parent;
                    if handle.is_alive() {
                        send_published(handle, Some(previous), &next);
                        changed.insert(*window_id);
                    }
                    *previous = next;
                }
                continue;
            }
            let next = PublishedToplevel::from_snapshot(snapshot);
            let Ok(handle) = client
                .create_resource::<
                    zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1,
                    WlrToplevelHandleData,
                    CompositorState,
                >(
                    display,
                    binding.manager.version(),
                    WlrToplevelHandleData {
                        window_id: *window_id,
                    },
                )
            else {
                continue;
            };
            binding.manager.toplevel(&handle);
            for output in self.output_resources.iter().filter(|output| {
                output.client_id == binding.client_id && output.resource.is_alive()
            }) {
                handle.output_enter(&output.resource);
            }
            send_published(&handle, None, &next);
            binding.handles.insert(*window_id, (handle, next));
            changed.insert(*window_id);
        }
        // Publish relations after creating every handle: a parent can be
        // announced after its child, and all events use this manager's objects.
        if binding.manager.version() >= HANDLE_PARENT_SINCE {
            for window_id in snapshots.keys() {
                let parent = self.window(*window_id)
                    .and_then(|window| window.relationships.parent.or(window.relationships.transient_for))
                    .filter(|id| snapshots.contains_key(id));
                let parent_handle = parent.and_then(|id| binding.handles.get(&id))
                    .filter(|(handle, _)| handle.is_alive())
                    .map(|(handle, _)| handle.clone());
                if let Some((handle, previous)) = binding.handles.get_mut(window_id)
                    && handle.is_alive() && previous.parent != parent {
                    handle.parent(parent_handle.as_ref());
                    previous.parent = parent;
                    changed.insert(*window_id);
                }
            }
        }
        for window_id in changed {
            if let Some((handle, _)) = binding.handles.get(&window_id) && handle.is_alive() {
                handle.done();
            }
        }
    }

    /// Bring every bound manager up to date with the current toplevel set.
    pub(in crate::compositor) fn sync_wlr_foreign_toplevels(
        &mut self,
        display: &DisplayHandle,
        snapshots: &BTreeMap<WindowId, AstreaToplevelSnapshot>,
    ) {
        if self.wlr_toplevel_managers.is_empty() {
            return;
        }
        let mut managers = std::mem::take(&mut self.wlr_toplevel_managers);
        managers.retain(|binding| binding.manager.is_alive());
        for binding in &mut managers {
            let Some(client) = binding.manager.client() else {
                continue;
            };
            self.sync_wlr_toplevel_binding(display, &client, binding, snapshots);
        }
        self.wlr_toplevel_managers = managers;
    }

    fn remove_wlr_toplevel_manager(&mut self, manager_id: &ObjectId) {
        self.wlr_toplevel_managers
            .retain(|binding| binding.manager.id() != *manager_id);
    }
}
