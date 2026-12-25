use super::*;
use crate::compositor::direct_scanout::direct_scanout_viewport_compatibility;
use crate::compositor::{SurfaceContentType, SurfacePresentationMetadata};
use std::borrow::Cow;

fn select_fullscreen_root_content_type(
    owner_root_surface_id: u32,
    surface_id: u32,
    candidate: SurfaceContentType,
    current: SurfaceContentType,
) -> SurfaceContentType {
    if surface_id == owner_root_surface_id && candidate != SurfaceContentType::None {
        candidate
    } else {
        current
    }
}

pub(in crate::compositor) struct CanonicalPresentationScene<'a> {
    pub(in crate::compositor) surfaces: Cow<'a, [RenderableSurface]>,
    pub(in crate::compositor) scene_node_ids: Cow<'a, [SceneNodeId]>,
    pub(in crate::compositor) presentation_owner_root_surface_ids: Cow<'a, [u32]>,
    pub(in crate::compositor) surface_origins: Cow<'a, [(i32, i32)]>,
    cached_render_targets: Option<&'a [SurfaceTargetRect]>,
    pub(in crate::compositor) popup_surface_ids: Cow<'a, [u32]>,
    pub(in crate::compositor) fullscreen_plan: FullscreenCompositionPlan,
    pub(in crate::compositor) visibility: FullscreenRenderPlanMetrics,
}

impl CanonicalPresentationScene<'_> {
    pub(in crate::compositor) fn render_targets(&self) -> Cow<'_, [SurfaceTargetRect]> {
        match self.cached_render_targets {
            Some(targets) => Cow::Borrowed(targets),
            None => Cow::Owned(render::surface_render_space_targets(
                self.surfaces.as_ref(),
                self.surface_origins.as_ref(),
                1.0,
            )),
        }
    }

    pub(in crate::compositor) fn surface_index(&self, surface_id: u32) -> Option<usize> {
        self.surfaces
            .iter()
            .position(|surface| surface.surface_id == surface_id)
    }

    pub(in crate::compositor) fn scene_node_for_surface(
        &self,
        surface_id: u32,
    ) -> Option<SceneNodeId> {
        self.scene_node_ids
            .get(self.surface_index(surface_id)?)
            .copied()
    }

    pub(in crate::compositor) fn owner_root_for_surface(&self, surface_id: u32) -> Option<u32> {
        self.presentation_owner_root_surface_ids
            .get(self.surface_index(surface_id)?)
            .copied()
    }

    pub(in crate::compositor) fn visual_group_orders(&self) -> Vec<Option<u32>> {
        let mut orders = vec![None; self.surfaces.len()];
        for (group_order, group) in crate::compositor::render::visual_stack_groups(
            self.surfaces.as_ref(),
            self.popup_surface_ids.as_ref(),
        )
        .iter()
        .enumerate()
        {
            let Some(group_id) =
                crate::compositor::render::VisualStackGroup::id_for_order(group_order)
            else {
                continue;
            };
            for surface_index in group.surface_indices() {
                if let Some(order) = orders.get_mut(*surface_index) {
                    *order = Some(group_id.get());
                }
            }
        }
        orders
    }
}

impl CompositorState {
    /// The most recent fullscreen window in the scene being presented.
    pub(in crate::compositor) fn fullscreen_presentation_owner(&self) -> Option<u32> {
        let workspace = self
            .presenting_output
            .or(self.native_output_id)
            .and_then(|output| self.workspace_manager.output_workspace(output))
            .unwrap_or_else(|| self.active_workspace());
        self.fullscreen_owner_for_workspace(workspace, true)
    }

    pub(in crate::compositor) fn fullscreen_owner_for_scene_root(&self, root: u32) -> Option<u32> {
        if let Some(workspace) = self.regular_workspace_for_presentation_owner(root) {
            return self.fullscreen_owner_for_workspace(workspace, false);
        }
        self.fullscreen_presentation_owner()
    }

    fn fullscreen_owner_for_workspace(
        &self,
        workspace: crate::wm::WorkspaceId,
        include_special: bool,
    ) -> Option<u32> {
        self.fullscreen_presentation_roots
            .iter()
            .rev()
            .copied()
            .find(|&root| {
                self.surface_is_visible_in_active_scene(root)
                    && match self.regular_workspace_for_presentation_owner(root) {
                        Some(location) => location == workspace,
                        None => {
                            include_special
                                || self
                                    .special_workspace_for_presentation_owner(root)
                                    .is_none()
                        }
                    }
            })
    }

    pub(in crate::compositor) fn fullscreen_tree_presentation_metadata(
        &self,
    ) -> Option<SurfacePresentationMetadata> {
        let owner = self.fullscreen_presentation_owner()?;
        let mut metadata = SurfacePresentationMetadata::default();
        for surface in self.active_scene_surfaces() {
            if self.root_surface_id_for_surface(surface.surface_id) != owner {
                continue;
            }
            let Some(surface_metadata) = self
                .surface_resources
                .get(&surface.surface_id)
                .and_then(|surface| surface.data::<SurfaceData>())
                .map(|data| data.current_presentation())
            else {
                continue;
            };
            if surface_metadata.hint.is_async() {
                metadata.hint = surface_metadata.hint;
            }
            metadata.content_type = select_fullscreen_root_content_type(
                owner,
                surface.surface_id,
                surface_metadata.content_type,
                metadata.content_type,
            );
        }
        Some(metadata)
    }

    /// Returns generic geometry for a toplevel mode. Normal maps to output size here; managed
    /// X11 transitions must resolve Normal from the window's current or saved geometry.
    pub(in crate::compositor) fn window_geometry_for_mode(
        &self,
        mode: ToplevelMode,
    ) -> WindowGeometry {
        match mode {
            ToplevelMode::Normal => WindowGeometry::new(
                SurfacePlacement::root(),
                self.output_size.width,
                self.output_size.height,
            ),
            ToplevelMode::Maximized => self.maximized_window_geometry(),
            ToplevelMode::Fullscreen => self.fullscreen_window_geometry(),
        }
    }

    pub(in crate::compositor) fn window_geometry_for_surface_mode(
        &self,
        surface_id: u32,
        mode: ToplevelMode,
    ) -> WindowGeometry {
        // A window on another output's workspace maximizes and goes fullscreen
        // within that output.
        let location = self
            .window_id_for_surface(self.root_surface_id_for_surface(surface_id))
            .and_then(|window_id| self.workspace_owner_window_id(window_id))
            .and_then(|window_id| self.window(window_id))
            .and_then(|window| window.management)
            .map(|management| management.location());
        if mode == ToplevelMode::Maximized
            && self.target_decoration_mode_for_surface(surface_id, mode)
                == crate::compositor::decoration::types::DecorationMode::ServerSide
        {
            let usable = location.map_or_else(
                || self.usable_output_geometry(),
                |location| self.usable_output_geometry_for_location(location),
            );
            let titlebar = self.decoration_theme.metrics().titlebar_height as f64;
            let titlebar = titlebar.min(usable.height).max(0.0) as u32;
            return WindowGeometry::new(
                SurfacePlacement::absolute_root_at(
                    usable.x as i32,
                    (usable.y + f64::from(titlebar)) as i32,
                ),
                usable.width as u32,
                (usable.height as u32).saturating_sub(titlebar),
            );
        }
        match (mode, location) {
            (ToplevelMode::Maximized, Some(location)) => {
                self.maximized_window_geometry_for(location)
            }
            (ToplevelMode::Fullscreen, Some(location)) => {
                self.fullscreen_window_geometry_for(location)
            }
            _ => self.window_geometry_for_mode(mode),
        }
    }

    pub(in crate::compositor) fn maximized_window_geometry_for(
        &self,
        location: crate::wm::WorkspaceLocation,
    ) -> WindowGeometry {
        let usable = self.usable_output_geometry_for_location(location);
        WindowGeometry::new(
            SurfacePlacement::absolute_root_at(usable.x as i32, usable.y as i32),
            usable.width as u32,
            usable.height as u32,
        )
    }

    /// Fullscreen covers the whole output. The native output keeps its
    /// origin-anchored mode size; other outputs use their logical rectangle.
    pub(in crate::compositor) fn fullscreen_window_geometry_for(
        &self,
        location: crate::wm::WorkspaceLocation,
    ) -> WindowGeometry {
        let output = self
            .output_for_location(location)
            .filter(|output_id| Some(*output_id) != self.native_output_id())
            .and_then(|output_id| self.logical_output(output_id));
        let Some(output) = output else {
            return self.fullscreen_window_geometry();
        };
        let (width, height) = output.logical_size();
        WindowGeometry::new(
            SurfacePlacement::absolute_root_at(output.position.0, output.position.1),
            width.max(1) as u32,
            height.max(1) as u32,
        )
    }

