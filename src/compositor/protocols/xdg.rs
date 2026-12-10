use super::super::*;
use crate::compositor::decoration::types::{
    DecorationMode, DecorationObjectGeneration, DecorationPreference,
};

#[derive(Debug, Clone)]
struct XdgToplevelDecorationData {
    surface: wl_surface::WlSurface,
    generation: DecorationObjectGeneration,
}

fn xdg_surface_role_error(error: SurfaceRoleError) -> xdg_surface::Error {
    match error {
        SurfaceRoleError::AlreadyAssigned { .. } | SurfaceRoleError::XdgAssociationExists => {
            xdg_surface::Error::AlreadyConstructed
        }
        SurfaceRoleError::MissingXdgAssociation | SurfaceRoleError::MissingSurface => {
            xdg_surface::Error::NotConstructed
        }
        SurfaceRoleError::MissingParent | SurfaceRoleError::Cycle | SurfaceRoleError::CursorColorContract => {
            xdg_surface::Error::NotConstructed
        }
    }
}

fn log_xdg_reassociation(
    surface_id: u32,
    permanent: PermanentSurfaceRole,
    requested: SurfaceRole,
    result: &'static str,
) {
    if surface_tree_debug_enabled() {
        eprintln!(
            "oblivion-one compositor: xdg_reassociate surface={surface_id} permanent={} requested={} result={result}",
            permanent.label(),
            requested.label(),
        );
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &xdg_wm_base::XdgWmBase,
        request: xdg_wm_base::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_wm_base::Request::CreatePositioner { id } => {
                data_init.init(id, Arc::new(Mutex::new(XdgPositionerState::default())));
            }
            xdg_wm_base::Request::GetXdgSurface { id, surface } => {
                let surface_id = compositor_surface_id(&surface);
                if state
                    .surface_client_ids
                    .get(&surface_id)
                    .is_none_or(|owner| *owner != client.id())
                {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_wm_base::Error::Role,
                        "wl_surface is not owned by the requesting client".to_string(),
                    );
                    return;
                }
                if surface
                    .data::<SurfaceData>()
                    .is_none_or(|data| data.has_pending_buffer())
                    || state.current_surface_buffers.contains_key(&surface_id)
                    || state
                        .renderable_surfaces
                        .iter()
                        .any(|renderable| renderable.surface_id == surface_id)
                {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_wm_base::Error::InvalidSurfaceState,
                        "wl_surface already has pending or committed content".to_string(),
                    );
                    return;
                }
                if state.has_unpublished_surface_work(surface_id) {
                    state
                        .compliance_metrics
                        .note_xdg_reassociation_blocked_stale_unpublished_work();
                    if surface_tree_debug_enabled() {
                        eprintln!(
                            "oblivion-one compositor: xdg_reassociation_blocked_stale_unpublished_work surface={surface_id}"
                        );
                    }
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_wm_base::Error::InvalidSurfaceState,
                        "wl_surface has unpublished work from a destroyed XDG role".to_string(),
                    );
                    return;
                }
                let reservation = match state.reserve_xdg_association(surface_id) {
                    Ok(reservation) => reservation,
                    Err(error) => {
                        state.post_protocol_error(
                            client,
                            resource,
                            xdg_wm_base::Error::Role,
                            error.message(),
                        );
                        return;
                    }
                };
                let xdg_surface = data_init.init(
                    id,
                    XdgSurfaceData {
                        surface,
                        reservation,
                    },
                );
                let previous_resource = state.xdg_surface_resources.insert(surface_id, xdg_surface);
                debug_assert!(
                    previous_resource.is_none(),
                    "xdg surface resource map contained a stale association"
                );
                if previous_resource.is_some() {
                    eprintln!(
                        "oblivion-one compositor: invariant violation: stale xdg surface resource surface={surface_id}"
                    );
                }
                let previous_wm_base = state
                    .xdg_surface_wm_bases
                    .insert(surface_id, resource.clone());
                debug_assert!(
                    previous_wm_base.is_none(),
                    "xdg surface wm-base map contained a stale association"
                );
                if previous_wm_base.is_some() {
                    eprintln!(
                        "oblivion-one compositor: invariant violation: stale xdg wm-base ownership surface={surface_id}"
                    );
                }
                let previous_lifecycle = state
                    .xdg_surface_lifecycles
                    .insert(surface_id, XdgSurfaceLifecycle::default());
                debug_assert!(
                    previous_lifecycle.is_none(),
                    "xdg lifecycle map contained a stale association"
                );
                if previous_lifecycle.is_some() {
                    eprintln!(
                        "oblivion-one compositor: invariant violation: stale xdg lifecycle surface={surface_id}"
                    );
                }
            }
            xdg_wm_base::Request::Destroy => {
                if state
                    .xdg_surface_wm_bases
                    .values()
                    .any(|wm_base| same_wayland_resource(wm_base, resource))
                {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_wm_base::Error::DefunctSurfaces,
                        "xdg_wm_base destroyed while xdg_surfaces remain".to_string(),
                    );
                }
            }
            xdg_wm_base::Request::Pong { .. } => {}
            other => {
                let _ = other;
                state.compliance_metrics.note_unhandled_request(
                    "xdg_wm_base",
                    resource.version(),
                    UnhandledRequestClass::FutureVersionOrGeneratedNonExhaustive,
                );
            }
        }
    }
}

