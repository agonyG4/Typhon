use super::super::*;
use wayland_protocols::xwayland::shell::v1::server::xwayland_surface_v1;

impl Dispatch<wl_compositor::WlCompositor, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wl_compositor::WlCompositor,
        request: wl_compositor::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_compositor::Request::CreateSurface { id } => {
                let surface_id = state.allocate_surface_id();
                let surface = data_init.init(id, SurfaceData::new(surface_id));
                state.register_surface_resource(surface_id, surface.clone());
                state.register_surface_client(surface_id, client.id());
            }
            wl_compositor::Request::CreateRegion { id } => {
                data_init.init(id, RegionData::default());
            }
            wl_compositor::Request::Release => {}
            other => {
                // The generated enum is non-exhaustive. Every request
                // available through the advertised v7 object is explicit
                // above; this hook records only an unsupported future request.
                let _ = other;
                state.compliance_metrics.note_unhandled_request(
                    "wl_compositor",
                    resource.version(),
                    UnhandledRequestClass::FutureVersionOrGeneratedNonExhaustive,
                );
            }
        }
    }
}

impl Dispatch<wl_surface::WlSurface, SurfaceData> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wl_surface::WlSurface,
        request: wl_surface::Request,
        data: &SurfaceData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_surface::Request::Frame { callback } => {
                let callback = data_init.init(callback, ());
                if client_pacing_enabled() {
                    client_pacing_log(
                        "frame_callback_requested",
                        &[
                            ("surface", data.surface_id().to_string()),
                            (
                                "root",
                                state
                                    .root_surface_id_for_surface(data.surface_id())
                                    .to_string(),
                            ),
                            (
                                "client",
                                format!("{:?}", state.surface_client_ids.get(&data.surface_id())),
                            ),
                            ("callback", format!("{:?}", callback.id())),
                        ],
                    );
                }
                data.push_frame_callback(callback);
            }
            wl_surface::Request::Attach { buffer, x, y } => {
                if resource.version() >= 5 && (x != 0 || y != 0) {
                    state.post_protocol_error(
                        client,
                        resource,
                        wl_surface::Error::InvalidOffset,
                        "non-zero wl_surface.attach offsets are invalid from version 5".to_string(),
                    );
                    return;
                }
                data.set_pending(buffer, x, y);
            }
            wl_surface::Request::Commit => {
                let surface_id = data.surface_id();
                // Expire before capturing lineage and effective synchronization.
                state.expire_stale_subsurface_holds(crate::compositor::pacing::client_pacing_now_ns());
                if matches!(
                    state.commit_xwayland_surface_serial(surface_id),
                    Ok(XwaylandSurfaceCommit::AlreadyAssociated) | Err(_)
                ) {
                    if let Some(xwayland_surface) =
                        state.xwayland.surface_resources.get(&surface_id).cloned()
                    {
                        state.post_protocol_error(
                            client,
                            &xwayland_surface,
                            xwayland_surface_v1::Error::AlreadyAssociated,
                            "wl_surface already has an XWayland association",
                        );
                    }
                    return;
                }
                let commit_sequence = state.allocate_surface_commit_sequence();
                let commit_id = SurfaceCommitId::from_sequence(commit_sequence);
                state.apply_pending_toplevel_constraints(surface_id);
                state.commit_toplevel_icon(surface_id);
                let pointer_constraint_state =
                    state.take_pending_pointer_constraint_surface_state(surface_id);
                let window_geometry = state
                    .pending_xdg_window_geometry_requests
                    .remove(&surface_id);
                let explicit_sync = data.explicit_sync();
                let offset = data.take_pending_offset();
                let viewport_change = data.take_pending_viewport();
                let buffer_scale_change = data.take_pending_buffer_scale();
                let buffer_transform_change = data.take_pending_buffer_transform();
                let input_region_change = data.take_pending_input_region();
                let opaque_region_change = data.take_pending_opaque_region();
                let background_effect_change = data.take_pending_background_effect();
                let background_effect_coverage_change =
                    data.take_pending_background_effect_coverage();
                let mut pacing = data.take_pending_surface_pacing();
                pacing.fifo_wait_ignored_for_synchronized_subsurface = pacing.fifo_wait_barrier
                    && state.is_effectively_synchronized_subsurface(surface_id);
                let presentation = data.take_pending_presentation();
                let presentation_feedbacks =
                    state.take_and_bind_surface_presentation_feedbacks(surface_id, commit_sequence);
                let mut attachment = data.take_pending();
                let release_callbacks = data.take_release_callbacks();
                if !release_callbacks.is_empty()
                    && !matches!(attachment, Some(PendingSurfaceAttachment::Buffer(_)))
                {
                    state.post_protocol_error(
                        client,
                        resource,
                        wl_surface::Error::NoBuffer,
                        "wl_surface.get_release requires a non-null buffer attached in the same content update"
                            .to_string(),
                    );
                    return;
                }
                if let Some(PendingSurfaceAttachment::Buffer(buffer)) = attachment.as_mut() {
                    buffer.commit_sequence = commit_sequence;
                    buffer.release_callbacks = BufferReleaseCallbacks::new(release_callbacks);
                }
                let has_attachment_change = attachment.is_some();
                let lineage =
                    state.capture_content_update_lineage(surface_id, commit_id, commit_sequence);
                state.record_surface_commit_received(
                    surface_id,
                    commit_sequence,
                    has_attachment_change,
                    attachment.as_ref().and_then(|attachment| match attachment {
                        PendingSurfaceAttachment::Buffer(buffer) => {
                            Some(buffer.data.buffer_id().get())
                        }
                        PendingSurfaceAttachment::RemoveContent => None,
                    }),
                );
                let buffer_size = match attachment.as_ref() {
                    Some(PendingSurfaceAttachment::Buffer(buffer)) => buffer
                        .data
                        .width()
                        .ok()
                        .zip(buffer.data.height().ok())
                        .and_then(|(width, height)| BufferSize::new(width, height)),
                    _ => state
                        .current_surface_buffers
                        .get(&surface_id)
                        .and_then(|buffer| {
                            buffer
                                .width()
                                .ok()
                                .zip(buffer.height().ok())
                                .and_then(|(width, height)| BufferSize::new(width, height))
                        }),
                };
                if state.is_session_lock_surface(surface_id) {
                    let surface_size = match attachment.as_ref() {
                        Some(PendingSurfaceAttachment::Buffer(_)) => data
                            .viewport_for_change(viewport_change)
                            .destination
                            .or_else(|| {
                                let scale =
                                    data.buffer_scale_for_change(buffer_scale_change).max(1);
                                let size = buffer_size?;
                                let (width, height) = match data
                                    .buffer_transform_for_change(buffer_transform_change)
                                {
                                    wl_output::Transform::_90
                                    | wl_output::Transform::_270
                                    | wl_output::Transform::Flipped90
                                    | wl_output::Transform::Flipped270 => (size.height, size.width),
                                    _ => (size.width, size.height),
                                };
                                BufferSize::new(width / scale, height / scale)
                            }),
                        _ => None,
                    };
                    if !state.validate_session_lock_commit(
                        client,
                        surface_id,
                        attachment.as_ref(),
                        surface_size,
                    ) {
                        return;
                    }
                }
                let damage = data.take_damage(
                    buffer_size,
                    data.buffer_scale_for_change(buffer_scale_change),
                    data.viewport_for_change(viewport_change),
                    data.buffer_transform_for_change(buffer_transform_change),
                );
                let damage = match attachment {
                    Some(PendingSurfaceAttachment::Buffer(_)) => Some(damage.damage),
                    _ => damage.explicit(),
                };
                let frame_callbacks = data.take_frame_callbacks();
                let callback_timing =
                    state.note_frame_callbacks_committed(surface_id, frame_callbacks.len());
                state.register_frame_callback_timing(&frame_callbacks, callback_timing);
                if explicit_sync.is_some() {
                    let buffer_id = attachment.as_ref().and_then(|attachment| match attachment {
                        PendingSurfaceAttachment::Buffer(buffer) => {
                            Some(buffer.data.buffer_id().get())
                        }
                        PendingSurfaceAttachment::RemoveContent => None,
                    });
                    state.note_explicit_commit_captured(
                        commit_id,
                        surface_id,
                        commit_sequence.get(),
                        buffer_id,
                        &frame_callbacks,
                    );
                }
                if client_pacing_enabled() {
                    let attachment_kind = match attachment.as_ref() {
                        Some(PendingSurfaceAttachment::Buffer(_)) => "buffer",
                        Some(PendingSurfaceAttachment::RemoveContent) => "remove",
                        None => "unchanged",
                    };
                    let buffer = match attachment.as_ref() {
                        Some(PendingSurfaceAttachment::Buffer(buffer)) => {
                            format!("{:?}", buffer.resource.id())
                        }
                        _ => "none".to_string(),
                    };
                    client_pacing_log(
                        "surface_commit",
                        &[
                            ("surface", surface_id.to_string()),
                            (
                                "root",
                                state.root_surface_id_for_surface(surface_id).to_string(),
                            ),
                            (
                                "client",
                                format!("{:?}", state.surface_client_ids.get(&surface_id)),
                            ),
                            ("commit_sequence", commit_sequence.0.to_string()),
                            ("attachment", attachment_kind.to_string()),
                            ("buffer", buffer),
                            ("damage", damage.is_some().to_string()),
                            (
                                "frame_callback_requested",
                                (!frame_callbacks.is_empty()).to_string(),
                            ),
                            ("frame_callback_count", frame_callbacks.len().to_string()),
                            (
                                "presentation_feedback_requested",
                                (!presentation_feedbacks.is_empty()).to_string(),
                            ),
                            (
                                "presentation_feedback_count",
                                presentation_feedbacks.len().to_string(),
                            ),
                            ("explicit_sync", explicit_sync.is_some().to_string()),
                        ],
                    );
                }
                let mut commit = CachedSubsurfaceCommit {
                    commit_id,
                    commit_sequence,
                    lineage,
                    attachment,
                    damage,
                    frame_callbacks,
                    explicit_sync: explicit_sync.map(CapturedExplicitSyncState::capture),
                    offset,
                    viewport_destination: viewport_change,
                    viewport_error_owner: data.viewport_resource(),
                    buffer_scale: buffer_scale_change,
                    buffer_transform: buffer_transform_change,
                    opaque_region: opaque_region_change,
                    alpha_multiplier: data.take_pending_alpha_multiplier(),
                    color_conversion: None,
                    rgb_transfer: None,
                    input_region: input_region_change,
                    background_effect: background_effect_change,
                    background_effect_coverage: background_effect_coverage_change,
                    presentation_feedbacks,
                    resize_commit: None,
                    resize_capture_finalized: false,
                    window_geometry,
                    cached_at: Instant::now(),
                    pacing,
                    presentation,
                    pointer_constraint_state,
                    commit_context: CapturedSurfaceCommitContext::default(),
                };
                match super::super::color_representation::capture_color_representation(data, commit.attachment.as_ref()) {
                    Ok(conversion) => commit.color_conversion = conversion,
                    Err(owner) => {
                    state.release_unpublished_surface_tree_nodes(vec![(surface_id, commit)]);
                    if owner.is_alive() {
                        state.post_protocol_error(client, &owner,
                            wayland_protocols::wp::color_representation::v1::server::wp_color_representation_surface_v1::Error::PixelFormat,
                            "color representation does not match the committed buffer format");
                    }
                    return;
                    }
                }
                commit.rgb_transfer = super::super::color::capture_surface_color(data, commit.attachment.as_ref());
                state.commit_surface_tree_request(surface_id, commit);
                // This root commit applied the acked configure and consumed
                // the child commits held for it.
                state.release_subsurface_hold(surface_id, "root_commit");
            }
            wl_surface::Request::Destroy => {
                if !state.validate_surface_destroy(data.surface_id()) {
                    state.record_lifecycle_compatibility_recovery(
                        client.id(),
                        resource.id().protocol_id(),
                        "wl_surface",
                        Some(data.surface_id()),
                        LifecycleCompatibilityViolation::SurfaceDestroyedWithLiveRole,
                        LifecycleCompatibilityAction::CanonicalSurfaceTeardown,
                    );
                }
                state.teardown_surface_resource(
                    data.surface_id(),
                    SurfaceTeardownReason::ExplicitDestroy,
                );
            }
            wl_surface::Request::Damage {
                x,
                y,
                width,
                height,
            } => {
                data.push_surface_damage(x, y, width, height);
            }
            wl_surface::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                data.push_buffer_damage(x, y, width, height);
            }
            wl_surface::Request::SetInputRegion { region } => {
                let input_region = region
                    .as_ref()
                    .and_then(|region| region.data::<RegionData>())
                    .map(RegionData::snapshot)
                    .unwrap_or_default();
                data.set_pending_input_region(input_region);
            }
            wl_surface::Request::SetBufferScale { scale } => {
                if scale <= 0 {
                    state.post_protocol_error(
                        client,
                        resource,
                        wl_surface::Error::InvalidScale,
                        "buffer scale must be greater than zero".to_string(),
                    );
                    return;
                }
                data.set_pending_buffer_scale(scale as u32);
            }
            wl_surface::Request::SetOpaqueRegion { region } => {
                let opaque_region = region
                    .as_ref()
                    .and_then(|region| region.data::<RegionData>())
                    .map(RegionData::snapshot)
                    .unwrap_or_default();
                data.set_pending_opaque_region(opaque_region);
            }
            wl_surface::Request::SetBufferTransform { transform } => {
                let transform = match transform {
                    WEnum::Value(transform) => transform,
                    WEnum::Unknown(_) => {
                        state.post_protocol_error(
                            client,
                            resource,
                            wl_surface::Error::InvalidTransform,
                            "buffer transform is not a wl_output.transform value".to_string(),
                        );
                        return;
                    }
                };
                data.set_pending_buffer_transform(transform);
            }
            wl_surface::Request::Offset { x, y } => {
                data.set_pending_offset(x, y);
            }
            wl_surface::Request::GetRelease { callback } => {
                let callback = data_init.init(callback, ());
                data.push_release_callback(callback);
            }
            other => {
                let _ = other;
                state.compliance_metrics.note_unhandled_request(
                    "wl_surface",
                    resource.version(),
                    UnhandledRequestClass::FutureVersionOrGeneratedNonExhaustive,
                );
            }
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_callback::WlCallback,
        _request: wl_callback::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<wl_region::WlRegion, RegionData> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &wl_region::WlRegion,
        request: wl_region::Request,
        data: &RegionData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_region::Request::Add {
                x,
                y,
                width,
                height,
            } => {
                if let Some(rect) = InputRegionRect::new(x, y, width, height) {
                    data.push(InputRegionOp::Add(rect));
                }
            }
            wl_region::Request::Subtract {
                x,
                y,
                width,
                height,
            } => {
                if let Some(rect) = InputRegionRect::new(x, y, width, height) {
                    data.push(InputRegionOp::Subtract(rect));
                }
            }
            wl_region::Request::Destroy => {}
            other => {
                let _ = other;
                state.compliance_metrics.note_unhandled_request(
                    "wl_region",
                    resource.version(),
                    UnhandledRequestClass::FutureVersionOrGeneratedNonExhaustive,
                );
            }
        }
    }
}