    pub(in crate::compositor) fn maximized_window_geometry(&self) -> WindowGeometry {
        let usable = self.usable_output_geometry();
        WindowGeometry::new(
            SurfacePlacement::absolute_root_at(usable.x as i32, usable.y as i32),
            usable.width as u32,
            usable.height as u32,
        )
    }

    pub(in crate::compositor) fn fullscreen_window_geometry(&self) -> WindowGeometry {
        WindowGeometry::new(
            SurfacePlacement::absolute_root_at(0, 0),
            self.output_size.width,
            self.output_size.height,
        )
    }

    pub(in crate::compositor) fn set_fullscreen_presentation_owner(&mut self, surface_id: u32) {
        let changed = self.fullscreen_presentation_roots.last().copied() != Some(surface_id);
        if changed {
            self.invalidate_vrr_root(surface_id);
            self.fullscreen_presentation_roots
                .retain(|&root| root != surface_id);
            self.fullscreen_presentation_roots.push(surface_id);
        }
        self.refresh_presentation_feedback_eligibility();
        if changed && self.surface_tree_generation.is_none() {
            self.refresh_effect_scene_summary();
        }
        if crate::compositor::fullscreen::fullscreen_trace_enabled() {
            let event = if changed {
                "fullscreen_owner_set"
            } else {
                "fullscreen_owner_refreshed"
            };
            eprintln!(
                "oblivion-one fullscreen: event={event} root_surface_id={surface_id} reason=authoritative_mode_state"
            );
        }
    }

    pub(in crate::compositor) fn clear_fullscreen_presentation_owner(&mut self, surface_id: u32) {
        let previous_len = self.fullscreen_presentation_roots.len();
        self.fullscreen_presentation_roots
            .retain(|&root| root != surface_id);
        if self.fullscreen_presentation_roots.len() != previous_len {
            self.invalidate_vrr_root(surface_id);
            self.refresh_presentation_feedback_eligibility();
            if self.surface_tree_generation.is_none() {
                self.refresh_effect_scene_summary();
            }
            if crate::compositor::fullscreen::fullscreen_trace_enabled() {
                eprintln!(
                    "oblivion-one fullscreen: event=fullscreen_owner_cleared root_surface_id={surface_id} reason=authoritative_mode_or_lifecycle_transition"
                );
            }
        }
    }

    pub(in crate::compositor) fn refresh_fullscreen_presentation_owner(&mut self, surface_id: u32) {
        if self.fullscreen_presentation_roots.contains(&surface_id) {
            self.refresh_presentation_feedback_eligibility();
        }
    }

    pub(in crate::compositor) fn fullscreen_presentation_eligibility(
        &self,
    ) -> FullscreenPresentationEligibility {
        let Some(owner_root_surface_id) = self.fullscreen_presentation_owner() else {
            return FullscreenPresentationEligibility {
                owner: None,
                eligible: false,
                rejection: Some(FullscreenPresentationRejection::NoFullscreenOwner),
                fully_opaque: false,
                exactly_covers_output: false,
                overlays_visible: false,
                software_cursor_visible: false,
            };
        };
        let bounds =
            self.window_geometry_for_surface_mode(owner_root_surface_id, ToplevelMode::Fullscreen);
        let owner = FullscreenPresentationState {
            owner_root_surface_id,
            output_width: bounds.width,
            output_height: bounds.height,
        };
        let owner_has_toplevel = self
            .toplevel_surfaces
            .contains_key(&owner.owner_root_surface_id)
            || self
                .window_by_root_surface
                .contains_key(&owner.owner_root_surface_id);
        if !owner_has_toplevel {
            return FullscreenPresentationEligibility {
                owner: Some(owner),
                eligible: false,
                rejection: Some(FullscreenPresentationRejection::OwnerMissing),
                fully_opaque: false,
                exactly_covers_output: false,
                overlays_visible: false,
                software_cursor_visible: false,
            };
        };
        if !self.surface_is_visible_in_active_scene(owner.owner_root_surface_id) {
            return FullscreenPresentationEligibility {
                owner: Some(owner),
                eligible: false,
                rejection: Some(FullscreenPresentationRejection::OwnerMinimized),
                fully_opaque: false,
                exactly_covers_output: false,
                overlays_visible: false,
                software_cursor_visible: false,
            };
        }
        if self
            .toplevel_window_state(owner.owner_root_surface_id)
            .is_some_and(WindowState::is_minimized)
        {
            return FullscreenPresentationEligibility {
                owner: Some(owner),
                eligible: false,
                rejection: Some(FullscreenPresentationRejection::OwnerMinimized),
                fully_opaque: false,
                exactly_covers_output: false,
                overlays_visible: false,
                software_cursor_visible: false,
            };
        }
        let geometry = self
            .current_visual_root_window_geometry(owner.owner_root_surface_id)
            .unwrap_or_else(|| self.fullscreen_window_geometry());
        let exactly_covers_output = geometry.width == bounds.width
            && geometry.height == bounds.height
            && geometry.placement == bounds.placement;
        let overlays_visible = self.visible_fullscreen_overlay_count() > 0
            || self
                .focused_application_over_fullscreen(owner.owner_root_surface_id)
                .is_some();
        let root = self
            .active_scene_surface_index(owner.owner_root_surface_id)
            .and_then(|index| self.active_scene_surfaces().get(index));
        let viewport_compatibility = root.and_then(|surface| {
            surface.dmabuf_handle().map(|buffer| {
                direct_scanout_viewport_compatibility(
                    buffer.size(),
                    BufferSize::new(self.output_size.width, self.output_size.height)
                        .expect("configured output size is nonzero"),
                    surface.buffer_scale,
                    surface.buffer_transform,
                    surface.viewport_source,
                    surface.viewport_destination,
                )
            })
        });
        let transform_or_scale_compatible = viewport_compatibility
            .as_ref()
            .is_some_and(|compatibility| compatibility.is_ok());
        let fully_opaque = root
            .and_then(RenderableSurface::dmabuf_handle)
            .is_some_and(|buffer| {
                buffer.format().is_opaque_packed_rgb_scanout()
                    && buffer.size().width == self.output_size.width
                    && buffer.size().height == self.output_size.height
            })
            && root.is_some_and(|surface| {
                surface.alpha_is_identity()
                    && surface.visual_clip.is_none()
                    && surface
                        .render_placement
                        .is_none_or(|placement| placement == surface.placement)
                    && surface.placement == SurfacePlacement::absolute_root_at(0, 0)
            })
            && transform_or_scale_compatible;
        let software_cursor_visible = false;
        let rejection = if !exactly_covers_output {
            Some(FullscreenPresentationRejection::OwnerDoesNotCoverOutput)
        } else if overlays_visible {
            Some(FullscreenPresentationRejection::OverlayVisible)
        } else if !transform_or_scale_compatible {
            Some(FullscreenPresentationRejection::TransformOrScaleIncompatible)
        } else if !fully_opaque {
            Some(FullscreenPresentationRejection::OwnerOpacityUnknown)
        } else if software_cursor_visible {
            Some(FullscreenPresentationRejection::SoftwareCursorVisible)
        } else {
            None
        };
        FullscreenPresentationEligibility {
            owner: Some(owner),
            eligible: rejection.is_none(),
            rejection,
            fully_opaque,
            exactly_covers_output,
            overlays_visible,
            software_cursor_visible,
        }
    }

    pub(in crate::compositor) fn fullscreen_composition_plan(&self) -> FullscreenCompositionPlan {
        let eligibility = self.fullscreen_presentation_eligibility();
        self.fullscreen_composition_plan_for_eligibility(eligibility)
    }

    fn fullscreen_owner_composition_mode(
        &self,
        owner_root_surface_id: u32,
        exactly_covers_output: bool,
    ) -> FullscreenCompositionMode {
        if exactly_covers_output
            && self
                .active_scene_surface_index(owner_root_surface_id)
                .is_some()
            && self.surface_is_visible_in_active_scene(owner_root_surface_id)
            && !self
                .toplevel_window_state(owner_root_surface_id)
                .is_some_and(WindowState::is_minimized)
            && !self.presentation_animation_pending_for_root(owner_root_surface_id)
            && self.workspace_presentation.transition().is_none()
        {
            FullscreenCompositionMode::Dominant
        } else {
            FullscreenCompositionMode::Transitioning
        }
    }

