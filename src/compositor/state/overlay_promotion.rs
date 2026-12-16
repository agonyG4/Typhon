//! Scene-level eligibility for promoting a window to a hardware overlay plane.
//! The geometric rules live in `compositor::overlay_promotion`; this adds every
//! check that needs compositor state (animations, effects, corners, buffers).

use super::*;
use crate::compositor::direct_scanout::direct_scanout_viewport_compatibility;
use crate::compositor::overlay_promotion::{
    OverlayPromotionCandidate, OverlayPromotionRejection, opaque_region_covers,
    rounded_window_interior, select_overlay_promotion_surface, select_overlay_promotion_surfaces,
};
use crate::effects::EffectRect;
use crate::render_backend::buffer::{DrmFormat, SurfaceBufferSource};

impl CompositorState {
    /// The window, if any, whose client buffer can go on an overlay plane for
    /// the current scene, or the first reason it cannot.
    pub(in crate::compositor) fn overlay_promotion_scene_decision(
        &self,
    ) -> Result<OverlayPromotionCandidate, OverlayPromotionRejection> {
        self.overlay_promotion_candidates_inner(1, false)?.into_iter().next()
            .ok_or(OverlayPromotionRejection::NoApplicationWindow)
    }

    pub(in crate::compositor) fn overlay_promotion_scene_candidates(
        &self,
        limit: usize,
    ) -> Result<Vec<OverlayPromotionCandidate>, OverlayPromotionRejection> {
        self.overlay_promotion_candidates_inner(limit.min(8), true)
    }