impl Dispatch<wl_subcompositor::WlSubcompositor, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wl_subcompositor::WlSubcompositor,
        request: wl_subcompositor::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_subcompositor::Request::GetSubsurface {
                id,
                surface,
                parent,
            } => {
                let surface_id = compositor_surface_id(&surface);
                let parent_id = compositor_surface_id(&parent);
                if surface_id == parent_id
                    || !state.surface_resources.contains_key(&parent_id)
                    || state.surface_client_ids.get(&surface_id)
                        != state.surface_client_ids.get(&parent_id)
                {
                    state.post_protocol_error(
                        client,
                        resource,
                        wl_subcompositor::Error::BadParent,
                        "subsurface parent must be a distinct surface from the same client"
                            .to_string(),
                    );
                    return;
                }
                if let Err(error) =
                    state.assign_surface_role(surface_id, SurfaceRole::Subsurface { parent_id })
                {
                    let code = match error {
                        SurfaceRoleError::MissingParent | SurfaceRoleError::Cycle => {
                            wl_subcompositor::Error::BadParent
                        }
                        _ => wl_subcompositor::Error::BadSurface,
                    };
                    state.post_protocol_error(client, resource, code, error.message());
                    return;
                }
                if !state.register_subsurface_relationship(surface_id, parent_id, client.id()) {
                    state.rollback_surface_role_reservation(
                        surface_id,
                        SurfaceRole::Subsurface { parent_id },
                    );
                    state.post_protocol_error(
                        client,
                        resource,
                        wl_subcompositor::Error::BadSurface,
                        "surface has another role or would create a subsurface cycle".to_string(),
                    );
                    return;
                }
                data_init.init(id, SubsurfaceData { surface, parent });
            }
            wl_subcompositor::Request::Destroy => {}
            other => {
                let _ = other;
                state.compliance_metrics.note_unhandled_request(
                    "wl_subcompositor",
                    resource.version(),
                    UnhandledRequestClass::FutureVersionOrGeneratedNonExhaustive,
                );
            }
        }
    }
}

