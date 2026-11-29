use super::super::*;
use wayland_protocols::wp::alpha_modifier::v1::server::{
    wp_alpha_modifier_v1 as manager, wp_alpha_modifier_surface_v1 as modifier,
};

#[derive(Debug)]
pub(super) struct AlphaModifierData {
    surface: wayland_server::Weak<wl_surface::WlSurface>,
}

impl GlobalDispatch<manager::WpAlphaModifierV1, ()> for CompositorState {
    fn bind(_: &mut Self, _: &DisplayHandle, _: &Client,
        resource: New<manager::WpAlphaModifierV1>, _: &(), init: &mut DataInit<'_, Self>) {
        init.init(resource, ());
    }
}

impl Dispatch<manager::WpAlphaModifierV1, ()> for CompositorState {
    fn request(state: &mut Self, client: &Client, resource: &manager::WpAlphaModifierV1,
        request: manager::Request, _: &(), _: &DisplayHandle, init: &mut DataInit<'_, Self>) {
        if let manager::Request::GetSurface { id, surface } = request {
            let modifier = init.init(id, AlphaModifierData { surface: surface.downgrade() });
            let Some(data) = surface.data::<SurfaceData>() else { return };
            let mut alpha = data.alpha_modifier.lock().unwrap_or_else(|e| e.into_inner());
            if alpha.owner.is_some() {
                state.post_protocol_error(client, resource, manager::Error::AlreadyConstructed,
                    "surface already has an alpha modifier");
                return;
            }
            alpha.owner = Some(modifier.id());
        }
    }
}

impl Dispatch<modifier::WpAlphaModifierSurfaceV1, AlphaModifierData> for CompositorState {
    fn request(state: &mut Self, client: &Client, resource: &modifier::WpAlphaModifierSurfaceV1,
        request: modifier::Request, data: &AlphaModifierData, _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
        let Some(surface) = data.surface.upgrade().ok().filter(Resource::is_alive) else {
            state.post_protocol_error(client, resource, modifier::Error::NoSurface, "alpha modifier surface destroyed");
            return;
        };
        let Some(surface_data) = surface.data::<SurfaceData>() else { return };
        let mut alpha = surface_data.alpha_modifier.lock().unwrap_or_else(|e| e.into_inner());
        if alpha.owner.as_ref() != Some(&resource.id()) { return; }
        match request {
            modifier::Request::SetMultiplier { factor } => alpha.pending = Some(factor),
            modifier::Request::Destroy => {
                alpha.owner = None;
                alpha.pending = Some(u32::MAX);
            }
            _ => {}
        }
    }

    fn destroyed(_: &mut Self, _: ClientId, resource: &modifier::WpAlphaModifierSurfaceV1,
        data: &AlphaModifierData) {
        if let Ok(surface) = data.surface.upgrade()
            && let Some(surface_data) = surface.data::<SurfaceData>() {
            let mut alpha = surface_data.alpha_modifier.lock().unwrap_or_else(|e| e.into_inner());
            if alpha.owner.as_ref() == Some(&resource.id()) {
                alpha.owner = None;
                alpha.pending = Some(u32::MAX);
            }
        }
    }
}