    /// Suspend native wallpaper work only when the settled owner also proves
    /// opaque coverage. Fullscreen geometry alone does not hide transparency.
    pub(in crate::compositor) fn wallpaper_fullscreen_dominant(&self) -> bool {
        if self.workspace_overview_on_presenting_output() {
            return false;
        }
        let eligibility = self.fullscreen_presentation_eligibility();
        eligibility.owner.is_some_and(|owner| {
            self.fullscreen_owner_composition_mode(
                owner.owner_root_surface_id,
                eligibility.exactly_covers_output,
            )
            .is_dominant()
                && self.fullscreen_owner_proves_full_occlusion(
                    owner.owner_root_surface_id,
                    eligibility,
                )
        })
    }

    pub(in crate::compositor) fn fullscreen_unlock_uses_lock_backdrop(&self) -> bool {
        if self.session_lock.hides_content() || !self.session_lock.scenery.active()
            || self.workspace_overview_on_presenting_output()
            || !cfg!(feature = "wallpaper-runtime")
            || std::env::var_os("TYPHON_NATIVE_STATIC_WALLPAPER").is_some_and(|v| v == "0") {
            return false;
        }
        self.fullscreen_unlock_backdrop_for_eligibility(self.fullscreen_presentation_eligibility())
    }

    fn fullscreen_unlock_backdrop_for_eligibility(&self, eligibility: FullscreenPresentationEligibility) -> bool {
        if !eligibility.eligible || !eligibility.fully_opaque || !eligibility.exactly_covers_output {
            return false;
        }
        let Some(owner) = eligibility.owner else { return false; };
        let root = owner.owner_root_surface_id;
        if !self.fullscreen_owner_composition_mode(root, true).is_dominant() {
            return false;
        }
        let Some(window) = self.window_id_for_surface(root).and_then(|id| self.window(id)) else { return false; };
        window.canonical_opacity().is_opaque() && window.canonical_clip().is_unbounded()
            && self.fullscreen_owner_effects_preserve_full_occlusion(root)
    }

    fn fullscreen_composition_plan_for_eligibility(
        &self,
        eligibility: FullscreenPresentationEligibility,
    ) -> FullscreenCompositionPlan {
        if self.workspace_overview_on_presenting_output() {
            return FullscreenCompositionPlan::default();
        }
        let Some(owner) = eligibility.owner else {
            return FullscreenCompositionPlan::default();
        };
        let owner_root_surface_id = owner.owner_root_surface_id;
        let mode = self.fullscreen_owner_composition_mode(
            owner_root_surface_id,
            eligibility.exactly_covers_output,
        );
        let owner_occludes_underlays = mode.is_dominant()
            && self.fullscreen_owner_proves_full_occlusion(owner_root_surface_id, eligibility);
        let mut plan = FullscreenCompositionPlan {
            owner_root_surface_id: Some(owner_root_surface_id),
            mode,
            owner_occludes_underlays,
            ..FullscreenCompositionPlan::default()
        };
        if !mode.is_dominant() {
            return plan;
        }

        // For a strictly proven opaque fullscreen owner, the unlock backdrop
        // is the same native lock wallpaper, not the entire desktop stack.
        // Unknown opacity and translucent owners retain normal underlays.
        let lock_backdrop = !self.session_lock.hides_content() && self.session_lock.scenery.active()
            && cfg!(feature = "wallpaper-runtime")
            && !std::env::var_os("TYPHON_NATIVE_STATIC_WALLPAPER").is_some_and(|v| v == "0")
            && self.fullscreen_unlock_backdrop_for_eligibility(eligibility);
        let mut competing_content_above = false;
        let owner_index = self
            .active_scene_surface_index(owner_root_surface_id)
            .expect("dominant fullscreen owner is present in the active scene");
        let mut root_allowed = HashMap::default();
        let mut has_additional_owner_family = false;
        let owners = self.active_scene_presentation_owner_roots_in_order();
        debug_assert_eq!(owners.len(), self.active_scene_surfaces().len());
        for (index, &root) in owners.iter().enumerate() {
            let allowed = *root_allowed.entry(root).or_insert_with(|| {
                let is_layer = self.layer_surfaces.contains_key(&root);
                match self.fullscreen_root_classification(owner_root_surface_id, root) {
                    FullscreenRootClassification::OwnerFamily => {
                        plan.owner_family_roots.push(root);
                        has_additional_owner_family |= root != owner_root_surface_id;
                        true
                    }
                    FullscreenRootClassification::AllowedAboveFullscreen(reason) => {
                        if is_layer {
                            plan.allowed_layer_roots.push(root);
                        } else {
                            plan.allowed_application_roots.push(root);
                        }
                        plan.above_fullscreen_reason.get_or_insert(reason);
                        competing_content_above |= !reason.is_secondary_work();
                        true
                    }
                    FullscreenRootClassification::CulledByFullscreen(reason) => {
                        if !plan.owner_occludes_underlays && !lock_backdrop
                            && index < owner_index
                            && reason != FullscreenCulledRootReason::LayerTop
                        {
                            plan.composition_underlay_roots.push(root);
                            true
                        } else {
                            if is_layer {
                                plan.culled_layer_roots += 1;
                            } else if self.window_id_for_surface(root).is_some() {
                                plan.culled_application_roots += 1;
                            }
                            false
                        }
                    }
                }
            });
            plan.culled_surface_count += usize::from(!allowed);
        }
        let popup_visible = !self.active_scene_popup_surface_ids().is_empty();
        plan.solitary_owner_only = !self.session_lock.scenery.active()
            && !has_additional_owner_family
            && !popup_visible
            && plan.allowed_application_roots.is_empty()
            && plan.allowed_layer_roots.is_empty()
            && plan.composition_underlay_roots.is_empty();
        plan.cadence_owner_only = !self.session_lock.scenery.active()
            && !competing_content_above && plan.composition_underlay_roots.is_empty();
        plan
    }

    fn fullscreen_owner_proves_full_occlusion(
        &self,
        owner_root_surface_id: u32,
        eligibility: FullscreenPresentationEligibility,
    ) -> bool {
        // The canonical fullscreen buffer is opaque, but the authenticated
        // unlock presentation is not. Never cull the wallpaper/underlays
        // based on the previous frame's opacity during this transition.
        if (!self.session_lock.hides_content() && self.session_lock.scenery.active())
            || !eligibility.exactly_covers_output
            || self.presentation_animation_pending_for_root(owner_root_surface_id)
        {
            return false;
        }

        let Some(geometry) = self.current_visual_root_window_geometry(owner_root_surface_id) else {
            return false;
        };
        if geometry.width != self.output_size.width
            || geometry.height != self.output_size.height
            || geometry.placement.root_mode != RootPlacementMode::Absolute
            || geometry.placement.local_x != 0
            || geometry.placement.local_y != 0
        {
            return false;
        }
        let Some(presented_geometry) =
            self.presented_visual_root_window_geometry(owner_root_surface_id)
        else {
            return false;
        };
        if presented_geometry.width != geometry.width
            || presented_geometry.height != geometry.height
            || presented_geometry.placement != geometry.placement
        {
            return false;
        }

        let Some(owner_surface) = self
            .active_scene_surface_index(owner_root_surface_id)
            .and_then(|index| self.active_scene_surfaces().get(index))
        else {
            return false;
        };
        // A modified root does not invalidate independent opaque coverage
        // supplied by the surface tree. Keep the direct-buffer shortcut strict.
        let direct_root_coverage = eligibility.fully_opaque
            && owner_surface.visual_clip.is_none()
            && owner_surface.render_target_size.is_none()
            && owner_surface.content_uv_extent.is_none()
            && owner_surface.width == self.output_size.width
            && owner_surface.height == self.output_size.height
            && owner_surface
                .render_placement
                .is_none_or(|placement| placement == owner_surface.placement)
            && owner_surface.placement == SurfacePlacement::absolute_root_at(0, 0);

        let Some(window_id) = self.window_id_for_surface(owner_root_surface_id) else {
            return false;
        };
        let Some(window) = self.window(window_id) else {
            return false;
        };
        if !window.canonical_opacity().is_opaque() || !window.canonical_clip().is_unbounded() {
            return false;
        }

        let Some(scene_node_id) = self.presentation_scene_node_id_for_root(owner_root_surface_id)
        else {
            return false;
        };
        // Sparse presentation properties in a published snapshot mean identity;
        // no snapshot means the currently presented state is unknown.
        if self.presented_presentation.is_none() {
            return false;
        }
        let geometry_identity =
            !self.presented_presentation_geometry_is_non_identity_for_scene_node(scene_node_id);
        let opacity_identity =
            !self.presented_presentation_opacity_is_non_identity_for_scene_node(scene_node_id);
        let clip_unbounded = self
            .presented_presentation_clip_for_scene_node(scene_node_id)
            .is_unbounded();
        geometry_identity
            && opacity_identity
            && clip_unbounded
            && (direct_root_coverage
                || self.fullscreen_tree_proves_opaque_coverage(owner_root_surface_id))
            && self.fullscreen_owner_effects_preserve_full_occlusion(owner_root_surface_id)
    }