impl Dispatch<wl_subsurface::WlSubsurface, SubsurfaceData> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wl_subsurface::WlSubsurface,
        request: wl_subsurface::Request,
        data: &SubsurfaceData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let surface_id = compositor_surface_id(&data.surface);
        if state
            .surface_resources
            .get(&surface_id)
            .is_none_or(|current| !same_wayland_resource(current, &data.surface))
        {
            return;
        }
        match request {
            wl_subsurface::Request::SetPosition { x, y } => {
                state.set_pending_subsurface_position(surface_id, x, y);
            }
            wl_subsurface::Request::Destroy => {
                state.destroy_subsurface_role(surface_id);
            }
            wl_subsurface::Request::PlaceAbove { sibling } => {
                let parent_id = compositor_surface_id(&data.parent);
                let sibling_id = compositor_surface_id(&sibling);
                if !state.restack_subsurface(surface_id, parent_id, sibling_id, true) {
                    state.post_protocol_error(
                        client,
                        resource,
                        wl_subsurface::Error::BadSurface,
                        "place_above reference must be the parent or a sibling".to_string(),
                    );
                }
            }
            wl_subsurface::Request::PlaceBelow { sibling } => {
                let parent_id = compositor_surface_id(&data.parent);
                let sibling_id = compositor_surface_id(&sibling);
                if !state.restack_subsurface(surface_id, parent_id, sibling_id, false) {
                    state.post_protocol_error(
                        client,
                        resource,
                        wl_subsurface::Error::BadSurface,
                        "place_below reference must be the parent or a sibling".to_string(),
                    );
                }
            }
            wl_subsurface::Request::SetSync => {
                state.set_subsurface_sync_mode(
                    compositor_surface_id(&data.surface),
                    SubsurfaceSyncMode::Synchronized,
                );
            }
            wl_subsurface::Request::SetDesync => {
                state.set_subsurface_sync_mode(
                    compositor_surface_id(&data.surface),
                    SubsurfaceSyncMode::Desynchronized,
                );
            }
            other => {
                let _ = other;
                state.compliance_metrics.note_unhandled_request(
                    "wl_subsurface",
                    resource.version(),
                    UnhandledRequestClass::FutureVersionOrGeneratedNonExhaustive,
                );
            }
        }
    }
}