impl Dispatch<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
        request: zxdg_decoration_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zxdg_decoration_manager_v1::Request::GetToplevelDecoration { id, toplevel } => {
                let Some(data) = toplevel.data::<XdgToplevelData>() else {
                    return;
                };
                let surface_id = compositor_surface_id(&data.surface);
                let surface_has_content = data
                    .surface
                    .data::<SurfaceData>()
                    .is_some_and(|surface_data| surface_data.has_pending_buffer())
                    || state.current_surface_buffers.contains_key(&surface_id)
                    || state
                        .renderable_surfaces
                        .iter()
                        .any(|surface| surface.surface_id == surface_id);
                if state.xdg_decoration_resources.contains_key(&surface_id)
                    || state
                        .xdg_decoration_states
                        .get(&surface_id)
                        .and_then(|decoration_state| decoration_state.current_generation())
                        .is_some()
                {
                    state.post_protocol_error(
                        _client,
                        resource,
                        zxdg_toplevel_decoration_v1::Error::AlreadyConstructed,
                        "xdg_toplevel already has a decoration object".to_string(),
                    );
                    return;
                }
                if resource.version() < 2
                    && surface_has_content
                    && compositor_debug_surface_logging_enabled()
                {
                    eprintln!(
                        "oblivion-one compositor: event=xdg_decoration_compat_accept surface={surface_id} version={} reason=late_creation_after_content",
                        resource.version(),
                    );
                }
                let published_baseline = state
                    .window_id_for_surface(surface_id)
                    .map(|window_id| state.effective_window_decoration_mode(window_id))
                    .unwrap_or(DecorationMode::ClientSide);
                let generation = if let Some(decoration_state) =
                    state.xdg_decoration_states.get_mut(&surface_id)
                {
                    decoration_state.recreate_object_with_published_mode(published_baseline)
                } else {
                    let decoration_state =
                        WindowDecorationState::with_published_mode(published_baseline);
                    let generation = decoration_state
                        .current_generation()
                        .expect("new decoration state has an object generation");
                    state
                        .xdg_decoration_states
                        .insert(surface_id, decoration_state);
                    generation
                };
                let decoration = data_init.init(
                    id,
                    XdgToplevelDecorationData {
                        surface: data.surface.clone(),
                        generation,
                    },
                );
                state
                    .xdg_decoration_resources
                    .insert(surface_id, decoration.clone());
                if compositor_debug_surface_logging_enabled() {
                    eprintln!(
                        "oblivion-one compositor: event=xdg_decoration_create surface={surface_id} generation={} version={}",
                        generation.0,
                        resource.version(),
                    );
                }
                state.configure_xdg_surface_for_decoration(surface_id);
            }
            zxdg_decoration_manager_v1::Request::Destroy => {}
            other => {
                let _ = other;
                state.compliance_metrics.note_unhandled_request(
                    "zxdg_decoration_manager_v1",
                    resource.version(),
                    UnhandledRequestClass::FutureVersionOrGeneratedNonExhaustive,
                );
            }
        }
    }
}

