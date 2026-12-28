use crate::astrea_outside_press::server::{
    astrea_outside_press_manager_v1, astrea_outside_press_watch_v1,
};

use super::super::*;

impl GlobalDispatch<astrea_outside_press_manager_v1::AstreaOutsidePressManagerV1, ()>
    for CompositorState
{
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<astrea_outside_press_manager_v1::AstreaOutsidePressManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        !crate::compositor::security_context::client_is_sandboxed(&client)
    }
}

impl Dispatch<astrea_outside_press_manager_v1::AstreaOutsidePressManagerV1, ()>
    for CompositorState
{
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &astrea_outside_press_manager_v1::AstreaOutsidePressManagerV1,
        request: astrea_outside_press_manager_v1::Request,
        _data: &(),
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            astrea_outside_press_manager_v1::Request::Destroy => {}
            astrea_outside_press_manager_v1::Request::GetWatch { id } => {
                let watch = data_init.init(id, ());
                // An unauthorized client gets a watch that never fires rather
                // than a protocol error: it shares this connection with the
                // shell's windows.
                if state.astrea_shell_process_allowed(client, dhandle) {
                    watch.ready();
                    state.add_outside_press_watch(watch);
                }
            }
        }
    }
}

impl Dispatch<astrea_outside_press_watch_v1::AstreaOutsidePressWatchV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &astrea_outside_press_watch_v1::AstreaOutsidePressWatchV1,
        request: astrea_outside_press_watch_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            astrea_outside_press_watch_v1::Request::Destroy => {
                state.remove_outside_press_watch(resource);
            }
            astrea_outside_press_watch_v1::Request::AddSurface { surface } => {
                state.add_outside_press_surface(resource, surface);
            }
            astrea_outside_press_watch_v1::Request::Clear => {
                state.clear_outside_press_surfaces(resource);
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: wayland_server::backend::ClientId,
        resource: &astrea_outside_press_watch_v1::AstreaOutsidePressWatchV1,
        _data: &(),
    ) {
        state.remove_outside_press_watch(resource);
    }
}