    /// Visual coverage is independent of KMS buffer import and format eligibility.
    /// Use the same logical target coordinates as the active scene; a buffer
    /// without alpha or a committed opaque region is sufficient for composition.
    fn fullscreen_tree_proves_opaque_coverage(&self, owner: u32) -> bool {
        use crate::effects::EffectRect;
        let surfaces = self.active_scene_surfaces();
        let targets = self.active_scene_render_targets();
        let owners = self.active_scene_presentation_owner_roots_in_order();
        if surfaces.len() != targets.len() || surfaces.len() != owners.len() {
            return false;
        }
        let output = SurfaceTargetRect::new(0, 0, self.output_size.width, self.output_size.height);
        let Some(output_rect) = EffectRect::new(0, 0, output.width(), output.height()) else {
            return false;
        };
        if self
            .active_scene_surface_index(owner)
            .and_then(|index| surfaces.get(index))
            .is_some_and(|surface| self.window_corner_mask_for_root(surface).is_some())
        {
            return false;
        }
        if self.replacement_effect_instances().any(|instance| {
            matches!(instance.anchor, crate::compositor::EffectAnchor::ReplaceSurface(id)
                if id != owner && self.root_surface_id_for_surface(id) == owner
                    && self.active_scene_surface_index(id).is_some())
        }) {
            return false;
        }
        let key = (
            self.frame_visibility_epoch,
            owner,
            output.width(),
            output.height(),
        );
        if let Some((cached_key, result)) = self.fullscreen_tree_coverage_cache.get()
            && cached_key == key
        {
            return result;
        }
        let result = self.fullscreen_tree_raw_coverage(
            owner,
            output,
            output_rect,
            RenderableSurface::opaque_region_ref,
        );
        self.fullscreen_tree_coverage_cache.set(Some((key, result)));
        result
    }

    fn fullscreen_tree_raw_coverage<'a>(
        &'a self,
        owner: u32,
        output: SurfaceTargetRect,
        output_rect: crate::effects::EffectRect,
        opaque_region: impl Fn(&'a RenderableSurface) -> &'a SurfaceOpaqueRegion,
    ) -> bool {
        use crate::effects::{EffectRect, occlusion_rect_fully_covered};
        let surfaces = self.active_scene_surfaces();
        let targets = self.active_scene_render_targets();
        let owners = self.active_scene_presentation_owner_roots_in_order();
        let mut covers = smallvec::SmallVec::<[EffectRect; 8]>::new();
        for ((surface, &target), &root) in surfaces.iter().zip(targets).zip(owners) {
            if root != owner
                || self.root_surface_id_for_surface(surface.surface_id) != owner
                || !surface.alpha_is_identity()
                || surface.visual_clip.is_some()
                || self
                    .active_scene_popup_surface_ids()
                    .contains(&surface.surface_id)
            {
                continue;
            }
            let Some(visible) = target.intersection(output) else {
                continue;
            };
            let opaque = surface.effective_alpha_capability()
                == crate::blur_policy::SurfaceAlphaCapability::Opaque;
            let region = opaque_region(surface);
            // Fully opaque content remains opaque when scaled or cropped.
            // UVs outside the source may leave destination pixels uncovered.
            if !surface.content_uv_extent.is_none_or(|uv| {
                uv.width.is_finite()
                    && uv.height.is_finite()
                    && uv.width > 0.0
                    && uv.height > 0.0
                    && uv.width <= 1.0
                    && uv.height <= 1.0
            }) {
                continue;
            }
            if opaque || matches!(region, SurfaceOpaqueRegion::Full) {
                if visible == output {
                    return true;
                }
                if let Some(rect) =
                    EffectRect::new(visible.x(), visible.y(), visible.width(), visible.height())
                {
                    covers.push(rect);
                }
            } else if let SurfaceOpaqueRegion::Partial(rects) = region {
                // Partial regions are expressed in committed local coordinates.
                // Do not translate them through an unproven scaling or crop.
                if rects.len() > 16
                    || surface.content_uv_extent.is_some()
                    || target.width() != surface.width
                    || target.height() != surface.height
                {
                    continue;
                }
                for rect in rects {
                    let local = SurfaceTargetRect::new(
                        target.x().saturating_add(rect.x()),
                        target.y().saturating_add(rect.y()),
                        rect.width(),
                        rect.height(),
                    );
                    if let Some(covered) = local.intersection(visible)
                        && let Some(rect) = EffectRect::new(
                            covered.x(),
                            covered.y(),
                            covered.width(),
                            covered.height(),
                        )
                    {
                        if covered == output {
                            return true;
                        }
                        covers.push(rect);
                    }
                }
            }
            // Bound fragmented-client work; never approximate a region by its bounds.
            if covers.len() > 32 {
                return false;
            }
        }
        !covers.is_empty() && occlusion_rect_fully_covered(output_rect, &covers)
    }

    fn fullscreen_owner_effects_preserve_full_occlusion(&self, owner_root_surface_id: u32) -> bool {
        let mut replacements = self.replacement_effect_instances().peekable();
        if replacements.peek().is_none() {
            return true;
        }

        let active_surfaces = self.active_scene_surfaces();
        let output_bounds =
            crate::effects::EffectRect::new(0, 0, self.output_size.width, self.output_size.height)
                .expect("configured output size is nonzero");
        let mut visual_groups = None;
        let mut owner_visual_group = None;
        let mut registry = None;

        for instance in replacements {
            let crate::compositor::EffectAnchor::ReplaceSurface(surface_id) = instance.anchor
            else {
                continue;
            };
            if !active_surfaces
                .iter()
                .any(|surface| surface.surface_id == surface_id)
                || !instance.region.intersects_rect(output_bounds)
            {
                continue;
            }

            let effect_root = self.root_surface_id_for_surface(surface_id);
            let affects_owner = if surface_id == owner_root_surface_id {
                true
            } else if instance.anchor_scope == crate::compositor::EffectAnchorScope::VisualGroup {
                if effect_root == owner_root_surface_id {
                    true
                } else {
                    let groups = visual_groups.get_or_insert_with(|| {
                        crate::compositor::visual_stack_groups(
                            active_surfaces,
                            self.active_scene_popup_surface_ids(),
                        )
                    });
                    let current_effect_group = Self::visual_group_for_surface_in_groups(
                        active_surfaces,
                        groups,
                        surface_id,
                    );
                    let owner_group = *owner_visual_group.get_or_insert_with(|| {
                        Self::visual_group_for_surface_in_groups(
                            active_surfaces,
                            groups,
                            owner_root_surface_id,
                        )
                    });
                    match (instance.visual_group, current_effect_group, owner_group) {
                        (Some(resolved), Some(current), Some(owner)) if resolved == current => {
                            current == owner
                        }
                        (Some(_), Some(_), Some(_)) => {
                            // A resolved group that disagrees with the active scene is
                            // ambiguous, so it cannot support an occlusion proof.
                            return false;
                        }
                        _ => {
                            // Missing group identity makes an active group-scoped
                            // replacement impossible to map reliably.
                            return false;
                        }
                    }
                }
            } else {
                false
            };
            if !affects_owner {
                continue;
            }

            let registry = registry.get_or_insert_with(|| self.trusted_effect_registry.current());
            let Some(program) = registry.effect_for_program(instance.program) else {
                // A replacement with missing trusted program metadata has no
                // formal opacity guarantee.
                return false;
            };
            if program.program.program.alpha_mode != crate::effects::EffectAlphaMode::Opaque {
                return false;
            }
            let uncovered_output = crate::effects::EffectRegion::from_rect(output_bounds)
                .subtract(&instance.region.intersect_rect(output_bounds));
            if !uncovered_output.is_empty() {
                // ReplaceSurface skips its target composition range. An opaque
                // graph only proves full output opacity when its region covers
                // every pixel of the fullscreen output.
                return false;
            }
            // The effect graph copies this trusted alpha mode to its final
            // composite pass, where Opaque forces output alpha to one.
        }

        true
    }

