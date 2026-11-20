use crate::astrea_overview::server::{astrea_overview_manager_v1, astrea_overview_v1};

use super::super::*;

impl GlobalDispatch<astrea_overview_manager_v1::AstreaOverviewManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<astrea_overview_manager_v1::AstreaOverviewManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        !crate::compositor::security_context::client_is_sandboxed(&client)
    }
}

impl Dispatch<astrea_overview_manager_v1::AstreaOverviewManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &astrea_overview_manager_v1::AstreaOverviewManagerV1,
        request: astrea_overview_manager_v1::Request,
        _data: &(),
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            astrea_overview_manager_v1::Request::Destroy => {}
            astrea_overview_manager_v1::Request::GetOverview { id } => {
                let overview = data_init.init(id, ());
                if !state.astrea_shell_client_allowed(client, dhandle) {
                    state.post_protocol_error(
                        client,
                        resource,
                        astrea_overview_manager_v1::Error::Unauthorized,
                        "client is not an authorized Astrea shell client".to_string(),
                    );
                    return;
                }
                state.add_workspace_overview_observer(overview);
            }
        }
    }
}

impl Dispatch<astrea_overview_v1::AstreaOverviewV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &astrea_overview_v1::AstreaOverviewV1,
        request: astrea_overview_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            astrea_overview_v1::Request::Destroy => {
                state.remove_workspace_overview_observer(resource);
            }
            astrea_overview_v1::Request::Toggle { mode } => {
                let mode = match mode.into_result() {
                    Ok(astrea_overview_v1::Mode::Workspaces) => Some(false),
                    Ok(astrea_overview_v1::Mode::Application) => Some(true),
                    _ => None,
                };
                match mode {
                    Some(application) => {
                        state.toggle_workspace_overview(application);
                    }
                    None => {
                        state.dismiss_workspace_overview();
                    }
                }
            }
            astrea_overview_v1::Request::Rename { workspace, name } => {
                state.rename_workspace(workspace, &name);
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: wayland_server::backend::ClientId,
        resource: &astrea_overview_v1::AstreaOverviewV1,
        _data: &(),
    ) {
        state.remove_workspace_overview_observer(resource);
    }
}