impl Dispatch<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, XdgToplevelDecorationData>
    for CompositorState
{
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
        request: zxdg_toplevel_decoration_v1::Request,
        data: &XdgToplevelDecorationData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zxdg_toplevel_decoration_v1::Request::SetMode { mode } => {
                let preference = match mode {
                    WEnum::Value(zxdg_toplevel_decoration_v1::Mode::ClientSide) => {
                        DecorationPreference::ClientSide
                    }
                    WEnum::Value(zxdg_toplevel_decoration_v1::Mode::ServerSide) => {
                        DecorationPreference::ServerSide
                    }
                    WEnum::Value(_) => {
                        state.post_protocol_error(
                            client,
                            resource,
                            zxdg_toplevel_decoration_v1::Error::InvalidMode,
                            "invalid xdg decoration mode".to_string(),
                        );
                        return;
                    }
                    WEnum::Unknown(_) => {
                        state.post_protocol_error(
                            client,
                            resource,
                            zxdg_toplevel_decoration_v1::Error::InvalidMode,
                            "invalid xdg decoration mode".to_string(),
                        );
                        return;
                    }
                };
                let surface_id = compositor_surface_id(&data.surface);
                if compositor_debug_surface_logging_enabled() {
                    eprintln!(
                        "oblivion-one compositor: event=xdg_decoration_set_mode surface={surface_id} generation={} preference={preference:?}",
                        data.generation.0,
                    );
                }
                let resource_matches = state
                    .xdg_decoration_resources
                    .get(&surface_id)
                    .and_then(|resource| resource.data::<XdgToplevelDecorationData>())
                    .is_some_and(|current| current.generation == data.generation);
                let changed = resource_matches
                    && state
                        .xdg_decoration_states
                        .get_mut(&surface_id)
                        .is_some_and(|decoration_state| {
                            decoration_state
                                .set_preference_for_generation(data.generation, preference)
                        });
                if changed {
                    state.configure_xdg_surface_for_decoration(surface_id);
                } else if !resource_matches && compositor_debug_surface_logging_enabled() {
                    eprintln!(
                        "oblivion-one compositor: event=xdg_decoration_stale_request surface={surface_id} generation={} request=set_mode",
                        data.generation.0,
                    );
                }
            }
            zxdg_toplevel_decoration_v1::Request::UnsetMode => {
                let surface_id = compositor_surface_id(&data.surface);
                if compositor_debug_surface_logging_enabled() {
                    eprintln!(
                        "oblivion-one compositor: event=xdg_decoration_unset_mode surface={surface_id} generation={}",
                        data.generation.0,
                    );
                }
                let resource_matches = state
                    .xdg_decoration_resources
                    .get(&surface_id)
                    .and_then(|resource| resource.data::<XdgToplevelDecorationData>())
                    .is_some_and(|current| current.generation == data.generation);
                let changed = resource_matches
                    && state
                        .xdg_decoration_states
                        .get_mut(&surface_id)
                        .is_some_and(|decoration_state| {
                            decoration_state.set_preference_for_generation(
                                data.generation,
                                DecorationPreference::Unset,
                            )
                        });
                if changed {
                    state.configure_xdg_surface_for_decoration(surface_id);
                } else if !resource_matches && compositor_debug_surface_logging_enabled() {
                    eprintln!(
                        "oblivion-one compositor: event=xdg_decoration_stale_request surface={surface_id} generation={} request=unset_mode",
                        data.generation.0,
                    );
                }
            }
            zxdg_toplevel_decoration_v1::Request::Destroy => {
                let surface_id = compositor_surface_id(&data.surface);
                let resource_matches = state
                    .xdg_decoration_resources
                    .get(&surface_id)
                    .and_then(|resource| resource.data::<XdgToplevelDecorationData>())
                    .is_some_and(|current| current.generation == data.generation);
                let destroyed = resource_matches
                    && state
                        .xdg_decoration_states
                        .get_mut(&surface_id)
                        .is_some_and(|decoration_state| {
                            decoration_state.destroy_object(data.generation)
                        });
                if destroyed {
                    state.xdg_decoration_resources.remove(&surface_id);
                }
                if compositor_debug_surface_logging_enabled() {
                    if !destroyed {
                        eprintln!(
                            "oblivion-one compositor: event=xdg_decoration_stale_request surface={surface_id} generation={} request=destroy",
                            data.generation.0,
                        );
                    }
                    eprintln!(
                        "oblivion-one compositor: event=xdg_decoration_destroy surface={surface_id} generation={} pending_commit={} accepted={destroyed}",
                        data.generation.0, destroyed,
                    );
                }
            }
            other => {
                let _ = other;
                state.compliance_metrics.note_unhandled_request(
                    "zxdg_toplevel_decoration_v1",
                    resource.version(),
                    UnhandledRequestClass::FutureVersionOrGeneratedNonExhaustive,
                );
            }
        }
    }
}