    pub(in crate::compositor) fn fullscreen_root_classification(
        &self,
        owner_root_surface_id: u32,
        root_surface_id: u32,
    ) -> FullscreenRootClassification {
        if self.root_belongs_to_fullscreen_owner_family(owner_root_surface_id, root_surface_id) {
            return FullscreenRootClassification::OwnerFamily;
        }
        if self.surface_role(root_surface_id) == SurfaceRole::DragIcon {
            return FullscreenRootClassification::AllowedAboveFullscreen(
                FullscreenAboveFullscreenReason::DragIcon,
            );
        }
        if self.surface_role(root_surface_id) == SurfaceRole::InputPopup {
            return FullscreenRootClassification::AllowedAboveFullscreen(
                FullscreenAboveFullscreenReason::InputPopup,
            );
        }
        if let Some(role) = self.layer_surfaces.get(&root_surface_id) {
            return match role.committed.layer {
                Layer::Overlay | Layer::SessionLock => {
                    FullscreenRootClassification::AllowedAboveFullscreen(
                        FullscreenAboveFullscreenReason::LayerOverlay,
                    )
                }
                Layer::Background => FullscreenRootClassification::CulledByFullscreen(
                    FullscreenCulledRootReason::LayerBackground,
                ),
                Layer::Bottom => FullscreenRootClassification::CulledByFullscreen(
                    FullscreenCulledRootReason::LayerBottom,
                ),
                Layer::Top => FullscreenRootClassification::CulledByFullscreen(
                    FullscreenCulledRootReason::LayerTop,
                ),
            };
        }
        let Some(window_id) = self.window_id_for_surface(root_surface_id) else {
            return FullscreenRootClassification::CulledByFullscreen(
                FullscreenCulledRootReason::GlobalContent,
            );
        };
        if matches!(
            self.scene_work_owner_for_window(window_id),
            SceneWorkOwner::Location(crate::wm::WorkspaceLocation::Special(_))
        ) {
            return FullscreenRootClassification::AllowedAboveFullscreen(
                FullscreenAboveFullscreenReason::SpecialWorkspaceApplication,
            );
        }
        let stack_layer = self
            .window(window_id)
            .map(|window| window.stack_layer)
            .unwrap_or(DesktopStackLayer::Normal);
        if matches!(
            stack_layer,
            DesktopStackLayer::Normal | DesktopStackLayer::Popup
        ) && self
            .focused_application_over_fullscreen(owner_root_surface_id)
            .is_some_and(|app| self.root_belongs_to_fullscreen_owner_family(app, root_surface_id))
        {
            return FullscreenRootClassification::AllowedAboveFullscreen(
                FullscreenAboveFullscreenReason::FocusedApplication,
            );
        }
        match stack_layer {
            DesktopStackLayer::Notification => {
                FullscreenRootClassification::AllowedAboveFullscreen(
                    FullscreenAboveFullscreenReason::ApplicationNotification,
                )
            }
            DesktopStackLayer::Overlay => FullscreenRootClassification::AllowedAboveFullscreen(
                FullscreenAboveFullscreenReason::ApplicationOverlay,
            ),
            DesktopStackLayer::Above => FullscreenRootClassification::AllowedAboveFullscreen(
                FullscreenAboveFullscreenReason::ApplicationAbove,
            ),
            DesktopStackLayer::Popup => FullscreenRootClassification::CulledByFullscreen(
                FullscreenCulledRootReason::OrdinaryApplicationPopup,
            ),
            DesktopStackLayer::Normal => FullscreenRootClassification::CulledByFullscreen(
                FullscreenCulledRootReason::RegularApplication,
            ),
        }
    }

    pub(in crate::compositor) fn focused_application_over_fullscreen(
        &self,
        owner_root_surface_id: u32,
    ) -> Option<u32> {
        let focused_window_id = self.canonical_scene_owner_window_id(self.focused_window_id?)?;
        let focused = self.window(focused_window_id)?;
        let fullscreen = self.window(self.window_id_for_surface(owner_root_surface_id)?)?;
        let workspace = focused.management?.regular_workspace()?;
        (focused.stack_layer == DesktopStackLayer::Normal
            && fullscreen.management?.regular_workspace() == Some(workspace)
            && !self.root_belongs_to_fullscreen_owner_family(
                owner_root_surface_id,
                focused.root_surface_id,
            )
            && self.window_is_visible_in_active_scene(focused_window_id))
        .then_some(focused.root_surface_id)
    }

    pub(in crate::compositor) fn root_belongs_to_fullscreen_owner_family(
        &self,
        owner_root_surface_id: u32,
        root_surface_id: u32,
    ) -> bool {
        if owner_root_surface_id == root_surface_id {
            return true;
        }
        let Some(owner_window_id) = self.window_id_for_surface(owner_root_surface_id) else {
            return false;
        };
        let Some(candidate_window_id) = self.window_id_for_surface(root_surface_id) else {
            return false;
        };
        let owner_id = self
            .canonical_scene_owner_window_id(owner_window_id)
            .unwrap_or(owner_window_id);
        let candidate_id = self
            .canonical_scene_owner_window_id(candidate_window_id)
            .unwrap_or(candidate_window_id);
        owner_id == candidate_id
    }

    fn fullscreen_render_plan_metrics_for_plan(
        &self,
        plan: &FullscreenCompositionPlan,
        eligibility: FullscreenPresentationEligibility,
    ) -> FullscreenRenderPlanMetrics {
        let wallpaper_culled = plan.mode.is_dominant()
            && self
                .active_scene_presentation_owner_roots_in_order()
                .iter()
                .any(|root_surface_id| {
                    self.layer_surfaces
                        .get(root_surface_id)
                        .is_some_and(|role| role.committed.layer == Layer::Background)
                        && !plan.allows_composition_root(*root_surface_id)
                });
        FullscreenRenderPlanMetrics {
            fullscreen_active: plan.owner_root_surface_id.is_some(),
            owner_root_surface_id: plan.owner_root_surface_id,
            fullscreen_composition_active: plan.mode.is_dominant(),
            fullscreen_transition_pending: plan
                .owner_root_surface_id
                .is_some_and(|owner| self.presentation_animation_pending_for_root(owner)
                    || self.session_lock.scenery.active()),
            solitary_tree_active: plan.solitary_owner_only,
            cadence_owner_active: plan.cadence_owner_only,
            culled_surface_count: plan.culled_surface_count,
            wallpaper_culled,
            visible_overlay_count: self.visible_fullscreen_overlay_count(),
            fullscreen_allowed_application_roots: plan.allowed_application_roots.len(),
            fullscreen_allowed_layer_roots: plan.allowed_layer_roots.len(),
            fullscreen_culled_application_roots: plan.culled_application_roots,
            fullscreen_culled_layer_roots: plan.culled_layer_roots,
            fullscreen_above_reason: plan.above_fullscreen_reason,
            rejection: eligibility.rejection,
        }
    }

    /// The fullscreen cadence owner's root and the newest commit sequence
    /// among its presented surfaces, while only secondary work sits beside it.
    pub(in crate::compositor) fn fullscreen_cadence_owner_content(&self) -> Option<(u32, u64)> {
        let plan = self.fullscreen_composition_plan();
        self.fullscreen_cadence_owner_content_for_plan(&plan)
    }

    fn fullscreen_cadence_owner_content_for_plan(
        &self,
        plan: &FullscreenCompositionPlan,
    ) -> Option<(u32, u64)> {
        // Static fullscreen clients must not throttle the compositor's
        // own unlock animation to the client's commit cadence.
        if self.session_lock.scenery.active() || !plan.cadence_owner_only {
            return None;
        }
        let owner = plan.owner_root_surface_id?;
        let sequence = self
            .active_scene_surfaces()
            .iter()
            .zip(self.active_scene_presentation_owner_roots_in_order())
            .filter(|(_, root)| **root == owner)
            .map(|(surface, _)| surface.commit_sequence.get())
            .max()?;
        Some((owner, sequence))
    }