    fn overlay_promotion_candidates_inner(
        &self,
        limit: usize,
        multiple: bool,
    ) -> Result<Vec<OverlayPromotionCandidate>, OverlayPromotionRejection> {
        use OverlayPromotionRejection as Reject;
        let output_size = BufferSize::new(self.output_size.width, self.output_size.height)
            .expect("configured output size is nonzero");
        // Dragging or resizing a window changes its place every frame; the
        // overlay must be gone from the first commit of the gesture.
        if self.window_interaction_active() || self.has_pending_interactive_visual_work() {
            return Err(Reject::WindowInteraction);
        }
        if self.workspace_overview_on_presenting_output() {
            return Err(Reject::WorkspaceOverview);
        }
        if self.workspace_presentation.transition().is_some() {
            return Err(Reject::WorkspaceTransition);
        }
        if self.special_workspace_presentation_active() {
            return Err(Reject::SpecialWorkspace);
        }
        if self.special_workspace_dim_active() || self.login_reveal.active() || self.session_lock.hides_content() || self.session_lock.scenery.active() {
            return Err(Reject::SpecialWorkspaceDim);
        }
        if self.lifecycle_animation_has_pending_visible() {
            return Err(Reject::LifecycleAnimation);
        }
        if self.window_exit_payloads.active_payloads().next().is_some() {
            return Err(Reject::WindowExitAnimation);
        }
        if self.active_drag_icon_surface_id().is_some() || self.agent_pointer_visible() {
            return Err(Reject::DragIcon);
        }
        if !self.visible_input_popup_surface_ids().is_empty() {
            return Err(Reject::InputPopupVisible);
        }
        let scene = self.canonical_presentation_scene();
        if !scene.fullscreen_plan.composition_underlay_roots.is_empty() {
            return Err(Reject::FullscreenUnderlay);
        }
        let surfaces = scene.surfaces.as_ref();
        let render_targets = scene.render_targets();
        let decorations = self.native_decoration_render_instances_for_scale_with_origins(
            surfaces,
            scene.surface_origins.as_ref(),
            1.0,
        );
        let is_app = |root_surface_id| self.window_id_for_surface(root_surface_id).is_some();
        // Until full effect stacking is proven for every candidate, a
        // multi-plane plan cannot bypass any visible effect.
        if multiple && self.effect_scene_summary().visible_instance_count > 0 {
            return Err(Reject::EffectAboveWindow);
        }
        let selections = if multiple {
            select_overlay_promotion_surfaces(surfaces, &decorations, render_targets.as_ref(),
                scene.popup_surface_ids.as_ref(), output_size, is_app, 8)
        } else {
            vec![select_overlay_promotion_surface(surfaces, &decorations, render_targets.as_ref(),
                scene.popup_surface_ids.as_ref(), output_size, is_app)]
        };
        let mut candidates = Vec::new();
        let mut rejection = Reject::NoApplicationWindow;
        for selection in selections {
            let result = selection.and_then(|selection| {
                let root_surface_id = selection.root_surface_id;
                if selection.surface_id != root_surface_id {
                    return Err(Reject::OwnerMissing);
                }
                let source = &surfaces[selection.surface_index];
                if scene.owner_root_for_surface(source.surface_id) != Some(root_surface_id) {
                    return Err(Reject::OwnerMissing);
                }

                // The window's own presentation state must be the identity.
                let window = self
                    .window_id_for_surface(root_surface_id)
                    .and_then(|window_id| self.window(window_id));
                let Some(window) = window else {
                    return Err(Reject::OwnerMissing);
                };
                if !window.canonical_opacity().is_opaque() {
                    return Err(Reject::PresentationOpacity);
                }
                if !window.canonical_clip().is_unbounded() {
                    return Err(Reject::PresentationClip);
                }
                if window.state.is_minimized() || !self.surface_is_visible_in_active_scene(root_surface_id)
                {
                    return Err(Reject::OwnerMissing);
                }
                let window_scene_node_id = scene
                    .owner_root_for_surface(root_surface_id)
                    .filter(|owner_root| *owner_root == root_surface_id)
                    .and_then(|_| self.presentation_scene_node_id_for_root(root_surface_id))
                    .ok_or(Reject::PendingOrUnpublishedWork)?;
                if self
                    .presentation_animator
                    .has_geometry_track(window_scene_node_id)
                    || self.presented_presentation_geometry_is_non_identity_for_scene_node(
                        window_scene_node_id,
                    )
                {
                    return Err(Reject::AnimationTransform);
                }
                if self
                    .presentation_animator
                    .has_opacity_track(window_scene_node_id)
                    || self
                        .presented_presentation_opacity_is_non_identity_for_scene_node(window_scene_node_id)
                {
                    return Err(Reject::PresentationOpacity);
                }
                if self
                    .presentation_animator
                    .has_clip_track(window_scene_node_id)
                    || !self
                        .presented_presentation_clip_for_scene_node(window_scene_node_id)
                        .is_unbounded()
                {
                    return Err(Reject::PresentationClip);
                }

                // The compositor draws rounded corners; an overlay plane is square, so
                // a rounded window is promoted only inside its corner arcs and the
                // primary plane keeps drawing the ring around it.
                let promoted = match self.window_corner_mask_for_root(source) {
                    Some(mask) => rounded_window_interior(selection.target, mask.insets, mask.radius)
                        .ok_or(Reject::RoundedCorners)?,
                    None => selection.target,
                };

                if source.visual_clip.is_some() {
                    return Err(Reject::VisualClipPresent);
                }
                if self.active_toplevel_resizes.contains_key(&root_surface_id)
                    || source
                        .render_placement
                        .is_some_and(|placement| placement != source.placement)
                    || source.render_target_size.is_some()
                    || source.content_uv_extent.is_some()
                {
                    return Err(Reject::ResizePreviewActive);
                }

                if !source.buffer.rgb_transfer().is_identity() {
                    return Err(Reject::ColorRequiresComposition);
                }
                if !source.alpha_is_identity() { return Err(Reject::PresentationOpacity); }
                let buffer = match (source.buffer_source(), source.dmabuf_handle()) {
                    (SurfaceBufferSource::Dmabuf, Some(buffer)) => buffer.clone(),
                    _ => return Err(Reject::NonDmabuf),
                };
                // An ARGB buffer is fine when the client declares the promoted part
                // opaque: the overlay then scans it out as XRGB, ignoring alpha.
                let opaque_alias = if buffer.format().is_opaque_rgb8888() {
                    false
                } else if buffer.format() == DrmFormat::Argb8888
                    && opaque_region_covers(
                        &source.opaque_region(),
                        promoted,
                        (selection.target.x(), selection.target.y()),
                    )
                {
                    true
                } else {
                    // Diagnostic: say why the format was refused, a few times.
                    static REPORTED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    if std::env::var("TYPHON_DIRECT_SCANOUT_DEBUG").is_ok_and(|value| value == "1")
                        && REPORTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 6
                    {
                        let opaque = source.opaque_region();
                        let opaque_kind = match &opaque {
                            crate::compositor::SurfaceOpaqueRegion::None => "none".to_string(),
                            crate::compositor::SurfaceOpaqueRegion::Full => "full".to_string(),
                            crate::compositor::SurfaceOpaqueRegion::Partial(rects) => {
                                format!("partial({} rects)", rects.len())
                            }
                        };
                        eprintln!(
                            "overlay promotion: format refused surface={} format={:?} opaque_region={} \
                             target={}x{}+{}+{} promoted={}x{}+{}+{}",
                            source.surface_id,
                            buffer.format(),
                            opaque_kind,
                            selection.target.width(),
                            selection.target.height(),
                            selection.target.x(),
                            selection.target.y(),
                            promoted.width(),
                            promoted.height(),
                            promoted.x(),
                            promoted.y(),
                        );
                    }
                    return Err(Reject::FormatNotProvenOpaque);
                };
                let target_size = BufferSize::new(selection.target.width(), selection.target.height())
                    .ok_or(Reject::OutsideOutput)?;
                let identity_mapping = buffer.size() == target_size
                    && direct_scanout_viewport_compatibility(
                        buffer.size(), target_size, source.buffer_scale, source.buffer_transform,
                        source.viewport_source, source.viewport_destination,
                    ).is_ok();
                let offload_geometry = if identity_mapping {
                    None
                } else {
                    // Scaled sampling may read outside a client's declared
                    // opaque subregion. Initially allow only intrinsically
                    // opaque RGB and a complete, unrounded destination.
                    if !crate::compositor::direct_geometry_enabled()
                        || opaque_alias || promoted != selection.target
                    {
                        return Err(Reject::BufferNotOneToOne);
                    }
                    let mut geometry = crate::compositor::direct_scanout::direct_offload_geometry(
                        buffer.size(), target_size, source.buffer_scale, source.buffer_transform,
                        source.viewport_source, source.viewport_destination,
                    ).map_err(|_| Reject::BufferNotOneToOne)?;
                    geometry.crtc_x = u64::try_from(selection.target.x()).map_err(|_| Reject::OutsideOutput)?;
                    geometry.crtc_y = u64::try_from(selection.target.y()).map_err(|_| Reject::OutsideOutput)?;
                    Some(geometry)
                };

                // Effects: an output post-process would be skipped by the overlay, and
                // an effect that draws at or after the window would be hidden by it.
                if self.effect_scene_summary().visible_instance_count > 0 {
                    let lifecycle = self.lifecycle_scene_sample_at(
                        AnimationTime::monotonic_now().unwrap_or(AnimationTime::from_nanos(0)),
                    );
                    let output_bounds = EffectRect::new(0, 0, output_size.width, output_size.height)
                        .expect("configured output size is nonzero");
                    for instance in &self.resolved_effect_scene().instances {
                        if !self.effect_instance_allows_presentation(
                            instance,
                            &scene.fullscreen_plan,
                            &lifecycle,
                        ) || !instance.region.intersects_rect(output_bounds)
                        {
                            continue;
                        }
                        let hides_or_replaces_window = match instance.anchor {
                            EffectAnchor::OutputPostProcess => true,
                            EffectAnchor::ReplaceSurface(surface_id)
                            | EffectAnchor::AfterSurface(surface_id) => surface_id == source.surface_id,
                            EffectAnchor::BeforeSurface(_) => false,
                        };
                        if hides_or_replaces_window {
                            return Err(Reject::EffectAboveWindow);
                        }
                    }
                }

                // Unlike a direct scanout, the candidate is the buffer the primary
                // plane composes too (published state), so a client commit that is
                // still waiting to be published does not make it inconsistent. A
                // continuously rendering client always has one pending.
                let surface_presentation_generation = *self
                    .surface_presentation_generations
                    .get(&source.surface_id)
                    .ok_or(Reject::PendingOrUnpublishedWork)?;
                let surface_scene_node_id = scene
                    .scene_node_for_surface(source.surface_id)
                    .ok_or(Reject::PendingOrUnpublishedWork)?;

                Ok(OverlayPromotionCandidate {
                    surface_id: source.surface_id,
                    root_surface_id,
                    surface_scene_node_id,
                    window_scene_node_id,
                    target: selection.target,
                    promoted,
                    offload_geometry,
                    opaque_alias,
                    render_generation: self.scene_render_generation,
                    content_epoch: self
                        .surface_content_epoch(source.surface_id)
                        .map_or(source.commit_sequence.get(), |sequence| sequence.get()),
                    generation: source.generation,
                    surface_presentation_generation,
                    commit_sequence: source.commit_sequence,
                    buffer_identity: source.buffer_identity().clone(),
                    buffer_size: buffer.size(),
                    buffer,
                    output_size,
                })
            });
            match result {
                Ok(candidate) => candidates.push(candidate),
                Err(reason) if !multiple => return Err(reason),
                Err(reason) => rejection = reason,
            }
            if candidates.len() >= limit { break; }
        }
        if candidates.is_empty() { Err(rejection) } else { Ok(candidates) }
    }
}