impl Dispatch<xdg_positioner::XdgPositioner, Arc<Mutex<XdgPositionerState>>> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &xdg_positioner::XdgPositioner,
        request: xdg_positioner::Request,
        data: &Arc<Mutex<XdgPositionerState>>,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let Ok(mut positioner) = data.lock() else {
            return;
        };
        match request {
            xdg_positioner::Request::SetSize { width, height } => {
                if width <= 0 || height <= 0 {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_positioner::Error::InvalidInput,
                        "xdg_positioner size must be positive".to_string(),
                    );
                    return;
                }
                positioner.width = width;
                positioner.height = height;
            }
            xdg_positioner::Request::SetAnchorRect {
                x,
                y,
                width,
                height,
            } => {
                if width < 0 || height < 0 {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_positioner::Error::InvalidInput,
                        "xdg_positioner anchor rectangle size cannot be negative".to_string(),
                    );
                    return;
                }
                positioner.anchor_rect = PopupAnchorRect {
                    x,
                    y,
                    width,
                    height,
                };
            }
            xdg_positioner::Request::SetOffset { x, y } => {
                positioner.offset_x = x;
                positioner.offset_y = y;
            }
            xdg_positioner::Request::SetAnchor { anchor } => match anchor {
                WEnum::Value(anchor) => positioner.anchor = PopupEdges::from_anchor(anchor),
                WEnum::Unknown(_) => {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_positioner::Error::InvalidInput,
                        "xdg_positioner anchor is invalid".to_string(),
                    );
                }
            },
            xdg_positioner::Request::SetGravity { gravity } => match gravity {
                WEnum::Value(gravity) => positioner.gravity = PopupEdges::from_gravity(gravity),
                WEnum::Unknown(_) => {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_positioner::Error::InvalidInput,
                        "xdg_positioner gravity is invalid".to_string(),
                    );
                }
            },
            xdg_positioner::Request::SetConstraintAdjustment {
                constraint_adjustment,
            } => match constraint_adjustment {
                WEnum::Value(constraint_adjustment) => {
                    positioner.constraint_adjustment =
                        PopupConstraintAdjustment::from_xdg(constraint_adjustment);
                }
                WEnum::Unknown(_) => {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_positioner::Error::InvalidInput,
                        "xdg_positioner constraint adjustment is invalid".to_string(),
                    );
                }
            },
            xdg_positioner::Request::SetParentSize {
                parent_width,
                parent_height,
            } => {
                if parent_width < 0 || parent_height < 0 {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_positioner::Error::InvalidInput,
                        "xdg_positioner parent size cannot be negative".to_string(),
                    );
                    return;
                }
                positioner.parent_size = Some((parent_width, parent_height));
            }
            xdg_positioner::Request::SetReactive => {
                positioner.reactive = true;
            }
            xdg_positioner::Request::SetParentConfigure { serial } => {
                positioner.parent_configure = Some(serial);
            }
            xdg_positioner::Request::Destroy => {}
            other => {
                let _ = other;
                state.compliance_metrics.note_unhandled_request(
                    "xdg_positioner",
                    resource.version(),
                    UnhandledRequestClass::FutureVersionOrGeneratedNonExhaustive,
                );
            }
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, XdgSurfaceData> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &xdg_surface::XdgSurface,
        request: xdg_surface::Request,
        data: &XdgSurfaceData,
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let surface_id = compositor_surface_id(&data.surface);
        if !state
            .xdg_surface_resources
            .get(&surface_id)
            .is_some_and(|current| same_wayland_resource(current, resource))
        {
            if matches!(&request, xdg_surface::Request::Destroy) {
                state.xdg_surface_wm_bases.remove(&surface_id);
            }
            return;
        }
        if !matches!(
            &request,
            xdg_surface::Request::GetToplevel { .. }
                | xdg_surface::Request::GetPopup { .. }
                | xdg_surface::Request::Destroy
        ) && !state.xdg_surface_is_constructed(surface_id)
        {
            state.post_protocol_error(
                client,
                resource,
                xdg_surface::Error::NotConstructed,
                "xdg_surface request requires a constructed role".to_string(),
            );
            return;
        }
        match request {
            xdg_surface::Request::GetToplevel { id } => {
                if let Err(error) = state.construct_xdg_role(surface_id, SurfaceRole::XdgToplevel) {
                    if state.is_dormant_xdg_cross_role_request(surface_id, SurfaceRole::XdgToplevel)
                    {
                        state
                            .compliance_metrics
                            .note_xdg_cross_role_reassociation_rejection();
                        if let Some(permanent) = state.permanent_surface_role(surface_id) {
                            log_xdg_reassociation(
                                surface_id,
                                permanent,
                                SurfaceRole::XdgToplevel,
                                "rejected",
                            );
                        }
                    }
                    let code = xdg_surface_role_error(error);
                    state.post_protocol_error(client, resource, code, error.message());
                    return;
                }
                if let Some(lifecycle) = state.xdg_surface_lifecycle_mut(surface_id) {
                    let _ = lifecycle.construct_toplevel();
                }
                let toplevel = data_init.init(
                    id,
                    XdgToplevelData {
                        surface: data.surface.clone(),
                    },
                );
                state.note_xdg_toplevel_created("unknown");
                state.register_toplevel_surface(
                    data.surface.clone(),
                    resource.clone(),
                    toplevel.clone(),
                    client
                        .get_credentials(dhandle)
                        .ok()
                        .and_then(|credentials| u32::try_from(credentials.pid).ok())
                        .filter(|pid| *pid != 0),
                );
                state.adopt_current_surface_content_for_role(surface_id);
                if let XdgAssociationReservation::Reassociation { permanent_role } =
                    data.reservation
                {
                    state.compliance_metrics.note_xdg_same_role_reassociation();
                    log_xdg_reassociation(
                        surface_id,
                        permanent_role,
                        SurfaceRole::XdgToplevel,
                        "accepted",
                    );
                }
            }
            xdg_surface::Request::GetPopup {
                id,
                parent,
                positioner,
            } => {
                let Some(positioner_data) = positioner.data::<Arc<Mutex<XdgPositionerState>>>()
                else {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_wm_base::Error::InvalidPositioner,
                        "xdg_popup positioner object is invalid".to_string(),
                    );
                    return;
                };
                let Some(positioner_state) = positioner_data.lock().ok().map(|state| *state) else {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_wm_base::Error::InvalidPositioner,
                        "xdg_popup positioner state is unavailable".to_string(),
                    );
                    return;
                };
                if positioner_state.width <= 0
                    || positioner_state.height <= 0
                    || positioner_state.anchor_rect.width <= 0
                    || positioner_state.anchor_rect.height <= 0
                {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_wm_base::Error::InvalidPositioner,
                        "xdg_popup positioner is incomplete".to_string(),
                    );
                    return;
                }
                let parent_surface = match parent {
                    Some(parent) => {
                        let Some(parent_data) = parent.data::<XdgSurfaceData>() else {
                            state.post_protocol_error(
                                client,
                                resource,
                                xdg_wm_base::Error::InvalidPopupParent,
                                "xdg_popup parent is not an xdg_surface".to_string(),
                            );
                            return;
                        };
                        let parent_surface_id = compositor_surface_id(&parent_data.surface);
                        let same_client = state.surface_client_ids.get(&surface_id)
                            == state.surface_client_ids.get(&parent_surface_id);
                        if !same_client
                            || parent_surface_id == surface_id
                            || (!state.toplevel_surfaces.contains_key(&parent_surface_id)
                                && !state.popup_surfaces.contains_key(&parent_surface_id))
                        {
                            state.post_protocol_error(
                                client,
                                resource,
                                xdg_wm_base::Error::InvalidPopupParent,
                                "xdg_popup parent is invalid".to_string(),
                            );
                            return;
                        }
                        Some(parent_data.surface.clone())
                    }
                    None => None,
                };
                if let Err(error) = state.construct_xdg_role(surface_id, SurfaceRole::XdgPopup) {
                    if state.is_dormant_xdg_cross_role_request(surface_id, SurfaceRole::XdgPopup) {
                        state
                            .compliance_metrics
                            .note_xdg_cross_role_reassociation_rejection();
                        if let Some(permanent) = state.permanent_surface_role(surface_id) {
                            log_xdg_reassociation(
                                surface_id,
                                permanent,
                                SurfaceRole::XdgPopup,
                                "rejected",
                            );
                        }
                    }
                    let code = xdg_surface_role_error(error);
                    state.post_protocol_error(client, resource, code, error.message());
                    return;
                }
                if let Some(lifecycle) = state.xdg_surface_lifecycle_mut(surface_id) {
                    let _ = lifecycle.construct_popup();
                }
                let popup = data_init.init(
                    id,
                    XdgPopupData {
                        surface: data.surface.clone(),
                    },
                );
                state.register_popup_surface(
                    data.surface.clone(),
                    parent_surface,
                    resource.clone(),
                    popup,
                    positioner_state,
                );
                state.adopt_current_surface_content_for_role(surface_id);
                if let XdgAssociationReservation::Reassociation { permanent_role } =
                    data.reservation
                {
                    state.compliance_metrics.note_xdg_same_role_reassociation();
                    log_xdg_reassociation(
                        surface_id,
                        permanent_role,
                        SurfaceRole::XdgPopup,
                        "accepted",
                    );
                }
            }
            xdg_surface::Request::SetWindowGeometry {
                x,
                y,
                width,
                height,
            } => {
                let surface_id = compositor_surface_id(&data.surface);
                if width <= 0 || height <= 0 {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_surface::Error::InvalidSize,
                        "xdg_surface window geometry must be positive".to_string(),
                    );
                    return;
                }
                state
                    .pending_xdg_window_geometry_requests
                    .insert(surface_id, XdgWindowGeometry::new(x, y, width, height));
            }
            xdg_surface::Request::AckConfigure { serial } => {
                let surface_id = compositor_surface_id(&data.surface);
                let acknowledgement = state.acknowledge_xdg_configure(surface_id, serial);
                let acknowledged = acknowledgement.is_some();
                if crate::compositor::fullscreen::fullscreen_trace_enabled() {
                    eprintln!(
                        "oblivion-one fullscreen: event=xdg_configure_acked root_surface_id={surface_id} serial={serial} accepted={acknowledged}"
                    );
                }
                if acknowledged && compositor_debug_surface_logging_enabled() {
                    let decoration = state
                        .xdg_surface_lifecycle(surface_id)
                        .and_then(|lifecycle| lifecycle.last_acked_decoration);
                    match decoration {
                        Some(decoration) => eprintln!(
                            "oblivion-one compositor: event=xdg_decoration_ack surface={surface_id} serial={serial} generation={} mode={:?}",
                            decoration.generation.0, decoration.mode,
                        ),
                        None => eprintln!(
                            "oblivion-one compositor: event=xdg_decoration_ack surface={surface_id} serial={serial} generation=none"
                        ),
                    }
                }
                if !acknowledged {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_surface::Error::InvalidSerial,
                        "xdg_surface acknowledged an unknown or already consumed configure"
                            .to_string(),
                    );
                    return;
                }
                if let Some(acknowledgement) = acknowledgement {
                    let mode_transition_acked = state
                        .toplevel_visual_geometries
                        .get(&surface_id)
                        .and_then(|visual| visual.xdg_mode_transition_fence)
                        .is_some_and(|fence| {
                            acknowledgement.consumed_configure(fence.configure_serial)
                        });
                    // A configure acked during an interactive resize: Firefox
                    // commits its desynchronized page for the new size before
                    // the resized toplevel. Holding the page until the root
                    // commits lands both in one frame instead of showing the
                    // new page in the old frame (or the reverse) for a
                    // refresh, which KDE shows too.
                    let resize_acked = state.interactive_resize_root() == Some(surface_id);
                    state.ack_xdg_surface_configure(surface_id, acknowledgement);
                    if mode_transition_acked || resize_acked {
                        state.hold_subsurfaces_until_root_commit(surface_id);
                    }
                }
            }
            xdg_surface::Request::Destroy => {
                let surface_id = compositor_surface_id(&data.surface);
                if !state.validate_surface_destroy(surface_id) {
                    state.record_lifecycle_compatibility_recovery(
                        client.id(),
                        resource.id().protocol_id(),
                        "xdg_surface",
                        Some(surface_id),
                        LifecycleCompatibilityViolation::XdgSurfaceDestroyedWithLiveRole,
                        LifecycleCompatibilityAction::CanonicalXdgRoleTeardown,
                    );
                }
                state.unregister_xdg_surface_role(surface_id);
            }
            other => {
                let _ = other;
                state.compliance_metrics.note_unhandled_request(
                    "xdg_surface",
                    resource.version(),
                    UnhandledRequestClass::FutureVersionOrGeneratedNonExhaustive,
                );
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, XdgToplevelData> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &xdg_toplevel::XdgToplevel,
        request: xdg_toplevel::Request,
        data: &XdgToplevelData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let surface_id = compositor_surface_id(&data.surface);
        if !state
            .toplevel_surfaces
            .get(&surface_id)
            .is_some_and(|current| same_wayland_resource(&current.toplevel, resource))
        {
            return;
        }
        match request {
            xdg_toplevel::Request::SetTitle { title } => {
                let surface_id = compositor_surface_id(&data.surface);
                let window_id = state
                    .toplevel_surfaces
                    .get(&surface_id)
                    .map(|toplevel| toplevel.window_id);
                if let Some(window_id) = window_id
                    && let Some(window) = state.window_mut(window_id)
                    && window.metadata.title.as_deref() != Some(title.as_str())
                {
                    window.metadata.title = Some(title);
                    state.mark_astrea_toplevel_dirty(window_id);
                }
            }
            xdg_toplevel::Request::SetAppId { app_id } => {
                let surface_id = compositor_surface_id(&data.surface);
                let old_decoration = state.game_decoration_snapshot(surface_id);
                let window_id = state
                    .toplevel_surfaces
                    .get(&surface_id)
                    .map(|toplevel| toplevel.window_id);
                if let Some(window_id) = window_id
                    && state.window(window_id).is_some_and(|window| window.metadata.app_id.as_deref() != Some(app_id.as_str()))
                {
                    state.invalidate_vrr_root(surface_id);
                    state.window_mut(window_id).expect("validated window").metadata.app_id = Some(app_id.clone());
                    state.mark_astrea_toplevel_dirty(window_id);
                    state.advance_render_generation(RenderGenerationCause::WindowDecoration);
                }
                state.reconcile_game_decoration(surface_id, old_decoration);
                state.last_app_id = Some(app_id);
            }
            xdg_toplevel::Request::ShowWindowMenu { seat, serial, x, y } => {
                // The XML explicitly gives no guarantee that a window menu
                // will be drawn. Typhon has no compositor-owned menu surface,
                // so this is a validated policy no-op rather than a wildcard
                // that hides a supported request.
                let _ = (seat, serial, x, y);
            }
            xdg_toplevel::Request::Destroy => {
                let surface_id = compositor_surface_id(&data.surface);
                let orphaned_decoration =
                    state
                        .xdg_decoration_resources
                        .get(&surface_id)
                        .and_then(|decoration| {
                            let decoration_data = decoration.data::<XdgToplevelDecorationData>()?;
                            let current_generation = state
                                .xdg_decoration_states
                                .get(&surface_id)?
                                .current_generation()?;
                            (decoration.is_alive()
                                && decoration_data.generation == current_generation)
                                .then(|| decoration.clone())
                        });
                if let Some(decoration) = orphaned_decoration {
                    state.post_protocol_error(
                        client,
                        &decoration,
                        zxdg_toplevel_decoration_v1::Error::Orphaned,
                        "xdg_toplevel destroyed while its decoration object is alive".to_string(),
                    );
                    return;
                }
                state.toplevel_icons.remove_surface(surface_id);
                state.unregister_toplevel_surface(surface_id);
            }
            xdg_toplevel::Request::Move { seat, serial } => {
                if resource_belongs_to_surface_client(&seat, &data.surface) {
                    state.begin_client_window_move(&data.surface, serial);
                }
            }
            xdg_toplevel::Request::Resize {
                seat,
                serial,
                edges,
            } => {
                let Some(edges) = resize_edges_from_xdg(edges) else {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_toplevel::Error::InvalidResizeEdge,
                        "xdg_toplevel resize edge is invalid".to_string(),
                    );
                    return;
                };
                if resource_belongs_to_surface_client(&seat, &data.surface) {
                    state.begin_client_window_resize(&data.surface, serial, edges);
                }
            }
            xdg_toplevel::Request::SetParent { parent } => {
                let surface_id = compositor_surface_id(&data.surface);
                let parent_surface_id = parent
                    .as_ref()
                    .and_then(|parent| parent.data::<XdgToplevelData>())
                    .map(|parent| compositor_surface_id(&parent.surface));
                let valid_parent_client = parent
                    .as_ref()
                    .and_then(|parent| parent.data::<XdgToplevelData>())
                    .is_none_or(|parent| {
                        state.surface_client_ids.get(&surface_id)
                            == state
                                .surface_client_ids
                                .get(&compositor_surface_id(&parent.surface))
                    });
                if !valid_parent_client
                    || (parent.is_some() && parent_surface_id.is_none())
                    || state
                        .set_toplevel_parent(surface_id, parent_surface_id)
                        .is_err()
                {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_toplevel::Error::InvalidParent,
                        "xdg_toplevel parent is invalid".to_string(),
                    );
                }
            }
            xdg_toplevel::Request::SetMaximized => {
                let surface_id = compositor_surface_id(&data.surface);
                if super::super::runtime_files::compositor_debug_surface_logging_enabled() {
                    eprintln!(
                        "oblivion-one compositor: event=xdg_toplevel_request request=set_maximized source=xdg_client root_surface_id={surface_id} client_id={:?}",
                        client.id(),
                    );
                }
                if state
                    .update_fullscreen_return_mode_from_xdg(surface_id, ToplevelMode::Maximized)
                    .is_none()
                {
                    state.set_root_window_mode_from(
                        surface_id,
                        ToplevelMode::Maximized,
                        super::super::state::WindowModeRequestSource::XdgClient,
                    );
                }
            }
            xdg_toplevel::Request::UnsetMaximized => {
                let surface_id = compositor_surface_id(&data.surface);
                if state
                    .update_fullscreen_return_mode_from_xdg(surface_id, ToplevelMode::Normal)
                    .is_none()
                {
                    state.restore_normal_root_window_from(
                        surface_id,
                        super::super::state::WindowModeRequestSource::XdgClient,
                    );
                }
            }
            xdg_toplevel::Request::SetFullscreen { output } => {
                let surface_id = compositor_surface_id(&data.surface);
                if let Some(window) = state.toplevel_window_state_mut(surface_id)
                    && !window.request_client_fullscreen()
                {
                    state.configure_current_toplevel_mode(surface_id);
                    return;
                }
                let old_mode = state
                    .window_id_for_surface(surface_id)
                    .and_then(|window_id| state.window(window_id))
                    .map(|window| window.state.mode())
                    .unwrap_or(ToplevelMode::Normal);
                if crate::compositor::fullscreen::fullscreen_trace_enabled() {
                    let app_id = state
                        .window_id_for_surface(surface_id)
                        .and_then(|window_id| state.window(window_id))
                        .and_then(|window| window.metadata.app_id.as_deref())
                        .unwrap_or("<unknown>");
                    eprintln!(
                        "oblivion-one fullscreen: event=xdg_fullscreen_request surface_id={surface_id} root_surface_id={surface_id} client_id={:?} app_id={app_id:?} requested_output={}",
                        client.id(),
                        output.is_some(),
                    );
                }
                let configured = state.set_root_window_mode_from(
                    surface_id,
                    ToplevelMode::Fullscreen,
                    super::super::state::WindowModeRequestSource::XdgClient,
                );
                if crate::compositor::fullscreen::fullscreen_trace_enabled() {
                    eprintln!(
                        "oblivion-one fullscreen: event=fullscreen_mode_requested root_surface_id={surface_id} old_mode={old_mode:?} new_mode=Fullscreen configure_sent={configured}"
                    );
                }
            }
            xdg_toplevel::Request::UnsetFullscreen => {
                let surface_id = compositor_surface_id(&data.surface);
                if let Some(window) = state.toplevel_window_state_mut(surface_id) {
                    window.clear_client_fullscreen_request();
                }
                if crate::compositor::fullscreen::fullscreen_trace_enabled() {
                    eprintln!(
                        "oblivion-one fullscreen: event=xdg_unset_fullscreen_request surface_id={surface_id} root_surface_id={surface_id} client_id={:?}",
                        client.id(),
                    );
                }
                state.restore_after_fullscreen_root_window_from(
                    surface_id,
                    super::super::state::WindowModeRequestSource::XdgClient,
                );
            }
            xdg_toplevel::Request::SetMinimized => {
                let surface_id = compositor_surface_id(&data.surface);
                // Fullscreen Windows games (Wine/Proton) minimize themselves
                // whenever they lose focus, so a workspace switch made them
                // vanish. Only the focused window may minimize itself.
                let window_id = state
                    .toplevel_surfaces
                    .get(&surface_id)
                    .map(|toplevel| toplevel.window_id);
                if window_id.is_some() && window_id != state.focused_window_id {
                    focus_debug_log(|| {
                        format!(
                            "minimize_ignored surface={surface_id} reason=unfocused_self_minimize"
                        )
                    });
                    return;
                }
                state.minimize_root_window(surface_id);
            }
            xdg_toplevel::Request::SetMinSize { width, height } => {
                let surface_id = compositor_surface_id(&data.surface);
                if width < 0 || height < 0 {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_toplevel::Error::InvalidSize,
                        "xdg_toplevel minimum size cannot be negative".to_string(),
                    );
                    return;
                }
                let Some(window_id) = state
                    .toplevel_surfaces
                    .get(&surface_id)
                    .map(|toplevel| toplevel.window_id)
                else {
                    return;
                };
                let pending = state
                    .toplevel_surfaces
                    .get(&surface_id)
                    .and_then(|toplevel| toplevel.pending_constraints)
                    .or_else(|| state.window(window_id).map(|window| window.constraints))
                    .unwrap_or_default();
                if let Some(toplevel) = state.toplevel_surfaces.get_mut(&surface_id) {
                    toplevel.pending_constraints = Some(ToplevelSizeConstraints {
                        min_width: (width > 0).then_some(width as u32),
                        min_height: (height > 0).then_some(height as u32),
                        ..pending
                    });
                }
            }
            xdg_toplevel::Request::SetMaxSize { width, height } => {
                let surface_id = compositor_surface_id(&data.surface);
                if width < 0 || height < 0 {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_toplevel::Error::InvalidSize,
                        "xdg_toplevel maximum size cannot be negative".to_string(),
                    );
                    return;
                }
                let Some(window_id) = state
                    .toplevel_surfaces
                    .get(&surface_id)
                    .map(|toplevel| toplevel.window_id)
                else {
                    return;
                };
                let pending = state
                    .toplevel_surfaces
                    .get(&surface_id)
                    .and_then(|toplevel| toplevel.pending_constraints)
                    .or_else(|| state.window(window_id).map(|window| window.constraints))
                    .unwrap_or_default();
                let max_width = (width > 0).then_some(width as u32);
                let max_height = (height > 0).then_some(height as u32);
                if pending
                    .min_width
                    .is_some_and(|min| max_width.is_some_and(|max| max < min))
                    || pending
                        .min_height
                        .is_some_and(|min| max_height.is_some_and(|max| max < min))
                {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_toplevel::Error::InvalidSize,
                        "xdg_toplevel maximum size is smaller than minimum size".to_string(),
                    );
                    return;
                }
                if let Some(toplevel) = state.toplevel_surfaces.get_mut(&surface_id) {
                    toplevel.pending_constraints = Some(ToplevelSizeConstraints {
                        max_width,
                        max_height,
                        ..pending
                    });
                }
            }
            other => {
                let _ = other;
                state.compliance_metrics.note_unhandled_request(
                    "xdg_toplevel",
                    resource.version(),
                    UnhandledRequestClass::FutureVersionOrGeneratedNonExhaustive,
                );
            }
        }
    }
}