    /// Only return receipt evidence for the exact active owner content.
    /// The caller already resolved the fullscreen cadence owner.
    pub(in crate::compositor) fn fullscreen_owner_commit_receipt_ns(
        &self,
        root: u32,
        sequence: u64,
    ) -> Option<u64> {
        let surface = self.active_scene_surfaces().iter().find(|surface| {
            surface.commit_sequence.get() == sequence
                && self.presentation_owner_root_for_surface(surface.surface_id) == root
        })?;
        let publication = self.surface_publications.get(&surface.surface_id)?;
        if publication.latest_published != Some(surface.commit_sequence) {
            return None;
        }
        publication.latest_published_received_at_ns
    }

    pub(in crate::compositor) fn fullscreen_render_plan_metrics(
        &self,
    ) -> FullscreenRenderPlanMetrics {
        let eligibility = self.fullscreen_presentation_eligibility();
        let plan = self.fullscreen_composition_plan_for_eligibility(eligibility);
        self.fullscreen_render_plan_metrics_for_plan(&plan, eligibility)
    }

    // Focus can change without changing window pixels. Only game/rule
    // transitions need to invalidate the cached VRR prediction and request
    // a new presentation state; ordinary desktop focus remains cheap.
    pub(in crate::compositor) fn vrr_focus_relevant(&self, id: WindowId) -> bool {
        let Some(window) = self.canonical_scene_owner_window_id(id).and_then(|id| self.window(id)) else {
            return false;
        };
        let rule = window.metadata.app_id.as_deref().and_then(|app| self.app_vrr_rules.get(app));
        rule.is_some_and(|rule| matches!(rule, crate::compositor::VrrPolicy::On | crate::compositor::VrrPolicy::Off))
            || self.surface_resources.get(&window.root_surface_id)
                .and_then(|surface| surface.data::<SurfaceData>())
                .is_some_and(|data| data.current_presentation().content_type == SurfaceContentType::Game)
    }

    /// Resolve the cadence owner independently from fullscreen composition.
    /// Windowed eligibility never changes occlusion, tearing or direct-scanout.
    pub(in crate::compositor) fn vrr_scene_root(
        &self, metrics: FullscreenRenderPlanMetrics,
    ) -> (Option<u32>, bool) {
        let viewport = self.presenting_output_viewport().and_then(|(x,y,w,h)| {
            Some(SurfaceTargetRect::new(x,y,u32::try_from(w).ok()?,u32::try_from(h).ok()?))
        });
        self.vrr_scene_root_in_viewport(metrics, viewport)
    }

    fn vrr_scene_root_in_viewport(
        &self, metrics: FullscreenRenderPlanMetrics, viewport: Option<SurfaceTargetRect>,
    ) -> (Option<u32>, bool) {
        use crate::compositor::VrrPolicy;
        if self.session_lock.hides_content() || self.session_lock.scenery.active()
            || self.workspace_overview_on_presenting_output()
            || self.workspace_presentation.transition().is_some()
            || self.special_workspace_presentation_active()
        {
            return (None, true);
        }
        let roots = self.active_scene_presentation_owner_roots_in_order();
        let targets = self.active_scene_render_targets();
        let visible = |index: usize| viewport.is_none_or(|output| {
            targets.get(index).is_some_and(|target| target.intersects(output))
        });
        let root_visible = |root| roots.iter().enumerate().any(|(index,&candidate)| candidate == root && visible(index));
        let rule = |root| self.window_id_for_surface(root)
            .and_then(|id| self.window(id))
            .and_then(|window| window.metadata.app_id.as_deref())
            .and_then(|id| self.app_vrr_rules.get(id).copied());
        // A focused application on another output cannot nominate or veto
        // this output. Preserve independent fullscreen ownership on each head.
        let focused = self.focused_window_id
            .and_then(|id| self.canonical_scene_owner_window_id(id))
            .and_then(|id| self.window(id))
            .filter(|window| !window.state.is_minimized() && root_visible(window.root_surface_id))
            .filter(|_| self.presenting_output.or(self.native_output_id)
                .zip(self.workspace_manager.focused_output()).is_none_or(|(a,b)| a == b));
        if focused.is_some_and(|window| rule(window.root_surface_id) == Some(VrrPolicy::Off)) {
            return (None, true);
        }
        if metrics.cadence_owner_active {
            let root = metrics.owner_root_surface_id;
            if root.is_some_and(|root| rule(root) == Some(VrrPolicy::Off)) {
                return (None, true);
            }
            return (root, false);
        }
        let Some(window) = focused else { return (None, false); };
        let root = window.root_surface_id;
        // Do not pace an obscured fullscreen tree, transient popup, shell
        // focus, interactive move/resize, or an animating window.
        if metrics.fullscreen_active
            || window.stack_layer != DesktopStackLayer::Normal
            || self.has_pending_interactive_visual_work()
            || self.window_interaction_active()
            || self.presentation_animation_pending_for_root(root)
            || self.focused_surface.as_ref().is_some_and(|surface| {
                self.layer_surfaces.contains_key(&self.root_surface_id_for_surface(compositor_surface_id(surface)))
            })
            || self.active_scene_popup_surface_ids().iter().any(|&popup| {
                self.active_scene_surface_index(popup).is_none_or(visible)
            })
        {
            return (None, false);
        }
        let game_hint = self.surface_resources.get(&root)
            .and_then(|surface| surface.data::<SurfaceData>())
            .is_some_and(|data| data.current_presentation().content_type == SurfaceContentType::Game);
        if !crate::display_vrr::windowed_vrr_requested(rule(root), game_hint) {
            return (None, false);
        }
        // Require the last managed application in painter order to belong
        // to this owner; a higher competing app must not be throttled.
        let topmost = roots.iter().enumerate().rev().find_map(|(index,&candidate)| {
            if !visible(index) { return None; }
            let id = self.window_id_for_surface(candidate)?;
            let owner_id = self.canonical_scene_owner_window_id(id)?;
            self.window(owner_id).map(|w| w.root_surface_id)
        });
        if topmost != Some(root) {
            return (None, false);
        }
        (Some(root), false)
    }

    pub(in crate::compositor) fn vrr_owner_content(&self, root: u32) -> Option<(u32, u64)> {
        let viewport = self.presenting_output_viewport().and_then(|(x,y,w,h)| {
            Some(SurfaceTargetRect::new(x,y,u32::try_from(w).ok()?,u32::try_from(h).ok()?))
        });
        let sequence = self.active_scene_surfaces().iter()
            .zip(self.active_scene_presentation_owner_roots_in_order())
            .zip(self.active_scene_render_targets())
            .filter(|((_, owner), target)| **owner == root && viewport.is_none_or(|output| target.intersects(output)))
            .map(|((surface, _), _)| surface.commit_sequence.get())
            .max()?;
        Some((root, sequence))
    }

    /// Resolve both scheduler observations from one immutable scene analysis.
    /// No plan is retained across calls or across changes of presenting output.
    pub(in crate::compositor) fn fullscreen_scheduler_observation(
        &self,
    ) -> (FullscreenRenderPlanMetrics, Option<(u32, u64)>) {
        let eligibility = self.fullscreen_presentation_eligibility();
        let plan = self.fullscreen_composition_plan_for_eligibility(eligibility);
        (
            self.fullscreen_render_plan_metrics_for_plan(&plan, eligibility),
            self.fullscreen_cadence_owner_content_for_plan(&plan),
        )
    }

