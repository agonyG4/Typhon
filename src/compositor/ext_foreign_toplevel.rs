//! `ext_foreign_toplevel_list_v1`: a read-only toplevel list mirrored from
//! the Astrea toplevel snapshots, like the wlr manager. Handles carry a
//! per-window identifier that is never reused and feed
//! `ext_foreign_toplevel_image_capture_source_manager_v1`.

use std::collections::BTreeMap;

use wayland_protocols::ext::foreign_toplevel_list::v1::server::{
    ext_foreign_toplevel_handle_v1, ext_foreign_toplevel_list_v1,
};
use wayland_server::backend::ObjectId;

use super::toplevel_publication::AstreaToplevelSnapshot;
use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PublishedToplevel {
    title: String,
    app_id: String,
}

#[derive(Debug)]
pub(in crate::compositor) struct ExtToplevelListBinding {
    list: ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1,
    handles: BTreeMap<
        WindowId,
        (
            ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
            PublishedToplevel,
        ),
    >,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::compositor) struct ExtToplevelHandleData {
    pub(in crate::compositor) window_id: WindowId,
}

#[derive(Debug, Default)]
pub(in crate::compositor) struct ExtToplevelIdentifiers {
    next: u64,
    by_window: HashMap<WindowId, String>,
}

impl ExtToplevelIdentifiers {
    pub(in crate::compositor) fn identifier(&mut self, window_id: WindowId) -> String {
        if let Some(identifier) = self.by_window.get(&window_id) {
            return identifier.clone();
        }
        self.next += 1;
        // A process-unique prefix keeps identifiers distinct across
        // compositor restarts within one boot as well.
        let identifier = format!("typhon-{}-{}", std::process::id(), self.next);
        self.by_window.insert(window_id, identifier.clone());
        identifier
    }

    fn retain(&mut self, live: &BTreeMap<WindowId, AstreaToplevelSnapshot>) {
        self.by_window
            .retain(|window_id, _| live.contains_key(window_id));
    }
}

impl GlobalDispatch<ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1, ()>
    for CompositorState
{
    fn bind(
        state: &mut Self,
        handle: &DisplayHandle,
        client: &Client,
        resource: New<ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let list = data_init.init(resource, ());
        let mut binding = ExtToplevelListBinding {
            list,
            handles: BTreeMap::new(),
        };
        if let Ok(collection) = state.collect_astrea_toplevels() {
            state.sync_ext_toplevel_binding(handle, client, &mut binding, &collection.snapshots);
        }
        state.ext_toplevel_lists.push(binding);
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        !crate::compositor::security_context::client_is_sandboxed(&client)
    }
}

impl Dispatch<ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1,
        request: ext_foreign_toplevel_list_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, ext_foreign_toplevel_list_v1::Request::Stop) {
            state.remove_ext_toplevel_list(&resource.id());
            resource.finished();
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        resource: &ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1,
        _data: &(),
    ) {
        state.remove_ext_toplevel_list(&resource.id());
    }
}

// A destroyed handle keeps its slot (dead) so the toplevel is never
// re-announced to that client.
impl Dispatch<ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1, ExtToplevelHandleData>
    for CompositorState
{
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
        _request: ext_foreign_toplevel_handle_v1::Request,
        _data: &ExtToplevelHandleData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

fn send_published(
    handle: &ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
    previous: Option<&PublishedToplevel>,
    next: &PublishedToplevel,
) {
    if previous.is_none_or(|previous| previous.title != next.title) {
        handle.title(next.title.clone());
    }
    if previous.is_none_or(|previous| previous.app_id != next.app_id) {
        handle.app_id(next.app_id.clone());
    }
    handle.done();
}

impl CompositorState {
    fn sync_ext_toplevel_binding(
        &mut self,
        display: &DisplayHandle,
        client: &Client,
        binding: &mut ExtToplevelListBinding,
        snapshots: &BTreeMap<WindowId, AstreaToplevelSnapshot>,
    ) {
        binding.handles.retain(|window_id, (handle, _)| {
            let keep = snapshots.contains_key(window_id);
            if !keep && handle.is_alive() {
                handle.closed();
            }
            keep
        });
        for (window_id, snapshot) in snapshots {
            if let Some((handle, previous)) = binding.handles.get_mut(window_id) {
                if handle.is_alive()
                    && (previous.title != snapshot.title || previous.app_id != snapshot.app_id)
                {
                    let next = PublishedToplevel {
                        title: snapshot.title.clone(),
                        app_id: snapshot.app_id.clone(),
                    };
                    send_published(handle, Some(previous), &next);
                    *previous = next;
                }
                continue;
            }
            let next = PublishedToplevel {
                title: snapshot.title.clone(),
                app_id: snapshot.app_id.clone(),
            };
            let Ok(handle) = client
                .create_resource::<
                    ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
                    ExtToplevelHandleData,
                    CompositorState,
                >(
                    display,
                    binding.list.version(),
                    ExtToplevelHandleData {
                        window_id: *window_id,
                    },
                )
            else {
                continue;
            };
            binding.list.toplevel(&handle);
            handle.identifier(self.ext_toplevel_identifiers.identifier(*window_id));
            send_published(&handle, None, &next);
            binding.handles.insert(*window_id, (handle, next));
        }
    }

    /// Bring every bound list up to date with the current toplevel set and
    /// stop capture sessions of toplevels that are gone.
    pub(in crate::compositor) fn sync_ext_foreign_toplevels(
        &mut self,
        display: &DisplayHandle,
        snapshots: &BTreeMap<WindowId, AstreaToplevelSnapshot>,
    ) {
        if self.ext_toplevel_lists.is_empty() && !self.has_ext_toplevel_capture_sessions() {
            return;
        }
        let mut lists = std::mem::take(&mut self.ext_toplevel_lists);
        lists.retain(|binding| binding.list.is_alive());
        for binding in &mut lists {
            let Some(client) = binding.list.client() else {
                continue;
            };
            self.sync_ext_toplevel_binding(display, &client, binding, snapshots);
        }
        self.ext_toplevel_lists = lists;
        self.ext_toplevel_identifiers.retain(snapshots);
        self.refresh_ext_toplevel_capture_sessions(snapshots);
    }

    fn remove_ext_toplevel_list(&mut self, list_id: &ObjectId) {
        self.ext_toplevel_lists
            .retain(|binding| binding.list.id() != *list_id);
    }
}