impl Dispatch<xdg_popup::XdgPopup, XdgPopupData> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &xdg_popup::XdgPopup,
        request: xdg_popup::Request,
        data: &XdgPopupData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let surface_id = compositor_surface_id(&data.surface);
        if !state
            .popup_surfaces
            .get(&surface_id)
            .is_some_and(|current| same_wayland_resource(&current.popup, resource))
        {
            return;
        }
        match request {
            xdg_popup::Request::Destroy => {
                let surface_id = compositor_surface_id(&data.surface);
                if !state.popup_destroy_is_topmost(surface_id) {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_wm_base::Error::NotTheTopmostPopup,
                        "xdg_popup must be destroyed from the topmost popup downward".to_string(),
                    );
                    return;
                }
                state.unregister_popup_surface(surface_id);
            }
            xdg_popup::Request::Reposition { positioner, token } => {
                let Some(positioner_state) = positioner
                    .data::<Arc<Mutex<XdgPositionerState>>>()
                    .and_then(|state| state.lock().ok().map(|state| *state))
                else {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_wm_base::Error::InvalidPositioner,
                        "xdg_popup reposition referenced a destroyed positioner".to_string(),
                    );
                    return;
                };
                if !positioner_state.is_complete() {
                    state.post_protocol_error(
                        client,
                        resource,
                        xdg_wm_base::Error::InvalidPositioner,
                        "xdg_popup reposition referenced an incomplete positioner".to_string(),
                    );
                    return;
                }
                state.configure_popup_surface(
                    compositor_surface_id(&data.surface),
                    positioner_state,
                    Some(token),
                );
            }
            xdg_popup::Request::Grab { seat, serial } => {
                // "If the compositor denies the grab, the popup will be
                // immediately dismissed": a stale serial or foreign seat is
                // answered with popup_done (sent by grab_popup_surface), not
                // a protocol error. Killing the client here crashed Prism
                // Launcher on right click.
                let _ = state.grab_popup_surface(&data.surface, &seat, serial);
            }
            other => {
                let _ = other;
                state.compliance_metrics.note_unhandled_request(
                    "xdg_popup",
                    resource.version(),
                    UnhandledRequestClass::FutureVersionOrGeneratedNonExhaustive,
                );
            }
        }
    }
}