    /// One-line account of every input to the fullscreen composition plan,
    /// for the `native.fullscreen_plan` trace: which condition keeps the
    /// owner from being solitary or the cadence owner.
    pub(in crate::compositor) fn fullscreen_plan_diagnostic(&self) -> String {
        let eligibility = self.fullscreen_presentation_eligibility();
        let Some(owner) = eligibility.owner else {
            return "owner=none".to_owned();
        };
        let owner_id = owner.owner_root_surface_id;
        let owner_present = self
            .active_scene_surfaces()
            .iter()
            .any(|surface| surface.surface_id == owner_id);
        let owner_visible = self.surface_is_visible_in_active_scene(owner_id);
        let animation_pending = self.presentation_animation_pending_for_root(owner_id);
        let workspace_transition = self.workspace_presentation.transition().is_some();
        let geometry = self.current_visual_root_window_geometry(owner_id);
        let popups = self.active_scene_popup_surface_ids().len();
        let plan = self.fullscreen_composition_plan_for_eligibility(eligibility);
        let label = |root: &u32| -> String {
            if let Some(role) = self.layer_surfaces.get(root) {
                format!("{root}:layer:{:?}:{}", role.committed.layer, role.namespace)
            } else {
                let app_id = self
                    .window_id_for_surface(*root)
                    .and_then(|window_id| self.window(window_id))
                    .and_then(|window| window.metadata.app_id.clone())
                    .unwrap_or_else(|| "?".to_owned());
                format!("{root}:app:{app_id}")
            }
        };
        let list = |roots: &[u32]| -> String {
            let mut labels = roots.iter().take(6).map(label).collect::<Vec<_>>();
            if roots.len() > 6 {
                labels.push(format!("+{}", roots.len() - 6));
            }
            format!("[{}]", labels.join(","))
        };
        format!(
            "owner={} rejection={} covers={} geometry={} present={} visible={} animation_pending={} workspace_transition={} dominant={} occludes_underlays={} solitary={} cadence_owner={} popups={} owner_family={} allowed_apps={} allowed_layers={} underlays={} above_reason={}",
            label(&owner_id),
            eligibility
                .rejection
                .map_or("none", |rejection| rejection.as_str()),
            eligibility.exactly_covers_output,
            geometry.map_or_else(
                || "none".to_owned(),
                |geometry| format!(
                    "{}x{}@{},{}:{:?}",
                    geometry.width,
                    geometry.height,
                    geometry.placement.local_x,
                    geometry.placement.local_y,
                    geometry.placement.root_mode
                )
            ),
            owner_present,
            owner_visible,
            animation_pending,
            workspace_transition,
            plan.mode.is_dominant(),
            plan.owner_occludes_underlays,
            plan.solitary_owner_only,
            plan.cadence_owner_only,
            popups,
            list(&plan.owner_family_roots),
            list(&plan.allowed_application_roots),
            list(&plan.allowed_layer_roots),
            list(&plan.composition_underlay_roots),
            plan.above_fullscreen_reason
                .map_or("none", |reason| reason.as_str()),
        )
    }

    pub(in crate::compositor) fn native_frame_renderable_surfaces(
        &self,
    ) -> Cow<'_, [RenderableSurface]> {
        self.native_frame_renderable_surfaces_with_composition_plan()
            .0
    }

    pub(in crate::compositor) fn native_frame_renderable_surfaces_with_metrics(
        &self,
    ) -> (Cow<'_, [RenderableSurface]>, FullscreenRenderPlanMetrics) {
        let (surfaces, _, metrics) = self.native_frame_renderable_surfaces_with_composition_plan();
        (surfaces, metrics)
    }

    pub(in crate::compositor) fn native_frame_renderable_surfaces_with_scene_nodes_and_composition_plan(
        &self,
    ) -> (
        Cow<'_, [RenderableSurface]>,
        Cow<'_, [SceneNodeId]>,
        FullscreenCompositionPlan,
        FullscreenRenderPlanMetrics,
    ) {
        let scene = self.canonical_presentation_scene();
        (
            scene.surfaces,
            scene.scene_node_ids,
            scene.fullscreen_plan,
            scene.visibility,
        )
    }

    pub(in crate::compositor) fn canonical_presentation_scene(
        &self,
    ) -> CanonicalPresentationScene<'_> {
        let surfaces: Cow<'_, [RenderableSurface]> = Cow::Borrowed(self.active_scene_surfaces());
        let scene_nodes: Cow<'_, [SceneNodeId]> =
            Cow::Borrowed(self.active_scene_surface_scene_nodes_in_order());
        let owner_roots: Cow<'_, [u32]> =
            Cow::Borrowed(self.active_scene_presentation_owner_roots_in_order());
        let surface_origins: Cow<'_, [(i32, i32)]> =
            Cow::Borrowed(self.active_scene_surface_origins());
        let cached_render_targets = Some(self.active_scene_render_targets());
        let popup_surface_ids: Cow<'_, [u32]> =
            Cow::Borrowed(self.active_scene_popup_surface_ids());
        debug_assert_eq!(surfaces.len(), scene_nodes.len());
        debug_assert_eq!(surfaces.len(), owner_roots.len());
        debug_assert_eq!(surfaces.len(), surface_origins.len());
        debug_assert_eq!(surfaces.len(), self.active_scene_render_targets().len());
        let eligibility = self.fullscreen_presentation_eligibility();
        let plan = self.fullscreen_composition_plan_for_eligibility(eligibility);
        let metrics = self.fullscreen_render_plan_metrics_for_plan(&plan, eligibility);
        if !plan.mode.is_dominant() {
            return CanonicalPresentationScene {
                surfaces,
                scene_node_ids: scene_nodes,
                presentation_owner_root_surface_ids: owner_roots,
                surface_origins,
                cached_render_targets,
                popup_surface_ids,
                fullscreen_plan: plan,
                visibility: metrics,
            };
        }

        let has_culled_surfaces = owner_roots
            .iter()
            .any(|owner_root| !plan.allows_composition_root(*owner_root));
        if !has_culled_surfaces {
            return CanonicalPresentationScene {
                surfaces,
                scene_node_ids: scene_nodes,
                presentation_owner_root_surface_ids: owner_roots,
                surface_origins,
                cached_render_targets,
                popup_surface_ids,
                fullscreen_plan: plan,
                visibility: metrics,
            };
        }

        let mut filtered_surfaces = Vec::with_capacity(surfaces.len());
        let mut filtered_scene_nodes = Vec::with_capacity(scene_nodes.len());
        let mut filtered_owner_roots = Vec::with_capacity(owner_roots.len());
        for index in 0..surfaces.len() {
            if plan.allows_composition_root(owner_roots[index]) {
                filtered_surfaces.push(surfaces[index].clone());
                filtered_scene_nodes.push(scene_nodes[index]);
                filtered_owner_roots.push(owner_roots[index]);
            }
        }
        let filtered_origins = render::surface_origins(&filtered_surfaces);
        CanonicalPresentationScene {
            surfaces: Cow::Owned(filtered_surfaces),
            scene_node_ids: Cow::Owned(filtered_scene_nodes),
            presentation_owner_root_surface_ids: Cow::Owned(filtered_owner_roots),
            surface_origins: Cow::Owned(filtered_origins),
            cached_render_targets: None,
            popup_surface_ids,
            fullscreen_plan: plan,
            visibility: metrics,
        }
    }

    pub(in crate::compositor) fn native_frame_renderable_surfaces_with_composition_plan(
        &self,
    ) -> (
        Cow<'_, [RenderableSurface]>,
        FullscreenCompositionPlan,
        FullscreenRenderPlanMetrics,
    ) {
        let (surfaces, _, plan, metrics) =
            self.native_frame_renderable_surfaces_with_scene_nodes_and_composition_plan();
        (surfaces, plan, metrics)
    }

    pub(in crate::compositor) fn apply_presentation_to_native_frame_surfaces<'a>(
        &self,
        surfaces: Cow<'a, [RenderableSurface]>,
        presentation_owner_root_surface_ids: &[u32],
        sample: &PresentationSceneSample,
    ) -> Cow<'a, [RenderableSurface]> {
        assert_eq!(
            surfaces.len(),
            presentation_owner_root_surface_ids.len(),
            "presentation owner roots must remain aligned with native frame surfaces"
        );
        let mut window_transforms = sample
            .transforms
            .iter()
            .map(|transform| {
                (
                    transform.root_surface_id,
                    transform.canonical_rect,
                    transform.presented_rect,
                )
            })
            .collect::<Vec<_>>();
        // Animation retirement and client content convergence are independent.
        // A slow client still needs its old buffer mapped into the final window
        // box after the endpoint has been physically presented and acknowledged.
        for (&root_surface_id, visual) in &self.toplevel_visual_geometries {
            if !visual.mode_transition
                || visual.active_resize.is_some()
                || !presentation_owner_root_surface_ids.contains(&root_surface_id)
                || sample.transform_for_root(root_surface_id).is_some()
            {
                continue;
            }
            if let Some(rect) = self.presentation_rect_for_geometry_for_surfaces(
                surfaces.as_ref(),
                root_surface_id,
                visual.window_geometry(),
            ) {
                window_transforms.push((root_surface_id, rect, rect));
            }
        }
        if window_transforms.is_empty() {
            return surfaces;
        }

        let mut transformed = surfaces.to_vec();
        let canonical_origins = render::surface_origins(surfaces.as_ref());
        let mut presented_origins = HashMap::default();
        let mut natural_scale_surfaces = HashMap::default();
        for (root_surface_id, window_rect, presented_window_rect) in window_transforms {
            // Like Hyprland, a maximize/fullscreen box animates around client
            // content kept at its natural scale: cropped while the box is
            // smaller, edge-extended while it is larger. Stretching instead
            // makes the frames a client draws for its old size inside the new
            // buffer read as an extra intermediate window size. Window open
            // keeps its scale animation.
            let natural_scale = !self.workspace_overview_on_presenting_output()
                && self.presentation_keeps_natural_scale(root_surface_id);
            // Only a server-side decorated window's buffer edge is content.
            // A client-side decorated buffer ends in its own frame or shadow,
            // and extending that edge paints a dark slab around the old
            // content while the client has not caught up with the larger box.
            // Like Hyprland, such content stays at its natural size and the
            // rest of the box is left uncovered.
            let edge_extend =
                natural_scale && self.natural_scale_presentation_edge_extends(root_surface_id);
            let transform = crate::presentation_animation::PresentationGeometryTransform::new(
                window_rect,
                presented_window_rect,
            );
            // Retained buffers belong to the pre-close XDG geometry. GTK can
            // destroy that role before unmapping; live state then reports the
            // full buffer (including CSD shadows) and would shrink/shift it.
            let committed_window_extent = self
                .window_exit_payloads
                .committed_window_extent(root_surface_id)
                .or_else(|| {
                    self.current_root_window_geometry(root_surface_id)
                        .map(|geometry| (geometry.width, geometry.height))
                })
                .or_else(|| {
                    surfaces
                        .iter()
                        .find(|surface| surface.surface_id == root_surface_id)
                        .map(|surface| (surface.width, surface.height))
                });
            let (scale_x, scale_y) = committed_window_extent
                .filter(|(width, height)| *width > 0 && *height > 0)
                .map_or((1.0, 1.0), |(width, height)| {
                    (
                        window_rect.width() / f64::from(width),
                        window_rect.height() / f64::from(height),
                    )
                });
            for (index, (surface, owner_root_surface_id)) in surfaces
                .iter()
                .zip(presentation_owner_root_surface_ids.iter().copied())
                .enumerate()
            {
                if owner_root_surface_id != root_surface_id {
                    continue;
                }
                let Some(origin) = canonical_origins.get(index).copied() else {
                    continue;
                };
                // A mode transition can change the semantic window extent
                // before the XDG client commits content at that size. Map the
                // still-committed surface tree into the destination window
                // space first, then apply the frame-local presentation
                // transform. Keep `surface.width` and `surface.height` as the
                // client-owned committed extent; only the render target below
                // is projected.
                let Some(canonical_rect) = PresentationRect::new(
                    window_rect.x() + (f64::from(origin.0) - window_rect.x()) * scale_x,
                    window_rect.y() + (f64::from(origin.1) - window_rect.y()) * scale_y,
                    f64::from(surface.width) * scale_x,
                    f64::from(surface.height) * scale_y,
                ) else {
                    continue;
                };
                let Some(presented_rect) = transform.map_rect(canonical_rect) else {
                    continue;
                };
                presented_origins.insert(surface.surface_id, presented_rect);
                if natural_scale {
                    natural_scale_surfaces.insert(surface.surface_id, edge_extend);
                }
            }
        }

        for surface in &mut transformed {
            let Some(presented_rect) = presented_origins.get(&surface.surface_id).copied() else {
                continue;
            };
            let presented_x = saturating_i32_from_f64(presented_rect.x().round());
            let presented_y = saturating_i32_from_f64(presented_rect.y().round());
            let presented_width = saturating_u32_from_f64(presented_rect.width().round());
            let presented_height = saturating_u32_from_f64(presented_rect.height().round());
            let parent_id = surface.placement.parent_surface_id.or_else(|| {
                surface
                    .render_placement
                    .and_then(|placement| placement.parent_surface_id)
            });
            surface.render_placement = Some(match parent_id {
                Some(parent_id) => {
                    let parent_origin = presented_origins
                        .get(&parent_id)
                        .copied()
                        .unwrap_or(presented_rect);
                    SurfacePlacement::subsurface(
                        parent_id,
                        presented_x
                            .saturating_sub(saturating_i32_from_f64(parent_origin.x().round()))
                            .saturating_sub(surface.x),
                        presented_y
                            .saturating_sub(saturating_i32_from_f64(parent_origin.y().round()))
                            .saturating_sub(surface.y),
                    )
                }
                None => SurfacePlacement::absolute_root_at(
                    presented_x.saturating_sub(surface.x),
                    presented_y.saturating_sub(surface.y),
                ),
            });
            surface.render_target_size = BufferSize::new(presented_width, presented_height);
            if let Some(&edge_extend) = natural_scale_surfaces.get(&surface.surface_id)
                && surface.width > 0
                && surface.height > 0
            {
                surface.content_uv_extent = Some(crate::compositor::surface::ContentUvExtent {
                    width: presented_width as f32 / surface.width as f32,
                    height: presented_height as f32 / surface.height as f32,
                    edge_extend,
                });
            }
        }
        Cow::Owned(transformed)
    }

    pub(in crate::compositor) fn presentation_geometry_signature(
        &self,
        sample: &PresentationSceneSample,
    ) -> u64 {
        sample.geometry_signature()
    }

    pub(in crate::compositor) fn presented_presentation_geometry_is_non_identity_for_scene_node(
        &self,
        scene_node_id: SceneNodeId,
    ) -> bool {
        self.presented_presentation_transform_for_scene_node(scene_node_id)
            .is_some_and(|transform| !transform.is_identity())
    }

    fn visible_fullscreen_overlay_count(&self) -> usize {
        self.layer_surfaces
            .values()
            .filter(|role| role.mapped && role.committed.layer == Layer::Overlay)
            .count()
    }
}

