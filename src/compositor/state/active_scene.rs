use super::*;
use crate::presentation_animation::PresentationOpacity;
use crate::wm::SpecialWorkspaceId;
use std::time::Duration;

#[derive(Debug, Clone, Copy)]
pub(super) struct InteractionDebugSurfaceOutputOrigins {
    pub(super) root_output_origin: Option<(i32, i32)>,
    pub(super) first_child_output_origin: Option<(u32, (i32, i32))>,
}

#[derive(Debug)]
pub(in crate::compositor) struct PendingPresentationGeometryTransaction {
    pub(in crate::compositor) started_at: AnimationTime,
    pub(in crate::compositor) members:
        Vec<crate::presentation_animation::PresentationGeometryMutation>,
}

impl PendingPresentationGeometryTransaction {
    pub(in crate::compositor) fn upsert_geometry_mutation(
        &mut self,
        mutation: crate::presentation_animation::PresentationGeometryMutation,
    ) {
        if let Some(existing) = self
            .members
            .iter_mut()
            .find(|member| member.scene_node_id() == mutation.scene_node_id())
        {
            existing.target = mutation.target;
            existing.curve = mutation.curve;
        } else {
            self.members.push(mutation);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) struct ActiveSceneSelection {
    /// Every regular workspace shown on some output.
    pub(in crate::compositor) regular: crate::wm::VisibleWorkspaces,
    pub(in crate::compositor) special: Option<SpecialWorkspaceId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::compositor) enum SceneWorkOwner {
    Global,
    Location(crate::wm::WorkspaceLocation),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::compositor) struct ActiveSceneUpdate {
    pub(in crate::compositor) selection_changed: bool,
    pub(in crate::compositor) visual_scene_changed: bool,
}

#[derive(Debug, Default)]
pub(in crate::compositor) struct ActiveSceneView {
    surfaces: Vec<RenderableSurface>,
    surface_indices: HashMap<u32, usize>,
    surface_scene_nodes: HashMap<u32, SceneNodeId>,
    surface_scene_nodes_in_order: Vec<SceneNodeId>,
    presentation_owner_roots_in_order: Vec<u32>,
    scene_node_indices: HashMap<SceneNodeId, usize>,
    surface_origins: Vec<(i32, i32)>,
    surface_render_assignments: Vec<render::SurfaceRenderSpaceAssignment>,
    surface_render_targets: Vec<SurfaceTargetRect>,
    popup_surface_ids: Vec<u32>,
    selection: Option<ActiveSceneSelection>,
    rebuild_count: u64,
    incremental_surface_update_count: u64,
}

impl ActiveSceneView {
    pub(in crate::compositor) fn surfaces(&self) -> &[RenderableSurface] {
        &self.surfaces
    }

    pub(super) fn sync_surface_damage(&mut self, source: &RenderableSurface) {
        let Some(index) = self.surface_indices.get(&source.surface_id).copied() else {
            return;
        };
        let Some(cached) = self.surfaces.get_mut(index) else {
            return;
        };
        // A presentation settles damage on current content, independently of
        // geometry/topology. Do not rewrite a cache entry for different content.
        if cached.generation == source.generation
            && cached.commit_sequence == source.commit_sequence
            && cached.buffer_id() == source.buffer_id()
        {
            cached.damage.clone_from(&source.damage);
        }
    }

    pub(in crate::compositor) fn popup_surface_ids(&self) -> &[u32] {
        &self.popup_surface_ids
    }

    pub(in crate::compositor) fn surface_origins(&self) -> &[(i32, i32)] {
        &self.surface_origins
    }

    fn refresh_render_targets(&mut self) {
        self.surface_render_targets.clear();
        self.surface_render_targets.extend(
            self.surface_render_assignments
                .iter()
                .map(|assignment| assignment.target),
        );
    }

    pub(in crate::compositor) fn surface_render_assignments(
        &self,
    ) -> &[render::SurfaceRenderSpaceAssignment] {
        &self.surface_render_assignments
    }

    pub(in crate::compositor) fn surface_scene_nodes_in_order(&self) -> &[SceneNodeId] {
        &self.surface_scene_nodes_in_order
    }

    pub(in crate::compositor) fn presentation_owner_roots_in_order(&self) -> &[u32] {
        &self.presentation_owner_roots_in_order
    }

    #[allow(dead_code)]
    pub(in crate::compositor) fn scene_node_id_for_surface(
        &self,
        surface_id: u32,
    ) -> Option<SceneNodeId> {
        self.surface_scene_nodes.get(&surface_id).copied()
    }

    #[allow(dead_code)]
    pub(in crate::compositor) fn surface_index_for_scene_node(
        &self,
        scene_node_id: SceneNodeId,
    ) -> Option<usize> {
        self.scene_node_indices.get(&scene_node_id).copied()
    }

    #[cfg(test)]
    #[allow(dead_code, reason = "Reserved for compositor test helpers")]
    pub(in crate::compositor) const fn rebuild_count(&self) -> u64 {
        self.rebuild_count
    }

    #[cfg(test)]
    #[allow(dead_code, reason = "Reserved for compositor test helpers")]
    pub(in crate::compositor) const fn incremental_surface_update_count(&self) -> u64 {
        self.incremental_surface_update_count
    }
}

fn visual_stack_topology_changed(
    previous_surfaces: &[RenderableSurface],
    previous_popup_surface_ids: &[u32],
    next_surfaces: &[RenderableSurface],
    next_popup_surface_ids: &[u32],
) -> bool {
    previous_popup_surface_ids != next_popup_surface_ids
        || previous_surfaces.len() != next_surfaces.len()
        || previous_surfaces
            .iter()
            .zip(next_surfaces)
            .any(|(previous, next)| {
                previous.surface_id != next.surface_id
                    || previous.placement.parent_surface_id != next.placement.parent_surface_id
                    || previous
                        .render_placement
                        .unwrap_or(previous.placement)
                        .parent_surface_id
                        != next
                            .render_placement
                            .unwrap_or(next.placement)
                            .parent_surface_id
            })
}

fn interaction_surface_mapping_changed(
    previous_surfaces: &[RenderableSurface],
    previous_assignments: &[render::SurfaceRenderSpaceAssignment],
    next_surfaces: &[RenderableSurface],
    next_assignments: &[render::SurfaceRenderSpaceAssignment],
) -> bool {
    previous_assignments != next_assignments
        || previous_surfaces.len() != next_surfaces.len()
        || previous_surfaces
            .iter()
            .zip(next_surfaces)
            .any(|(previous, next)| {
                render::surface_logical_extent(previous) != render::surface_logical_extent(next)
            })
}

fn presented_window_input_projection_changed(
    previous: &[PresentedWindowGeometry],
    next: &[PresentedWindowGeometry],
) -> bool {
    // Published vectors are ordered by root ID; snapshot construction sorts them.
    previous.len() != next.len()
        || previous.iter().zip(next).any(|(previous, next)| {
            previous.root_surface_id() != next.root_surface_id()
                || previous.presented_rect() != next.presented_rect()
        })
}

fn materialize_presented_window_geometry(
    canonical_geometry: WindowGeometry,
    canonical_rect: PresentationRect,
    presented_rect: PresentationRect,
) -> WindowGeometry {
    let delta_x = saturating_i32_from_f64((presented_rect.x() - canonical_rect.x()).round());
    let delta_y = saturating_i32_from_f64((presented_rect.y() - canonical_rect.y()).round());
    WindowGeometry::new(
        SurfacePlacement {
            parent_surface_id: None,
            local_x: canonical_geometry.placement.local_x.saturating_add(delta_x),
            local_y: canonical_geometry.placement.local_y.saturating_add(delta_y),
            root_mode: canonical_geometry.placement.root_mode,
        },
        saturating_u32_from_f64(presented_rect.width().round()),
        saturating_u32_from_f64(presented_rect.height().round()),
    )
}

impl CompositorState {
    pub(in crate::compositor) fn surface_presentation_key_for_surface(
        &self,
        surface_id: u32,
    ) -> Option<SurfacePresentationKey> {
        Some(SurfacePresentationKey {
            surface_id,
            generation: *self.surface_presentation_generations.get(&surface_id)?,
        })
    }

    fn presentation_output_id(&self) -> crate::core::OutputId {
        self.native_output_id()
            .expect("native presentation requires allocated logical OutputId")
    }

    pub(in crate::compositor) fn presentation_rect_for_geometry(
        &self,
        root_surface_id: u32,
        geometry: WindowGeometry,
    ) -> Option<PresentationRect> {
        self.presentation_rect_for_geometry_for_surfaces(
            self.active_scene_surfaces(),
            root_surface_id,
            geometry,
        )
    }

    pub(in crate::compositor) fn presentation_rect_for_geometry_for_surfaces(
        &self,
        surfaces: &[RenderableSurface],
        root_surface_id: u32,
        geometry: WindowGeometry,
    ) -> Option<PresentationRect> {
        let root_index = surfaces.iter().position(|surface| {
            surface.surface_id == root_surface_id && surface.placement.parent_surface_id.is_none()
        })?;
        let root_ordinal = surfaces
            .iter()
            .take(root_index)
            .filter(|surface| {
                surface.placement.parent_surface_id.is_none()
                    && self.root_surface_id_for_surface(surface.surface_id) == surface.surface_id
            })
            .count();
        let base = match geometry.placement.root_mode {
            RootPlacementMode::CascadedWindow => render::cascaded_root_position(root_ordinal),
            RootPlacementMode::Absolute => (0, 0),
        };
        PresentationRect::new(
            f64::from(base.0.saturating_add(geometry.placement.local_x)),
            f64::from(base.1.saturating_add(geometry.placement.local_y)),
            f64::from(geometry.width),
            f64::from(geometry.height),
        )
    }

    fn presentation_targets_for_surfaces(
        &self,
        surfaces: &[RenderableSurface],
    ) -> NativeFramePresentationTargets {
        self.presentation_targets_for_surfaces_with_owners(surfaces, None)
    }

    fn presentation_targets_for_surfaces_with_owners(
        &self,
        surfaces: &[RenderableSurface],
        presentation_owner_root_surface_ids: Option<&[u32]>,
    ) -> NativeFramePresentationTargets {
        if let Some(owners) = presentation_owner_root_surface_ids {
            debug_assert_eq!(surfaces.len(), owners.len());
        }
        let mut seen_window_groups = rustc_hash::FxHashSet::default();
        let windows = surfaces
            .iter()
            .enumerate()
            .filter_map(|(index, surface)| {
                let root_surface_id = presentation_owner_root_surface_ids
                    .and_then(|owners| owners.get(index).copied())
                    .unwrap_or_else(|| {
                        self.presentation_owner_root_for_surface(surface.surface_id)
                    });
                let scene_node_id = self.presentation_scene_node_id_for_root(root_surface_id)?;
                if !seen_window_groups.insert(scene_node_id) {
                    return None;
                }
                let geometry = self
                    .current_visual_root_window_geometry(root_surface_id)
                    .or_else(|| self.current_root_window_geometry(root_surface_id))?;
                let canonical_rect = self.presentation_rect_for_geometry_for_surfaces(
                    surfaces,
                    root_surface_id,
                    geometry,
                )?;
                let canonical_opacity = self
                    .window_id_for_surface(root_surface_id)
                    .and_then(|window_id| self.window(window_id))
                    .map_or(
                        PresentationOpacity::OPAQUE,
                        DesktopWindow::canonical_opacity,
                    );
                let canonical_clip = self
                    .window_id_for_surface(root_surface_id)
                    .and_then(|window_id| self.window(window_id))
                    .map_or(
                        crate::presentation_animation::PresentationClip::Unbounded,
                        DesktopWindow::canonical_clip,
                    );
                Some(
                    PresentationWindowTarget::with_scene_node(
                        scene_node_id,
                        root_surface_id,
                        canonical_rect,
                    )
                    .with_canonical_opacity(canonical_opacity)
                    .with_canonical_clip(canonical_clip),
                )
            })
            .collect();
        NativeFramePresentationTargets::from_windows(windows)
    }

    pub(in crate::compositor) fn native_frame_presentation_targets(
        &self,
        surfaces: &[RenderableSurface],
    ) -> NativeFramePresentationTargets {
        self.presentation_targets_for_surfaces(surfaces)
    }

    pub(in crate::compositor) fn native_frame_presentation_targets_for_scene(
        &self,
        scene: &super::fullscreen::CanonicalPresentationScene<'_>,
    ) -> NativeFramePresentationTargets {
        self.presentation_targets_for_surfaces_with_owners(
            scene.surfaces.as_ref(),
            Some(scene.presentation_owner_root_surface_ids.as_ref()),
        )
    }

    pub(in crate::compositor) fn set_window_canonical_opacity(
        &mut self,
        window_id: WindowId,
        opacity: PresentationOpacity,
        curve: Option<AnimationCurve>,
    ) -> Result<(), crate::presentation_animation::PresentationTransactionError> {
        let Some(window) = self.window(window_id) else {
            return Err(crate::presentation_animation::PresentationTransactionError::
                MissingPresentationOwner);
        };
        let scene_node_id = self.scene_node_id_for_window_group(window_id).ok_or(
            crate::presentation_animation::PresentationTransactionError::MissingPresentationOwner,
        )?;
        let previous = window.canonical_opacity();
        if previous == opacity && !self.presentation_animator.has_opacity_track(scene_node_id) {
            return Ok(());
        }
        let Some(now) = self
            .layout_animation_epoch
            .or_else(AnimationTime::monotonic_now)
        else {
            return Err(crate::presentation_animation::PresentationTransactionError::Empty);
        };

        if let Some(curve) = curve.filter(|_| self.presentation_animator.is_enabled()) {
            let request = crate::presentation_animation::PresentationTransactionRequest::opacity(
                now,
                vec![
                    crate::presentation_animation::PresentationOpacityMutation::new(
                        scene_node_id,
                        previous,
                        opacity,
                        curve,
                    ),
                ],
            );
            match self.presentation_animator.commit(request) {
                Ok(_) | Err(crate::presentation_animation::PresentationTransactionError::Empty) => {
                }
                Err(error) => return Err(error),
            }
        } else {
            self.presentation_animator.cancel_opacity(scene_node_id);
        }

        if let Some(window) = self.window_mut(window_id) {
            window.set_canonical_opacity(opacity);
        }
        self.advance_render_generation(RenderGenerationCause::WindowMode);
        Ok(())
    }

    #[allow(dead_code)] // Reserved internal seam; Clip v1 does not activate visible animations.
    pub(in crate::compositor) fn set_window_canonical_clip(
        &mut self,
        window_id: WindowId,
        clip: crate::presentation_animation::PresentationClip,
        curve: Option<AnimationCurve>,
    ) -> Result<(), crate::presentation_animation::PresentationTransactionError> {
        let Some(window) = self.window(window_id) else {
            return Err(crate::presentation_animation::PresentationTransactionError::MissingPresentationOwner);
        };
        let root_surface_id = window.root_surface_id;
        let previous = window.canonical_clip();
        let scene_node_id = self.scene_node_id_for_window_group(window_id).ok_or(
            crate::presentation_animation::PresentationTransactionError::MissingPresentationOwner,
        )?;
        let active_track = self.presentation_animator.has_clip_track(scene_node_id);
        if previous == clip && !active_track {
            return Ok(());
        }
        let Some(now) = self
            .layout_animation_epoch
            .or_else(AnimationTime::monotonic_now)
        else {
            return Err(crate::presentation_animation::PresentationTransactionError::Empty);
        };

        if let Some(curve) = curve.filter(|_| self.presentation_animator.is_enabled()) {
            let geometry = self
                .current_visual_root_window_geometry(root_surface_id)
                .or_else(|| self.current_root_window_geometry(root_surface_id))
                .ok_or(crate::presentation_animation::PresentationTransactionError::MissingPresentationOwner)?;
            let canonical_rect = self
                .presentation_rect_for_geometry(root_surface_id, geometry)
                .ok_or(crate::presentation_animation::PresentationTransactionError::MissingPresentationOwner)?;
            let frozen_identity_envelope =
                if previous.is_unbounded() && clip.is_unbounded() && !active_track {
                    None
                } else {
                    self.frozen_window_group_clip_envelope(canonical_rect)
                };
            let request = crate::presentation_animation::PresentationTransactionRequest::clip(
                now,
                vec![
                    crate::presentation_animation::PresentationClipMutation::new(
                        scene_node_id,
                        previous,
                        clip,
                        frozen_identity_envelope,
                        curve,
                    ),
                ],
            );
            match self.presentation_animator.commit(request) {
                Ok(_) | Err(crate::presentation_animation::PresentationTransactionError::Empty) => {
                }
                Err(error) => return Err(error),
            }
        } else {
            self.presentation_animator.cancel_clip(scene_node_id);
        }

        if let Some(window) = self.window_mut(window_id) {
            window.set_canonical_clip(clip);
        }
        self.advance_render_generation(RenderGenerationCause::WindowMode);
        Ok(())
    }

    #[allow(dead_code)]
    fn frozen_window_group_clip_envelope(
        &self,
        canonical_rect: PresentationRect,
    ) -> Option<crate::presentation_animation::PresentationClipRect> {
        // This transition-local output-derived fallback conservatively covers
        // the current output footprint plus one output extent of movement on
        // each side. It is not retained as canonical Clip state.
        let output_width = f64::from(self.output_size.width.max(1));
        let output_height = f64::from(self.output_size.height.max(1));
        let left = 0.0_f64.min(-canonical_rect.x()) - output_width;
        let top = 0.0_f64.min(-canonical_rect.y()) - output_height;
        let right = canonical_rect
            .width()
            .max(output_width - canonical_rect.x())
            + output_width;
        let bottom = canonical_rect
            .height()
            .max(output_height - canonical_rect.y())
            + output_height;
        crate::presentation_animation::PresentationClipRect::new(
            left,
            top,
            right - left,
            bottom - top,
        )
    }

    #[doc(hidden)]
    pub fn install_native_frame_test_scene(
        &mut self,
        surfaces: Vec<RenderableSurface>,
        windows: &[(u32, WindowId)],
        fullscreen_owner: Option<u32>,
    ) {
        for surface in &surfaces {
            self.ensure_surface_scene_node(surface.surface_id);
        }
        self.renderable_surfaces = surfaces;
        self.rebuild_renderable_surface_index();
        self.surface_topology
            .install_native_frame_placement_fixture(
                self.renderable_surfaces
                    .iter()
                    .map(|surface| (surface.surface_id, surface.placement)),
            );
        self.window_by_root_surface.clear();
        self.desktop_windows.clear();
        self.window_stacking.clear();
        for &(root_surface_id, window_id) in windows {
            self.window_by_root_surface
                .insert(root_surface_id, window_id);
            self.desktop_windows.insert(
                window_id,
                DesktopWindow::new_xdg(window_id, root_surface_id),
            );
            self.ensure_window_scene_nodes(window_id, root_surface_id);
            self.window_stacking.push(window_id);
        }
        self.fullscreen_presentation_roots = fullscreen_owner.into_iter().collect();
        self.rebuild_active_scene_view();
    }

    #[doc(hidden)]
    pub fn install_native_frame_test_scene_with_server_decorations(
        &mut self,
        surfaces: Vec<RenderableSurface>,
        windows: &[(u32, WindowId)],
        fullscreen_owner: Option<u32>,
    ) {
        self.install_native_frame_test_scene(surfaces, windows, fullscreen_owner);
        for &(root_surface_id, _) in windows {
            let mut decoration = WindowDecorationState::new();
            decoration.apply_configured_mode(
                crate::compositor::decoration::types::DecorationMode::ServerSide,
            );
            self.xdg_decoration_states
                .insert(root_surface_id, decoration);
        }
        self.rebuild_active_scene_view();
    }

    #[doc(hidden)]
    pub fn start_test_presentation_transition(
        &mut self,
        root_surface_id: u32,
        start: PresentationRect,
        target: PresentationRect,
        at: AnimationTime,
    ) {
        let Some(scene_node_id) = self.presentation_scene_node_id_for_root(root_surface_id) else {
            return;
        };
        let _ = self.presentation_animator.commit(
            crate::presentation_animation::PresentationTransactionRequest::geometry(
                at,
                vec![
                    crate::presentation_animation::PresentationGeometryMutation::new(
                        scene_node_id,
                        start,
                        target,
                        AnimationCurve::easing(Duration::from_millis(1), EasingCurve::Linear),
                    ),
                ],
            ),
        );
    }

    pub(in crate::compositor) fn presentation_scene_sample_at(
        &self,
        at: AnimationTime,
    ) -> PresentationSceneSample {
        let targets = self.presentation_targets_for_surfaces(self.active_scene_surfaces());
        self.presentation_animator.sample(
            self.presentation_output_id(),
            at,
            crate::presentation_animation::PresentationSampleTimeSource::MonotonicFallback,
            targets.windows(),
        )
    }

    pub(in crate::compositor) fn presentation_scene_sample_for_targets_at(
        &self,
        at: AnimationTime,
        targets: &NativeFramePresentationTargets,
    ) -> PresentationSceneSample {
        self.presentation_scene_sample_for_targets_at_with_source(
            at,
            crate::presentation_animation::PresentationSampleTimeSource::MonotonicFallback,
            targets,
        )
    }

    pub(in crate::compositor) fn presentation_scene_sample_for_targets_at_with_source(
        &self,
        at: AnimationTime,
        source: crate::presentation_animation::PresentationSampleTimeSource,
        targets: &NativeFramePresentationTargets,
    ) -> PresentationSceneSample {
        self.presentation_animator.sample(
            self.presentation_output_id(),
            at,
            source,
            targets.windows(),
        )
    }

    pub(in crate::compositor) fn presentation_animation_has_unsettled_visible_at(
        &self,
        _at: AnimationTime,
    ) -> bool {
        self.presentation_animation_has_pending_visible()
    }

    pub(in crate::compositor) fn presentation_animation_has_pending_visible(&self) -> bool {
        // Building the presentation targets cost ~4% of main-thread time on
        // every cycle, almost always to answer "no track exists".
        if !self.presentation_animator.has_any_track() {
            return false;
        }
        let surfaces = self.native_frame_renderable_surfaces();
        let targets = self.native_frame_presentation_targets(surfaces.as_ref());
        let mut visible_keys = targets.scene_node_ids().collect::<Vec<_>>();
        visible_keys.extend(
            self.window_exit_payloads
                .active_payloads()
                .map(|(identity, _)| identity.scene_node_id()),
        );
        self.presentation_animator
            .has_pending_visible(&visible_keys)
    }

    pub(in crate::compositor) fn presentation_animation_pending_for_root(
        &self,
        root_surface_id: u32,
    ) -> bool {
        let Some(scene_node_id) = self.presentation_scene_node_id_for_root(root_surface_id) else {
            return false;
        };
        self.presentation_animator
            .has_pending_visible(&[scene_node_id])
    }

    pub(in crate::compositor) fn presentation_scene_node_id_for_root(
        &self,
        root_surface_id: u32,
    ) -> Option<SceneNodeId> {
        // Presentation transforms belong to window groups. Non-window scene
        // identities and physical effect damage are resolved independently.
        self.window_id_for_surface(root_surface_id)
            .and_then(|window_id| self.scene_node_id_for_window_group(window_id))
    }

    pub(in crate::compositor) fn presentation_animation_metrics(
        &self,
    ) -> PresentationAnimationMetrics {
        self.presentation_animator.metrics()
    }

    pub(in crate::compositor) fn presented_presentation_transform(
        &self,
        root_surface_id: u32,
    ) -> Option<PresentationGroupTransform> {
        self.presented_presentation
            .as_ref()?
            .transform_for_root(root_surface_id)
    }

    pub(in crate::compositor) fn presented_presentation_transform_for_scene_node(
        &self,
        scene_node_id: SceneNodeId,
    ) -> Option<PresentationGroupTransform> {
        self.presented_presentation
            .as_ref()?
            .transform_for_scene_node(scene_node_id)
    }

    pub(in crate::compositor) fn presented_presentation_opacity(
        &self,
        root_surface_id: u32,
    ) -> PresentationOpacity {
        self.presented_presentation
            .as_ref()
            .map_or(PresentationOpacity::OPAQUE, |presentation| {
                presentation.opacity_for_root(root_surface_id)
            })
    }

    pub(in crate::compositor) fn presented_presentation_opacity_for_scene_node(
        &self,
        scene_node_id: SceneNodeId,
    ) -> PresentationOpacity {
        self.presented_presentation
            .as_ref()
            .map_or(PresentationOpacity::OPAQUE, |presentation| {
                presentation.opacity_for_scene_node(scene_node_id)
            })
    }

    pub(in crate::compositor) fn presented_presentation_opacity_is_non_identity_for_scene_node(
        &self,
        scene_node_id: SceneNodeId,
    ) -> bool {
        !self
            .presented_presentation_opacity_for_scene_node(scene_node_id)
            .is_opaque()
    }

    pub(in crate::compositor) fn presented_presentation_clip_for_scene_node(
        &self,
        scene_node_id: SceneNodeId,
    ) -> crate::presentation_animation::PresentationClip {
        self.presented_presentation.as_ref().map_or(
            crate::presentation_animation::PresentationClip::Unbounded,
            |frame| frame.clip_for_scene_node(scene_node_id),
        )
    }

    pub(in crate::compositor) fn presented_window_geometry(
        &self,
        root_surface_id: u32,
    ) -> Option<PresentedWindowGeometry> {
        let find = |geometries: &[PresentedWindowGeometry]| {
            geometries
                .binary_search_by_key(&root_surface_id, PresentedWindowGeometry::root_surface_id)
                .ok()
                .map(|index| geometries[index])
        };
        find(&self.presented_window_geometries).or_else(|| {
            self.secondary_presented_window_geometries
                .iter()
                .filter(|(output_id, _)| self.logical_output_ids.contains(output_id))
                .find_map(|(_, geometries)| find(geometries))
        })
    }

    /// Keeps a secondary head's presented windows, moved from its head-local
    /// space back to the global layout.
    pub(in crate::compositor) fn record_secondary_presented_windows(
        &mut self,
        presentation: &PresentationFrameSnapshot,
    ) {
        let output_id = presentation.output_id;
        let Some(output) = self.logical_outputs.get(&output_id) else {
            self.secondary_presented_window_geometries
                .remove(&output_id);
            return;
        };
        let (origin_x, origin_y) = output.position;
        let mut geometries = presentation
            .presented_windows
            .iter()
            .map(|window| {
                let rect = window.presented_rect();
                let global = crate::presentation_animation::PresentationRect::new(
                    rect.x() + f64::from(origin_x),
                    rect.y() + f64::from(origin_y),
                    rect.width(),
                    rect.height(),
                )
                .unwrap_or(rect);
                PresentedWindowGeometry::with_scene_node(
                    window.scene_node_id(),
                    window.root_surface_id(),
                    global,
                )
            })
            .collect::<Vec<_>>();
        geometries.sort_by_key(PresentedWindowGeometry::root_surface_id);
        geometries.dedup_by_key(|window| window.root_surface_id());
        self.secondary_presented_window_geometries
            .insert(output_id, geometries);
    }

    fn presented_input_projection_changed(
        &self,
        next_authoritative: bool,
        next_geometries: &[PresentedWindowGeometry],
    ) -> bool {
        let previous_authoritative = self.presented_presentation_frame_id != 0;
        previous_authoritative != next_authoritative
            || (next_authoritative
                && presented_window_input_projection_changed(
                    &self.presented_window_geometries,
                    next_geometries,
                ))
    }

    pub(in crate::compositor) fn current_presentation_rect_for_root(
        &self,
        root_surface_id: u32,
    ) -> Option<PresentationRect> {
        if let Some(window_id) = self.window_id_for_surface(root_surface_id)
            && let Some(rect) = self.managed_window_presentation_rect(window_id)
        {
            return Some(rect);
        }
        let geometry = self
            .current_visual_root_window_geometry(root_surface_id)
            .or_else(|| self.current_root_window_geometry(root_surface_id))?;
        self.presentation_rect_for_geometry(root_surface_id, geometry)
    }

    /// Resolves a managed toplevel's canonical output-space client rectangle.
    /// X11 geometry is materialized independently from its backing surface;
    /// XDG geometry continues through the protocol geometry path.
    pub(in crate::compositor) fn managed_window_presentation_rect(
        &self,
        window_id: crate::core::WindowId,
    ) -> Option<PresentationRect> {
        let window = self.window(window_id)?;
        if window.kind != DesktopWindowKind::Managed {
            return None;
        }
        match window.backend {
            WindowBackend::X11(_) if window.is_normal_x11_role() => {
                window.x11_materialized_client_rect
            }
            WindowBackend::Xdg(_) => {
                let geometry = self
                    .current_visual_root_window_geometry(window.root_surface_id)
                    .or_else(|| self.current_root_window_geometry(window.root_surface_id))?;
                self.presentation_rect_for_geometry(window.root_surface_id, geometry)
            }
            _ => None,
        }
    }

    pub(in crate::compositor) fn presented_window_geometries_for_targets(
        &self,
        presentation: &PresentationSceneSample,
        targets: &NativeFramePresentationTargets,
    ) -> Vec<PresentedWindowGeometry> {
        let mut windows = targets
            .windows()
            .iter()
            .map(|target| {
                let root_surface_id = target.root_surface_id();
                let presented_rect = presentation
                    .transform_for_root(root_surface_id)
                    .map_or(target.canonical_rect(), |transform| {
                        transform.presented_rect
                    });
                PresentedWindowGeometry::with_scene_node(
                    target.window_group_scene_node_id(),
                    root_surface_id,
                    presented_rect,
                )
            })
            .collect::<Vec<_>>();
        windows.sort_unstable_by_key(PresentedWindowGeometry::root_surface_id);
        windows
    }

    pub(in crate::compositor) fn presented_visual_root_window_geometry(
        &self,
        root_surface_id: u32,
    ) -> Option<WindowGeometry> {
        let canonical_geometry = self
            .current_visual_root_window_geometry(root_surface_id)
            .or_else(|| self.current_root_window_geometry(root_surface_id))?;
        let canonical_rect =
            self.presentation_rect_for_geometry(root_surface_id, canonical_geometry)?;
        let presented_rect = self
            .presented_window_geometry(root_surface_id)
            .map(PresentedWindowGeometry::presented_rect)?;
        Some(materialize_presented_window_geometry(
            canonical_geometry,
            canonical_rect,
            presented_rect,
        ))
    }

    pub(in crate::compositor) fn rebase_interaction_to_presented_origin(
        &mut self,
        root_surface_id: u32,
        presented_origin: SurfacePlacement,
        cause: RenderGenerationCause,
    ) -> Option<WindowGeometry> {
        let canonical_geometry = self
            .current_visual_root_window_geometry(root_surface_id)
            .or_else(|| self.current_root_window_geometry(root_surface_id))?;
        let debug_before = compositor_debug_surface_logging_enabled().then(|| {
            let root_render = self
                .renderable_surfaces
                .iter()
                .find(|surface| surface.surface_id == root_surface_id)
                .map(|surface| surface.render_placement.unwrap_or(surface.placement));
            let output_origins = self.interaction_debug_surface_output_origins(root_surface_id);
            (
                canonical_geometry,
                root_render,
                output_origins,
                self.effective_xdg_window_geometry(root_surface_id)
                    .map(|geometry| geometry.geometry),
            )
        });

        // Keep the last physically presented transform until the next frame
        // publishes its replacement. This preserves the direct-scanout
        // blocker while input and canonical layout take over immediately.
        self.cancel_presentation_geometry_for_root(root_surface_id);
        let placement_changed =
            self.set_surface_placement_with_cause(root_surface_id, presented_origin, cause);
        if let Some(window_id) = self.window_id_for_surface(root_surface_id)
            && self
                .window(window_id)
                .is_some_and(|window| matches!(window.backend, WindowBackend::X11(_)))
        {
            self.set_x11_frame_geometry_from_source(
                window_id,
                WindowGeometry::new(
                    presented_origin,
                    canonical_geometry.width,
                    canonical_geometry.height,
                ),
                X11GeometryAuthoritySource::CompositorPolicy,
            );
        }
        let visual_changed =
            if let Some(visual) = self.toplevel_visual_geometries.get_mut(&root_surface_id) {
                if visual.placement != presented_origin {
                    visual.placement = presented_origin;
                    true
                } else {
                    false
                }
            } else {
                self.toplevel_visual_geometries.insert(
                    root_surface_id,
                    ToplevelVisualGeometry {
                        placement: presented_origin,
                        width: canonical_geometry.width,
                        height: canonical_geometry.height,
                        active_resize: None,
                        mode_transition: false,
                        xdg_mode_transition_fence: None,
                    },
                );
                true
            };
        self.update_toplevel_visual_render_assignment(root_surface_id);
        if visual_changed && !placement_changed {
            self.advance_render_generation(cause);
        }
        if visual_changed || placement_changed {
            self.advance_pointer_hit_generation();
        }
        if let Some((
            canonical_before,
            root_render_before,
            output_origins_before,
            xdg_geometry_before,
        )) = debug_before
        {
            let canonical_after = self
                .current_visual_root_window_geometry(root_surface_id)
                .or_else(|| self.current_root_window_geometry(root_surface_id));
            let root_render_after = self
                .renderable_surfaces
                .iter()
                .find(|surface| surface.surface_id == root_surface_id)
                .map(|surface| surface.render_placement.unwrap_or(surface.placement));
            let output_origins_after =
                self.interaction_debug_surface_output_origins(root_surface_id);
            let xdg_geometry_after = self
                .effective_xdg_window_geometry(root_surface_id)
                .map(|geometry| geometry.geometry);
            eprintln!(
                "oblivion-one compositor: event=window_interaction_geometry_rebase root_surface_id={} canonical_before={:?} presented_input={:?} canonical_after={:?} root_render_before={:?} root_render_after={:?} root_output_before={:?} root_output_after={:?} child_output_before={:?} child_output_after={:?} xdg_geometry_before={:?} xdg_geometry_after={:?}",
                root_surface_id,
                canonical_before,
                presented_origin,
                canonical_after,
                root_render_before,
                root_render_after,
                output_origins_before.root_output_origin,
                output_origins_after.root_output_origin,
                output_origins_before.first_child_output_origin,
                output_origins_after.first_child_output_origin,
                xdg_geometry_before,
                xdg_geometry_after,
            );
        }
        Some(WindowGeometry::new(
            presented_origin,
            canonical_geometry.width,
            canonical_geometry.height,
        ))
    }

    pub(super) fn interaction_debug_surface_output_origins(
        &self,
        root_surface_id: u32,
    ) -> InteractionDebugSurfaceOutputOrigins {
        let surfaces = self.active_scene_surfaces();
        let origins = self.active_scene_surface_origins();
        let root_index = surfaces
            .iter()
            .position(|surface| surface.surface_id == root_surface_id);
        let root_origin = root_index.and_then(|index| origins.get(index).copied());
        let child_origin = surfaces.iter().enumerate().find_map(|(index, surface)| {
            (surface.surface_id != root_surface_id
                && self.root_surface_id_for_surface(surface.surface_id) == root_surface_id)
                .then(|| {
                    origins
                        .get(index)
                        .copied()
                        .map(|origin| (surface.surface_id, origin))
                })
                .flatten()
        });
        InteractionDebugSurfaceOutputOrigins {
            root_output_origin: root_origin,
            first_child_output_origin: child_origin,
        }
    }

    pub(in crate::compositor) fn publish_presented_presentation(
        &mut self,
        frame_id: u64,
        presentation: &PresentationFrameSnapshot,
    ) {
        let expected_output_id = self.presentation_output_id();
        if presentation.output_id != expected_output_id {
            return;
        }
        let input_projection_changed =
            self.presented_input_projection_changed(frame_id != 0, &presentation.presented_windows);
        if crate::compositor::fullscreen::fullscreen_trace_enabled()
            && !presentation.transforms.is_empty()
        {
            let now_ns = AnimationTime::monotonic_now().map_or(0, AnimationTime::as_nanos);
            for transform in &presentation.transforms {
                eprintln!(
                    "oblivion-one fullscreen: event=geometry_presented frame_id={frame_id} now_ns={now_ns} root_surface_id={} transaction_id={:?} canonical={:?} presented={:?} settled={}",
                    transform.root_surface_id,
                    transform.transaction_id,
                    transform.canonical_rect,
                    transform.presented_rect,
                    transform.mathematically_settled,
                );
            }
        }
        self.presented_presentation_frame_id = frame_id;
        self.presented_presentation = Some(presentation.clone());
        self.presented_window_geometries = presentation.presented_windows.clone();
        let mut slide_back_returned = false;
        for transform in &presentation.transforms {
            if transform.mathematically_settled {
                if self.begin_window_slide_back_return(
                    transform.root_surface_id,
                    transform.canonical_rect,
                ) {
                    slide_back_returned = true;
                    continue;
                }
                self.presentation_animator.acknowledge_presented_geometry(
                    expected_output_id,
                    crate::presentation_animation::PresentedGeometryAck::from_transform(
                        presentation.output_id,
                        *transform,
                    ),
                );
            }
        }
        for opacity in &presentation.opacities {
            if opacity
                .transition
                .is_some_and(|transition| transition.mathematically_settled)
                && let Some(ack) =
                    crate::presentation_animation::PresentedOpacityAck::from_group_opacity(
                        presentation.output_id,
                        *opacity,
                    )
            {
                self.presentation_animator
                    .acknowledge_presented_opacity(expected_output_id, ack);
            }
        }
        for clip in &presentation.clips {
            if clip
                .transition
                .is_some_and(|transition| transition.mathematically_settled)
                && let Some(ack) = crate::presentation_animation::PresentedClipAck::from_group_clip(
                    presentation.output_id,
                    *clip,
                )
            {
                self.presentation_animator
                    .acknowledge_presented_clip(expected_output_id, ack);
            }
        }
        let slide_back_settled = self.prune_window_slide_back();
        let mode_transition_settled =
            self.sync_mode_transition_raise_roots() || slide_back_returned || slide_back_settled;
        if mode_transition_settled {
            self.restack_for_window_raise_change();
        }
        if input_projection_changed {
            self.advance_pointer_hit_generation();
        }
        if mode_transition_settled {
            // The pointer was held on the animating window; settle it now.
            self.refresh_pointer_focus_at_last_position();
        }
    }

    pub(in crate::compositor) fn presented_presentation_frame_id(&self) -> u64 {
        self.presented_presentation_frame_id
    }

    pub(in crate::compositor) fn cancel_presentation_for_root(&mut self, root_surface_id: u32) {
        // Destructive physical-identity removal is for root teardown. An
        // interaction handoff cancels the animator through its immediate
        // visual installer and keeps the last pageflip ledger intact.
        if let Some(window_id) = self.window_id_for_surface(root_surface_id)
            && let Some(scene_node_id) = self.scene_node_id_for_window_group(window_id)
        {
            self.presentation_animator.cancel_all(scene_node_id);
            if self.sync_mode_transition_raise_roots() {
                self.restack_for_window_raise_change();
            }
        }
        let input_projection_changed = self.presented_presentation_frame_id != 0
            && self.presented_window_geometry(root_surface_id).is_some();
        if let Some(presentation) = self.presented_presentation.as_mut() {
            presentation
                .transforms
                .retain(|transform| transform.root_surface_id != root_surface_id);
            presentation
                .opacities
                .retain(|opacity| opacity.root_surface_id != root_surface_id);
            presentation
                .clips
                .retain(|clip| clip.root_surface_id != root_surface_id);
            presentation
                .presented_windows
                .retain(|window| window.root_surface_id() != root_surface_id);
            presentation.refresh_signature();
        }
        self.presented_window_geometries
            .retain(|window| window.root_surface_id() != root_surface_id);
        if input_projection_changed {
            self.advance_pointer_hit_generation();
        }
    }

    pub(in crate::compositor) fn cancel_presentation_geometry_for_root(
        &mut self,
        root_surface_id: u32,
    ) {
        if let Some(scene_node_id) = self.presentation_scene_node_id_for_root(root_surface_id) {
            self.presentation_animator.cancel_geometry(scene_node_id);
            if self.sync_mode_transition_raise_roots() {
                self.restack_for_window_raise_change();
            }
        }
    }

    pub(in crate::compositor) fn publish_presented_window_geometry(
        &mut self,
        frame_id: u64,
        geometry: PresentedWindowGeometry,
    ) {
        let input_projection_changed =
            self.presented_input_projection_changed(frame_id != 0, std::slice::from_ref(&geometry));
        self.presented_presentation_frame_id = frame_id;
        self.presented_window_geometries = vec![geometry];
        if input_projection_changed {
            self.advance_pointer_hit_generation();
        }
    }

    pub(in crate::compositor) fn animate_toplevel_visual_geometry(
        &mut self,
        root_surface_id: u32,
        previous_geometry: WindowGeometry,
        target_geometry: WindowGeometry,
        kind: PresentationAnimationKind,
    ) {
        let interaction_active = self.active_toplevel_resizes.contains_key(&root_surface_id)
            || self.window_interaction.is_some_and(|interaction| {
                interaction.root_surface_id == root_surface_id
                    && matches!(
                        interaction.kind,
                        WindowInteractionKind::Move | WindowInteractionKind::Resize(_)
                    )
            });
        let Some(now) = self
            .layout_animation_epoch
            .or_else(AnimationTime::monotonic_now)
        else {
            if let Some(window_id) = self.window_id_for_surface(root_surface_id)
                && let Some(scene_node_id) = self.scene_node_id_for_window_group(window_id)
            {
                self.presentation_animator.cancel_geometry(scene_node_id);
            }
            return;
        };
        let Some(scene_node_id) = self.presentation_scene_node_id_for_root(root_surface_id) else {
            return;
        };
        if interaction_active {
            self.presentation_animator.cancel_geometry(scene_node_id);
            return;
        }
        let raises_root = matches!(
            kind,
            PresentationAnimationKind::FullscreenEnter
                | PresentationAnimationKind::FullscreenExit
                | PresentationAnimationKind::MaximizeEnter
                | PresentationAnimationKind::MaximizeExit
        );
        // A canonical placement may belong to a frame that has not pageflipped
        // yet. Mode changes must begin where the user last saw the window.
        let physical_source = self
            .presented_window_geometry(root_surface_id)
            .filter(|_| raises_root)
            .map(PresentedWindowGeometry::presented_rect);
        let Some(previous) = physical_source
            .or_else(|| self.presentation_rect_for_geometry(root_surface_id, previous_geometry))
        else {
            self.presentation_animator.cancel_geometry(scene_node_id);
            return;
        };
        // Fullscreen drops the titlebar at once, so the content starts from
        // the whole decorated box and the window's top edge never jumps.
        let previous = if kind == PresentationAnimationKind::FullscreenEnter {
            self.server_decoration_outer_rect(root_surface_id, previous)
        } else {
            previous
        };
        let Some(target) = self.presentation_rect_for_geometry(root_surface_id, target_geometry)
        else {
            self.presentation_animator.cancel_geometry(scene_node_id);
            return;
        };
        let current_curve = self.animation_control.curve_for(kind);
        let Some(curve) = current_curve else {
            self.presentation_animator.cancel_geometry(scene_node_id);
            return;
        };
        if crate::compositor::fullscreen::fullscreen_trace_enabled() {
            eprintln!(
                "oblivion-one fullscreen: event=geometry_animation root_surface_id={root_surface_id} kind={kind:?} now_ns={} batched={} physical_source={physical_source:?} previous_geometry={previous_geometry:?} target_geometry={target_geometry:?} start={previous:?} target={target:?}",
                now.as_nanos(),
                self.layout_batch_depth > 0,
            );
        }
        // A retargeted track goes on from where the window is now.
        let morph_source = if self.presentation_animator.has_geometry_track(scene_node_id) {
            self.presented_window_geometry(root_surface_id)
                .map_or(previous, PresentedWindowGeometry::presented_rect)
        } else {
            previous
        };
        self.track_resize_morph(root_surface_id, morph_source, target, kind, now);
        let mutation = crate::presentation_animation::PresentationGeometryMutation::new(
            scene_node_id,
            previous,
            target,
            curve,
        );
        if self.layout_batch_depth > 0 {
            if let Some(pending) = self.pending_presentation_geometry_transaction.as_mut() {
                pending.upsert_geometry_mutation(mutation);
            }
            // The track is committed when the batch finishes, which syncs the
            // markers and restacks.
            if raises_root {
                self.mode_transition_raise_roots.insert(root_surface_id);
            }
            return;
        }
        let _ = self.presentation_animator.commit(
            crate::presentation_animation::PresentationTransactionRequest::geometry(
                now,
                vec![mutation],
            ),
        );
        if raises_root && self.presentation_animator.has_geometry_track(scene_node_id) {
            self.mode_transition_raise_roots.insert(root_surface_id);
            self.restack_for_window_raise_change();
        }
    }

    fn active_scene_renderable_surfaces(&self) -> Vec<RenderableSurface> {
        let mut surfaces = self
            .renderable_surfaces
            .iter()
            .enumerate()
            .filter(|(_, surface)| self.surface_is_visible_in_active_scene(surface.surface_id))
            .map(|(position, surface)| (position, surface.clone()))
            .collect::<Vec<_>>();
        surfaces.sort_by_key(|(position, surface)| {
            self.renderable_root_stack_key(
                self.root_surface_id_for_surface(surface.surface_id),
                *position,
            )
        });
        surfaces.into_iter().map(|(_, surface)| surface).collect()
    }

    pub(in crate::compositor) fn rebuild_active_scene_view(&mut self) -> ActiveSceneUpdate {
        let selection = self.active_scene_selection();
        let surfaces = self.active_scene_renderable_surfaces();
        let surface_indices = surfaces
            .iter()
            .enumerate()
            .map(|(index, surface)| (surface.surface_id, index))
            .collect();
        let surface_scene_nodes_in_order = surfaces
            .iter()
            .map(|surface| {
                self.scene_node_id_for_surface(surface.surface_id)
                    .expect("active renderable surface has no canonical scene node")
            })
            .collect::<Vec<_>>();
        let presentation_owner_roots_in_order = surfaces
            .iter()
            .map(|surface| self.presentation_owner_root_for_surface(surface.surface_id))
            .collect::<Vec<_>>();
        let surface_scene_nodes = surfaces
            .iter()
            .zip(surface_scene_nodes_in_order.iter().copied())
            .map(|(surface, node)| (surface.surface_id, node))
            .collect::<HashMap<_, _>>();
        let scene_node_indices = surface_scene_nodes_in_order
            .iter()
            .copied()
            .enumerate()
            .map(|(index, node)| (node, index))
            .collect();
        let popup_surface_ids = self.active_popup_surface_ids_from_state();
        self.invalidate_vrr_popup_changes(&self.active_scene_view.popup_surface_ids, &popup_surface_ids);
        let surface_origins = render::surface_origins(&surfaces);
        let surface_render_assignments = render::surface_render_space_assignments(&surfaces, 1.0);
        let previous_selection = self.active_scene_view.selection;
        let previous_surface_ids = self
            .active_scene_view
            .surfaces
            .iter()
            .map(|surface| surface.surface_id)
            .collect::<Vec<_>>();
        let surface_ids = surfaces
            .iter()
            .map(|surface| surface.surface_id)
            .collect::<Vec<_>>();
        let selection_changed = previous_selection != Some(selection);
        let topology_changed = visual_stack_topology_changed(
            &self.active_scene_view.surfaces,
            &self.active_scene_view.popup_surface_ids,
            &surfaces,
            &popup_surface_ids,
        );
        let surface_origins_changed = self.active_scene_view.surface_origins != surface_origins;
        let surface_mapping_changed = interaction_surface_mapping_changed(
            &self.active_scene_view.surfaces,
            &self.active_scene_view.surface_render_assignments,
            &surfaces,
            &surface_render_assignments,
        );
        let presentation_owner_mapping_changed =
            self.active_scene_view.presentation_owner_roots_in_order
                != presentation_owner_roots_in_order;
        let update = ActiveSceneUpdate {
            selection_changed,
            visual_scene_changed: previous_surface_ids != surface_ids
                || self.active_scene_view.popup_surface_ids != popup_surface_ids
                || surface_origins_changed,
        };
        if selection_changed
            || update.visual_scene_changed
            || topology_changed
            || surface_mapping_changed
            || presentation_owner_mapping_changed
            || self.active_scene_view.surface_scene_nodes_in_order != surface_scene_nodes_in_order
            || self
                .active_scene_view
                .surfaces
                .iter()
                .zip(&surfaces)
                .any(|(old, new)| effect_scene_surface_geometry_changed(old, new))
        {
            self.invalidate_frame_visibility();
        }
        self.active_scene_view.surfaces = surfaces;
        self.active_scene_view.surface_indices = surface_indices;
        self.active_scene_view.surface_scene_nodes = surface_scene_nodes;
        self.active_scene_view.surface_scene_nodes_in_order = surface_scene_nodes_in_order;
        self.active_scene_view.presentation_owner_roots_in_order =
            presentation_owner_roots_in_order;
        self.active_scene_view.scene_node_indices = scene_node_indices;
        self.active_scene_view.surface_origins = surface_origins;
        self.active_scene_view.surface_render_assignments = surface_render_assignments;
        self.active_scene_view.refresh_render_targets();
        self.active_scene_view.popup_surface_ids = popup_surface_ids;
        self.active_scene_view.selection = Some(selection);
        self.active_scene_view.rebuild_count =
            self.active_scene_view.rebuild_count.saturating_add(1);
        if topology_changed {
            self.advance_interaction_topology_generation();
        } else if selection_changed
            || surface_origins_changed
            || surface_mapping_changed
            || presentation_owner_mapping_changed
        {
            self.advance_pointer_hit_generation();
        }
        self.refresh_frame_work_visibility();
        self.rebuild_scene_work_index();
        if self.surface_tree_generation.is_none() {
            self.refresh_effect_scene_summary();
        }
        update
    }

    fn active_popup_surface_ids_from_state(&self) -> Vec<u32> {
        let mut popup_surface_ids = self
            .popup_surfaces
            .keys()
            .copied()
            .filter(|surface_id| {
                self.popup_nodes.get(surface_id).is_some_and(|node| {
                    node.lifecycle == PopupLifecycle::Alive
                        && node.mapped
                        && self.surface_is_visible_in_active_scene(*surface_id)
                })
            })
            .collect::<Vec<_>>();
        popup_surface_ids.sort_unstable();
        popup_surface_ids
    }

    pub(in crate::compositor) fn refresh_active_scene_popup_view(&mut self) {
        let popup_surface_ids = self.active_popup_surface_ids_from_state();
        if popup_surface_ids != self.active_scene_view.popup_surface_ids {
            self.invalidate_vrr_popup_changes(&self.active_scene_view.popup_surface_ids, &popup_surface_ids);
            self.invalidate_frame_visibility();
            self.active_scene_view.popup_surface_ids = popup_surface_ids;
            self.advance_interaction_topology_generation();
            if self.surface_tree_generation.is_none() {
                self.refresh_effect_scene_summary();
            }
        }
    }

    pub(in crate::compositor) fn refresh_active_scene_surface_order(&mut self) {
        let visible_ids = self
            .active_scene_renderable_surfaces()
            .into_iter()
            .map(|surface| surface.surface_id)
            .collect::<Vec<_>>();
        let cached_ids = self
            .active_scene_view
            .surfaces
            .iter()
            .map(|surface| surface.surface_id)
            .collect::<Vec<_>>();
        if visible_ids != cached_ids {
            self.rebuild_active_scene_view();
        }
    }

    pub(in crate::compositor) fn refresh_active_scene_surface(&mut self, surface_id: u32) {
        if self.active_scene_view.selection != Some(self.active_scene_selection()) {
            self.rebuild_active_scene_view();
            return;
        }

        let visible = self.surface_is_visible_in_active_scene(surface_id);
        let cached_index = self
            .active_scene_view
            .surface_indices
            .get(&surface_id)
            .copied();
        if !visible {
            if cached_index.is_some() {
                self.rebuild_active_scene_view();
            }
            return;
        }

        let Some(updated) = self.renderable_surface(surface_id).cloned() else {
            if cached_index.is_some() {
                self.rebuild_active_scene_view();
            }
            return;
        };
        if let Some(index) = cached_index {
            let (origin_changed, effect_scene_geometry_changed) = {
                let previous = &self.active_scene_view.surfaces[index];
                (
                    previous.x != updated.x
                        || previous.y != updated.y
                        || previous.placement != updated.placement
                        || previous.render_placement != updated.render_placement
                        || previous.width != updated.width
                        || previous.height != updated.height
                        || previous.render_target_size != updated.render_target_size
                        || previous.visual_clip != updated.visual_clip,
                    effect_scene_surface_geometry_changed(previous, &updated),
                )
            };
            let owner = self.presentation_owner_root_for_surface(surface_id);
            if origin_changed
                || effect_scene_geometry_changed
                || self.active_scene_view.presentation_owner_roots_in_order[index] != owner
            {
                self.invalidate_frame_visibility();
            }
            self.active_scene_view.surfaces[index] = updated;
            self.active_scene_view.presentation_owner_roots_in_order[index] = owner;
            if origin_changed {
                self.active_scene_view.surface_origins =
                    render::surface_origins(&self.active_scene_view.surfaces);
                self.active_scene_view.surface_render_assignments =
                    render::surface_render_space_assignments(&self.active_scene_view.surfaces, 1.0);
                self.active_scene_view.refresh_render_targets();
            }
            self.active_scene_view.incremental_surface_update_count = self
                .active_scene_view
                .incremental_surface_update_count
                .saturating_add(1);
            if effect_scene_geometry_changed && self.surface_tree_generation.is_none() {
                self.refresh_effect_scene_summary();
            }
        } else {
            self.rebuild_active_scene_view();
        }
    }

    pub(in crate::compositor) fn refresh_active_scene_surface_tree(
        &mut self,
        root_surface_id: u32,
    ) {
        self.compliance_metrics.active_root_scene_refreshes = self
            .compliance_metrics
            .active_root_scene_refreshes
            .saturating_add(1);
        if self.active_scene_view.selection != Some(self.active_scene_selection()) {
            self.rebuild_active_scene_view();
            return;
        }
        let affected = self
            .renderable_surfaces
            .iter()
            .filter(|surface| {
                self.root_surface_id_for_surface(surface.surface_id) == root_surface_id
            })
            .map(|surface| surface.surface_id)
            .collect::<Vec<_>>();
        let mut updated = 0usize;
        let mut membership_changed = false;
        let mut origins_changed = false;
        let mut effect_scene_geometry_changed = false;
        for surface_id in affected {
            let visible = self.surface_is_visible_in_active_scene(surface_id);
            let cached_index = self
                .active_scene_view
                .surface_indices
                .get(&surface_id)
                .copied();
            let Some(source) = self.renderable_surface(surface_id).cloned() else {
                membership_changed |= cached_index.is_some();
                continue;
            };
            match (visible, cached_index) {
                (true, Some(index)) => {
                    let previous = &self.active_scene_view.surfaces[index];
                    effect_scene_geometry_changed |=
                        effect_scene_surface_geometry_changed(previous, &source);
                    origins_changed |= previous.x != source.x
                        || previous.y != source.y
                        || previous.placement != source.placement
                        || previous.render_placement != source.render_placement
                        || previous.width != source.width
                        || previous.height != source.height
                        || previous.render_target_size != source.render_target_size
                        || previous.visual_clip != source.visual_clip;
                    let owner = self.presentation_owner_root_for_surface(surface_id);
                    effect_scene_geometry_changed |=
                        self.active_scene_view.presentation_owner_roots_in_order[index] != owner;
                    self.active_scene_view.surfaces[index] = source;
                    self.active_scene_view.presentation_owner_roots_in_order[index] = owner;
                    updated = updated.saturating_add(1);
                }
                (true, None) | (false, Some(_)) => membership_changed = true,
                (false, None) => {}
            }
        }
        if membership_changed {
            self.rebuild_active_scene_view();
        } else if updated > 0 {
            if origins_changed || effect_scene_geometry_changed {
                self.invalidate_frame_visibility();
            }
            if origins_changed {
                self.active_scene_view.surface_origins =
                    render::surface_origins(&self.active_scene_view.surfaces);
                self.active_scene_view.surface_render_assignments =
                    render::surface_render_space_assignments(&self.active_scene_view.surfaces, 1.0);
                self.active_scene_view.refresh_render_targets();
            }
            self.active_scene_view.incremental_surface_update_count = self
                .active_scene_view
                .incremental_surface_update_count
                .saturating_add(updated as u64);
            if effect_scene_geometry_changed && self.surface_tree_generation.is_none() {
                self.refresh_effect_scene_summary();
            }
        }
    }

    pub(in crate::compositor) fn active_scene_surfaces(&self) -> &[RenderableSurface] {
        self.active_scene_view.surfaces()
    }

    pub(in crate::compositor) fn active_scene_popup_surface_ids(&self) -> &[u32] {
        self.active_scene_view.popup_surface_ids()
    }

    pub(in crate::compositor) fn active_scene_surface_origins(&self) -> &[(i32, i32)] {
        self.active_scene_view.surface_origins()
    }

    pub(in crate::compositor) fn active_scene_render_targets(&self) -> &[SurfaceTargetRect] {
        &self.active_scene_view.surface_render_targets
    }

    pub(in crate::compositor) fn active_scene_surface_render_assignments(
        &self,
    ) -> &[render::SurfaceRenderSpaceAssignment] {
        self.active_scene_view.surface_render_assignments()
    }

    pub(in crate::compositor) fn active_scene_surface_scene_nodes_in_order(
        &self,
    ) -> &[SceneNodeId] {
        self.active_scene_view.surface_scene_nodes_in_order()
    }

    pub(in crate::compositor) fn active_scene_presentation_owner_roots_in_order(&self) -> &[u32] {
        self.active_scene_view.presentation_owner_roots_in_order()
    }

    pub(in crate::compositor) fn active_scene_surface_index(
        &self,
        surface_id: u32,
    ) -> Option<usize> {
        self.active_scene_view
            .surface_indices
            .get(&surface_id)
            .copied()
    }

    #[allow(dead_code)]
    pub(in crate::compositor) fn active_scene_node_for_surface(
        &self,
        surface_id: u32,
    ) -> Option<SceneNodeId> {
        self.active_scene_view.scene_node_id_for_surface(surface_id)
    }

    #[allow(dead_code)]
    pub(in crate::compositor) fn active_scene_surface_index_for_node(
        &self,
        scene_node_id: SceneNodeId,
    ) -> Option<usize> {
        self.active_scene_view
            .surface_index_for_scene_node(scene_node_id)
    }

    #[cfg(test)]
    #[allow(dead_code, reason = "Reserved for compositor test helpers")]
    pub(in crate::compositor) const fn active_scene_rebuild_count(&self) -> u64 {
        self.active_scene_view.rebuild_count()
    }

    #[cfg(test)]
    #[allow(dead_code, reason = "Reserved for compositor test helpers")]
    pub(in crate::compositor) const fn active_scene_surface_update_count(&self) -> u64 {
        self.active_scene_view.incremental_surface_update_count()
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

fn effect_scene_surface_geometry_changed(
    previous: &RenderableSurface,
    updated: &RenderableSurface,
) -> bool {
    previous.x != updated.x
        || previous.y != updated.y
        || previous.width != updated.width
        || previous.height != updated.height
        || previous.placement != updated.placement
        || previous.render_placement != updated.render_placement
        || previous.render_target_size != updated.render_target_size
        || previous.visual_clip != updated.visual_clip
        || previous.content_uv_extent != updated.content_uv_extent
        || previous.render_backend != updated.render_backend
        || previous.viewport_source != updated.viewport_source
        || previous.viewport_destination != updated.viewport_destination
        || previous.buffer_scale != updated.buffer_scale
        || previous.buffer_transform != updated.buffer_transform
        || previous.alpha_multiplier != updated.alpha_multiplier
        || previous.opaque_region_ref() != updated.opaque_region_ref()
        || previous.buffer.alpha_capability() != updated.buffer.alpha_capability()
}

#[cfg(test)]
mod presentation_owner_tests {
    use super::*;

    #[test]
    fn equivalent_active_scene_rebuild_does_not_invalidate_pointer_hits() {
        let mut state = CompositorState::new(None);
        state.rebuild_active_scene_view();
        let pointer_hit_generation = state.pointer_hit_generation;
        let topology_generation = state.interaction_topology_generation;

        state.rebuild_active_scene_view();

        assert_eq!(state.pointer_hit_generation, pointer_hit_generation);
        assert_eq!(state.interaction_topology_generation, topology_generation);
    }

    #[test]
    fn visibility_epoch_survives_content_only_refresh_but_not_geometry_change() {
        let mut state = CompositorState::new(None);
        let surface = super::super::desktop_window_tests::x11_shm_surface(
            701,
            80,
            60,
            SurfacePlacement::absolute_root_at(10, 20),
        );
        state.install_native_frame_test_scene(vec![surface], &[], None);
        assert!(state.active_scene_surface_index(701).is_some());
        let epoch = state.frame_visibility_epoch;
        state.renderable_surface_mut(701).unwrap().generation += 1;
        state.publish_surface_generation(701, 2, RenderGenerationCause::SurfaceCommit);
        assert_eq!(state.frame_visibility_epoch, epoch);
        state.renderable_surface_mut(701).unwrap().width += 1;
        state.publish_surface_generation(701, 3, RenderGenerationCause::SurfaceDamage);
        assert_ne!(state.frame_visibility_epoch, epoch);
    }

    #[test]
    fn root_without_window_group_has_no_presentation_owner() {
        let state = CompositorState::new(None);

        assert_eq!(state.presentation_scene_node_id_for_root(900), None);
    }
}