fn saturating_i32_from_f64(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    value.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

fn saturating_u32_from_f64(value: f64) -> u32 {
    if !value.is_finite() || value <= 0.0 {
        return 1;
    }
    value.clamp(1.0, f64::from(u32::MAX)) as u32
}

#[cfg(test)]
mod occlusion_proof_tests;

#[cfg(test)]
mod root_content_type_tests {
    use super::*;

    fn select(root: SurfaceContentType, child: SurfaceContentType) -> SurfaceContentType {
        let after_root = select_fullscreen_root_content_type(1, 1, root, SurfaceContentType::None);
        select_fullscreen_root_content_type(1, 2, child, after_root)
    }

    #[test]
    fn child_content_does_not_replace_root_none() {
        assert_eq!(
            select(SurfaceContentType::None, SurfaceContentType::Game),
            SurfaceContentType::None
        );
    }

    #[test]
    fn root_video_wins_over_child_game() {
        assert_eq!(
            select(SurfaceContentType::Video, SurfaceContentType::Game),
            SurfaceContentType::Video
        );
    }

    #[test]
    fn root_game_is_preserved_when_child_is_none() {
        assert_eq!(
            select(SurfaceContentType::Game, SurfaceContentType::None),
            SurfaceContentType::Game
        );
    }
}

impl CompositorState {
    /// Whether a window's presentation transform keeps its client content at
    /// natural scale (maximize/fullscreen mode transitions) instead of
    /// stretching it over the animated box (window open keeps scaling).
    pub(in crate::compositor) fn presentation_keeps_natural_scale(
        &self,
        root_surface_id: u32,
    ) -> bool {
        (self.mode_transition_raise_active(root_surface_id)
            || self
                .toplevel_visual_geometries
                .get(&root_surface_id)
                .is_some_and(|visual| visual.mode_transition && visual.active_resize.is_none()))
            && !self.window_open_presentation_active(root_surface_id)
            && !self.resize_morph_stretches(root_surface_id)
    }

    /// Whether natural-scale content is edge-extended over a larger box: only
    /// a server-side decorated buffer edge is real content.
    pub(in crate::compositor) fn natural_scale_presentation_edge_extends(
        &self,
        root_surface_id: u32,
    ) -> bool {
        self.effective_window_decoration_mode_for_surface(root_surface_id, ToplevelMode::Normal)
            == crate::compositor::decoration::types::DecorationMode::ServerSide
    }
}
