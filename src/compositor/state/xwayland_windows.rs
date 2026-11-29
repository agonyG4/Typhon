use super::*;
use crate::xwayland::trace::{self, TraceFields};

impl CompositorState {
    pub(in crate::compositor) fn derive_x11_materialized_root_render_placement(
        &self,
        root_surface_id: u32,
    ) -> Option<SurfacePlacement> {
        let window_id = self.window_id_for_surface(root_surface_id)?;
        let (rect, managed_toplevel) = self.window(window_id).map(|window| {
            (
                window.x11_materialized_client_rect,
                window.kind == DesktopWindowKind::Managed
                    && window.is_normal_x11_role()
                    && window.x11_placement_policy == Some(X11PlacementPolicy::CompositorManaged),
            )
        })?;
        let rect = rect.filter(|_| managed_toplevel)?;
        if self.active_toplevel_resizes.contains_key(&root_surface_id)
            || self
                .toplevel_visual_geometries
                .contains_key(&root_surface_id)
        {
            return None;
        }
        let root = self
            .renderable_surfaces
            .iter()
            .find(|surface| surface.surface_id == root_surface_id)
            .map(|surface| (surface.x, surface.y))?;
        let x = rect.x().round() as i32;
        let y = rect.y().round() as i32;
        Some(SurfacePlacement::absolute_root_at(
            x.saturating_sub(root.0),
            y.saturating_sub(root.1),
        ))
    }

    pub(in crate::compositor) fn apply_x11_materialized_root_render_placement(
        &mut self,
        root_surface_id: u32,
    ) -> bool {
        let Some(placement) = self.derive_x11_materialized_root_render_placement(root_surface_id)
        else {
            return false;
        };
        let Some(root) = self
            .renderable_surfaces
            .iter_mut()
            .find(|surface| surface.surface_id == root_surface_id)
        else {
            return false;
        };
        root.render_placement = Some(placement);
        self.refresh_active_scene_surface_tree(root_surface_id);
        true
    }

    pub(in crate::compositor) fn retire_xwayland_attachment(&mut self, surface_id: u32) {
        let mut retired_ids = self
            .surface_topology
            .placement_surface_ids_for_root(surface_id)
            .collect::<std::collections::HashSet<_>>();
        retired_ids.insert(surface_id);
        self.xwayland
            .retired_surface_ids
            .extend(retired_ids.iter().copied());
        self.withdraw_xwayland_surface_content(surface_id);
        self.xwayland
            .buffer_ready_events
            .retain(|event| !retired_ids.contains(&event.surface_id));
        self.xwayland
            .buffer_level_events
            .retain(|(_, candidate)| !retired_ids.contains(candidate));
        for retired_id in retired_ids {
            self.cancel_pending_surface_trees_for_surface(
                retired_id,
                AcquireWatchCancelReason::SurfaceDestroyed,
            );
            self.discard_pending_presentation_feedbacks_for_surface(retired_id);
            if let Some(feedbacks) = self
                .pending_surface_presentation_feedbacks
                .remove(&retired_id)
            {
                for feedback in feedbacks {
                    feedback.feedback.discarded();
                }
            }
            self.surface_publications.remove(&retired_id);
            self.surface_damage_journals.remove(&retired_id);
            self.presented_surface_commits.remove(&retired_id);
            self.presented_surface_commit_generations
                .remove(&retired_id);
            self.surface_presentation_generations.remove(&retired_id);
            self.active_surface_presentation_commits.remove(&retired_id);
            self.clear_resize_state_for_surfaces_with_reason(
                &[retired_id],
                WindowInteractionEndReason::SurfaceDestroyed,
            );
            self.remove_current_surface_buffer(retired_id);
            if let Some(release) = self.active_dmabuf_buffers.remove(&retired_id) {
                self.queue_dmabuf_buffer_release(release);
            }
        }
    }

    pub(in crate::compositor) fn withdraw_xwayland_surface_content(
        &mut self,
        root_surface_id: u32,
    ) -> bool {
        self.pending_xwayland_visual_content
            .remove(&root_surface_id);
        let mut surface_ids = self
            .surface_topology
            .placement_surface_ids_for_root(root_surface_id)
            .collect::<rustc_hash::FxHashSet<_>>();
        surface_ids.insert(root_surface_id);

        let withdrawn_ids = self
            .renderable_surfaces
            .iter()
            .filter_map(|surface| {
                surface_ids
                    .contains(&surface.surface_id)
                    .then_some(surface.surface_id)
            })
            .collect::<std::collections::HashSet<_>>();
        let minimized_ids_removed = self
            .window_id_for_surface(root_surface_id)
            .and_then(|window_id| self.window_mut(window_id))
            .map(|window| {
                let before = window.state.minimized_surfaces_len();
                window.state.remove_minimized_surface_ids(&surface_ids);
                before != window.state.minimized_surfaces_len()
            })
            .unwrap_or(false);

        if !withdrawn_ids.is_empty() {
            let scene_effect = withdrawn_ids
                .iter()
                .any(|surface_id| self.surface_is_visible_in_active_scene(*surface_id));
            self.retain_renderable_surfaces(|surface| !withdrawn_ids.contains(&surface.surface_id));
            if scene_effect {
                self.rebuild_active_scene_view();
            } else {
                self.refresh_active_scene_surface_order();
            }
            self.invalidate_surface_origin_cache();
            self.reconcile_all_surface_output_memberships();
            self.advance_render_generation_with_scene_effect(
                RenderGenerationCause::SurfaceUnmap,
                scene_effect,
            );
        }

        self.note_lifecycle_precapture_source_withdrawal(&surface_ids);
        !withdrawn_ids.is_empty() || minimized_ids_removed
    }

    pub(in crate::compositor) fn reapply_root_visual_assignment_after_surface_publication(
        &mut self,
        root_surface_id: u32,
    ) {
        if self
            .toplevel_visual_geometries
            .contains_key(&root_surface_id)
            || self.surface_placement(root_surface_id).root_mode == RootPlacementMode::Absolute
        {
            self.update_toplevel_visual_render_assignment(root_surface_id);
        }
    }

    pub(in crate::compositor) fn transfer_xwayland_visual_state_for_attachment_replacement(
        &mut self,
        old_surface_id: u32,
        replacement_surface_id: u32,
    ) {
        if let Some(ownership) = self
            .window_open_presentation_ownership
            .remove(&old_surface_id)
        {
            self.window_open_presentation_ownership
                .insert(replacement_surface_id, ownership);
        }
        if self.pending_xwayland_visual_content.remove(&old_surface_id) {
            self.pending_xwayland_visual_content
                .insert(replacement_surface_id);
        }
        if let Some(visual) = self.toplevel_visual_geometries.remove(&old_surface_id) {
            self.toplevel_visual_geometries
                .insert(replacement_surface_id, visual);
        }
        if let Some(active_resize) = self.active_toplevel_resizes.remove(&old_surface_id) {
            self.active_toplevel_resizes
                .insert(replacement_surface_id, active_resize);
        }
        if let Some(flow) = self.resize_configure_flows.remove(&old_surface_id) {
            self.resize_configure_flows
                .insert(replacement_surface_id, flow);
        }
        if let Some(interaction) = self.window_interaction.as_mut()
            && interaction.root_surface_id == old_surface_id
        {
            interaction.root_surface_id = replacement_surface_id;
        }
    }

    pub(in crate::compositor) fn update_pending_xwayland_visual_content(
        &mut self,
        root_surface_id: u32,
    ) {
        let content_matches_visual = self
            .toplevel_visual_geometries
            .get(&root_surface_id)
            .copied()
            .zip(self.renderable_surface(root_surface_id))
            .is_some_and(|(visual, surface)| {
                surface.width == visual.width && surface.height == visual.height
            });
        if content_matches_visual {
            self.pending_xwayland_visual_content
                .remove(&root_surface_id);
        } else {
            self.pending_xwayland_visual_content.insert(root_surface_id);
        }
    }

    pub(in crate::compositor) fn clear_pending_xwayland_visual_content_if_matching(
        &mut self,
        root_surface_id: u32,
    ) {
        if !self
            .pending_xwayland_visual_content
            .contains(&root_surface_id)
        {
            return;
        }
        let content_matches_visual = self
            .toplevel_visual_geometries
            .get(&root_surface_id)
            .copied()
            .zip(self.renderable_surface(root_surface_id))
            .is_some_and(|(visual, surface)| {
                surface.width == visual.width && surface.height == visual.height
            });
        if content_matches_visual {
            self.pending_xwayland_visual_content
                .remove(&root_surface_id);
        }
    }

    pub(in crate::compositor) fn adopt_current_xwayland_surface_content(
        &mut self,
        surface_id: u32,
    ) -> bool {
        if !matches!(self.surface_role(surface_id), SurfaceRole::Xwayland) {
            return false;
        }

        let Some(surface_generation) = self
            .xwayland
            .surface_states
            .get(&surface_id)
            .map(|state| state.generation)
        else {
            return false;
        };
        if self
            .xwayland
            .client_identity
            .as_ref()
            .is_none_or(|identity| identity.generation != surface_generation)
        {
            return false;
        }

        let Some(window_id) = self.window_id_for_surface(surface_id) else {
            return false;
        };
        let Some(window) = self.window(window_id) else {
            return false;
        };
        if !matches!(
            window.backend,
            WindowBackend::X11(handle) if handle.generation() == surface_generation
        ) {
            return false;
        }
        let x11_window_minimized = window.state.is_minimized();

        let Some(current) = self.current_surface_buffers.get(&surface_id).cloned() else {
            return false;
        };
        let (materialized, shm_release, copy_to_release_us) = match current {
            CurrentSurfaceBuffer::Materialized(materialized) => (materialized, None, 0),
            CurrentSurfaceBuffer::Unmaterialized(pending) => {
                let copy_started = std::time::Instant::now();
                let materialized = match pending
                    .materialize_for_publication(None, &RenderableSurfaceDamage::Full)
                {
                    Ok(materialized) => materialized,
                    Err(_) => {
                        self.note_shm_materialization_failure(&pending);
                        return false;
                    }
                };
                (
                    materialized.0,
                    materialized.1,
                    copy_started.elapsed().as_micros() as u64,
                )
            }
        };
        let generation = self.next_render_generation_value();
        let placement = self.surface_placement(surface_id);
        let mut surface = materialized.to_renderable_surface(
            surface_id,
            placement,
            generation,
            RenderableSurfaceDamage::Full,
        );
        surface.mark_xwayland();
        let buffer_size = surface.buffer_size();
        let root_surface_id = self.root_surface_id_for_surface(surface_id);
        self.retire_window_exit_for_root(root_surface_id);

        if x11_window_minimized {
            if self
                .commit_minimized_surface_buffer(
                    root_surface_id,
                    surface_id,
                    &materialized,
                    buffer_size,
                    surface.width,
                    surface.height,
                    surface.placement,
                    generation,
                    surface.damage.clone(),
                )
                .is_err()
            {
                if let Some(release) = shm_release {
                    self.release_materialized_shm(release, copy_to_release_us);
                }
                return false;
            }
            self.clear_pending_xwayland_visual_content_if_matching(surface_id);
            self.current_surface_buffers
                .insert(surface_id, CurrentSurfaceBuffer::Materialized(materialized));
            if let Some(release) = shm_release {
                self.release_materialized_shm(release, copy_to_release_us);
            }
            self.record_surface_damage_commit_at(
                surface_id,
                self.current_surface_buffers
                    .get(&surface_id)
                    .map(CurrentSurfaceBuffer::commit_sequence),
                RenderableSurfaceDamage::Full,
                buffer_size.width,
                buffer_size.height,
            );
            self.complete_pending_xwayland_restore_for_surface(surface_id);
            return true;
        }

        if self.renderable_surface_index(surface_id).is_some() {
            self.replace_renderable_surface(surface_id, surface);
        } else {
            self.append_renderable_surface(surface);
        }
        self.clear_pending_xwayland_visual_content_if_matching(surface_id);
        self.current_surface_buffers
            .insert(surface_id, CurrentSurfaceBuffer::Materialized(materialized));
        if let Some(release) = shm_release {
            self.release_materialized_shm(release, copy_to_release_us);
        }
        self.record_surface_damage_commit_at(
            surface_id,
            self.current_surface_buffers
                .get(&surface_id)
                .map(CurrentSurfaceBuffer::commit_sequence),
            RenderableSurfaceDamage::Full,
            buffer_size.width,
            buffer_size.height,
        );
        self.reorder_renderable_surfaces_by_committed_stack();
        self.reapply_root_visual_assignment_after_surface_publication(surface_id);
        self.apply_x11_materialized_root_render_placement(root_surface_id);
        self.publish_surface_generation(
            surface_id,
            generation,
            RenderGenerationCause::SurfaceCommit,
        );
        true
    }

    pub(in crate::compositor) fn commit_xwayland_surface_buffer(
        &mut self,
        surface_id: u32,
        current: impl Into<CurrentSurfaceBuffer>,
        frame_callbacks: Vec<wl_callback::WlCallback>,
        source: SurfacePublicationSource,
    ) -> bool {
        let current = current.into();
        if self.xwayland.retired_surface_ids.contains(&surface_id) {
            if let CurrentSurfaceBuffer::Unmaterialized(pending) = current {
                self.release_unmaterialized_pending_buffer(pending, false);
            }
            self.complete_frame_callbacks(frame_callbacks);
            return false;
        }
        let root_surface_id = self.root_surface_id_for_surface(surface_id);
        if self.window_id_for_surface(root_surface_id).is_none() {
            if let CurrentSurfaceBuffer::Unmaterialized(pending) = current {
                return self.commit_unassigned_surface_buffer(
                    surface_id,
                    pending,
                    frame_callbacks,
                    source,
                );
            } else {
                self.complete_frame_callbacks(frame_callbacks);
            }
            return false;
        }
        let x11_window_minimized = self
            .window_id_for_surface(root_surface_id)
            .and_then(|window_id| self.window(window_id))
            .is_some_and(|window| {
                matches!(window.backend, WindowBackend::X11(_)) && window.state.is_minimized()
            });
        let (pending, materialized, shm_release, copy_to_release_us) = match current {
            CurrentSurfaceBuffer::Materialized(materialized) => (None, materialized, None, 0),
            CurrentSurfaceBuffer::Unmaterialized(pending) => {
                let copy_started = std::time::Instant::now();
                let materialized = match pending
                    .materialize_for_publication(None, &RenderableSurfaceDamage::Full)
                {
                    Ok(materialized) => materialized,
                    Err(_) => {
                        self.note_shm_materialization_failure(&pending);
                        self.release_unmaterialized_pending_buffer(pending, false);
                        self.complete_frame_callbacks(frame_callbacks);
                        return false;
                    }
                };
                (
                    Some(pending),
                    materialized.0,
                    materialized.1,
                    copy_started.elapsed().as_micros() as u64,
                )
            }
        };
        let commit_sequence = materialized.commit_sequence;
        let buffer_id = materialized.buffer_id();
        let association_serial = self
            .xwayland
            .associations
            .serial_for_surface(surface_id)
            .map(|(_, serial)| serial.get());
        let generation = self.next_render_generation_value();
        let placement = self.surface_placement(root_surface_id);
        let mut surface = materialized.to_renderable_surface(
            surface_id,
            placement,
            generation,
            RenderableSurfaceDamage::Full,
        );
        surface.mark_xwayland();
        let minimized_source = x11_window_minimized.then(|| {
            (
                materialized.clone(),
                surface.width,
                surface.height,
                surface.placement,
                surface.damage.clone(),
            )
        });
        let renderable_index = self.content_renderable_surface_index(surface_id);
        let existing_surface =
            renderable_index.and_then(|index| self.renderable_surfaces.get(index));
        let old_render_placement = existing_surface.and_then(|existing| existing.render_placement);
        let old_visual_clip = existing_surface.and_then(|existing| existing.visual_clip.clone());
        let content_replacement_in_place = !x11_window_minimized
            && existing_surface.is_some_and(|existing| existing.placement == placement);
        if content_replacement_in_place {
            surface.render_placement = old_render_placement;
            surface.visual_clip = old_visual_clip.clone();
        }
        let visual_geometry = self
            .toplevel_visual_geometries
            .get(&root_surface_id)
            .copied();
        let active_resize = visual_geometry.and_then(|visual| visual.active_resize);
        let content_pending = self
            .pending_xwayland_visual_content
            .contains(&root_surface_id);
        let reapply_visual_assignment = !content_replacement_in_place || content_pending;
        let xid = self
            .window_id_for_surface(root_surface_id)
            .and_then(|window_id| self.window(window_id))
            .and_then(|window| match window.backend {
                WindowBackend::X11(handle) => Some(handle.xid()),
                WindowBackend::Xdg(_) => None,
            });
        let buffer_size = surface.buffer_size();
        let fresh_render_placement_before_reapply = surface.render_placement;
        let fresh_visual_clip_before_reapply = surface.visual_clip.clone();
        trace::emit("xwayland_visual_assignment_before_reapply", || {
            TraceFields::new()
                .field("root_surface_id", root_surface_id)
                .field("surface_id", surface_id)
                .optional("xid", xid)
                .field("active_resize", format!("{active_resize:?}"))
                .field("content_pending", content_pending)
                .field("visual_geometry", format!("{visual_geometry:?}"))
                .field("committed_buffer_size", format!("{buffer_size:?}"))
                .field("old_render_placement", format!("{old_render_placement:?}"))
                .field("old_visual_clip", format!("{old_visual_clip:?}"))
                .field(
                    "fresh_render_placement_before_reapply",
                    format!("{fresh_render_placement_before_reapply:?}"),
                )
                .field(
                    "fresh_visual_clip_before_reapply",
                    format!("{fresh_visual_clip_before_reapply:?}"),
                )
        });
        if let Some(pending) = pending.as_ref() {
            self.track_committed_buffer_lifetime(surface_id, pending);
        }
        self.current_surface_buffers
            .insert(surface_id, CurrentSurfaceBuffer::Materialized(materialized));
        if let Some(release) = shm_release {
            self.release_materialized_shm(release, copy_to_release_us);
        }
        trace::emit("xwayland_commit_observed", || {
            TraceFields::new()
                .field("source", "wayland")
                .field("surface_id", surface_id)
                .field("commit_sequence", commit_sequence.get())
                .field("buffer_id", buffer_id.get())
                .field("buffer_width", buffer_size.width)
                .field("buffer_height", buffer_size.height)
                .optional("association_serial", association_serial)
                .field("buffer_ready_level", true)
        });
        if content_replacement_in_place {
            self.replace_renderable_surface(surface_id, surface);
            let mut metrics = self.locality_metrics.get();
            metrics.xwayland_content_replacements =
                metrics.xwayland_content_replacements.saturating_add(1);
            self.locality_metrics.set(metrics);
            self.clear_pending_xwayland_visual_content_if_matching(root_surface_id);
        } else {
            self.retain_renderable_surfaces(|existing| existing.surface_id != surface_id);
            if !x11_window_minimized {
                self.append_renderable_surface(surface);
            }
            self.clear_pending_xwayland_visual_content_if_matching(root_surface_id);
        }
        self.record_surface_publication(
            surface_id,
            root_surface_id,
            commit_sequence,
            Some(buffer_id),
            source,
            None,
        );
        self.record_surface_damage_commit_at(
            surface_id,
            Some(commit_sequence),
            RenderableSurfaceDamage::Full,
            buffer_size.width,
            buffer_size.height,
        );
        if let Some((materialized, width, height, placement, damage)) = minimized_source
            && self
                .commit_minimized_surface_buffer(
                    root_surface_id,
                    surface_id,
                    &materialized,
                    buffer_size,
                    width,
                    height,
                    placement,
                    generation,
                    damage,
                )
                .is_ok()
        {
            self.complete_pending_xwayland_restore_for_surface(surface_id);
        }
        if !x11_window_minimized {
            if reapply_visual_assignment {
                if !content_replacement_in_place {
                    let reordered = self.reorder_renderable_surfaces_by_committed_stack();
                    if reordered {
                        let mut metrics = self.locality_metrics.get();
                        metrics.xwayland_topology_reorders =
                            metrics.xwayland_topology_reorders.saturating_add(1);
                        self.locality_metrics.set(metrics);
                    }
                }
                self.reapply_root_visual_assignment_after_surface_publication(root_surface_id);
                self.apply_x11_materialized_root_render_placement(root_surface_id);
                let mut metrics = self.locality_metrics.get();
                metrics.xwayland_full_visual_reassignments =
                    metrics.xwayland_full_visual_reassignments.saturating_add(1);
                self.locality_metrics.set(metrics);
            }
            let render_placement_after_reapply = self
                .renderable_surface(surface_id)
                .and_then(|existing| existing.render_placement);
            let visual_clip_after_reapply = self
                .renderable_surface(surface_id)
                .and_then(|existing| existing.visual_clip.clone());
            let content_pending_after_reapply = self
                .pending_xwayland_visual_content
                .contains(&root_surface_id);
            trace::emit("xwayland_visual_assignment_after_reapply", || {
                TraceFields::new()
                    .field("root_surface_id", root_surface_id)
                    .field("surface_id", surface_id)
                    .optional("xid", xid)
                    .field("active_resize", format!("{active_resize:?}"))
                    .field("content_pending", content_pending_after_reapply)
                    .field("visual_geometry", format!("{visual_geometry:?}"))
                    .field("committed_buffer_size", format!("{buffer_size:?}"))
                    .field("old_render_placement", format!("{old_render_placement:?}"))
                    .field("old_visual_clip", format!("{old_visual_clip:?}"))
                    .field(
                        "fresh_render_placement_before_reapply",
                        format!("{fresh_render_placement_before_reapply:?}"),
                    )
                    .field(
                        "fresh_visual_clip_before_reapply",
                        format!("{fresh_visual_clip_before_reapply:?}"),
                    )
                    .field(
                        "render_placement_after_reapply",
                        format!("{render_placement_after_reapply:?}"),
                    )
                    .field(
                        "visual_clip_after_reapply",
                        format!("{visual_clip_after_reapply:?}"),
                    )
            });
            self.publish_surface_generation(
                surface_id,
                generation,
                RenderGenerationCause::SurfaceCommit,
            );
        }
        self.note_xwayland_buffer_ready(surface_id);
        self.note_xwayland_commit_observed(
            surface_id,
            commit_sequence,
            Some(buffer_id),
            Some(buffer_size),
        );
        if x11_window_minimized {
            self.complete_frame_callbacks(frame_callbacks);
        } else {
            self.queue_frame_callbacks_for_surface(surface_id, frame_callbacks);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_surface(surface_id: u32, width: u32, height: u32) -> RenderableSurface {
        let identity = BufferIdAllocator::default()
            .allocate()
            .expect("test buffer identity");
        RenderableSurface {
            alpha_multiplier: u32::MAX,
            surface_id,
            x: 0,
            y: 0,
            width,
            height,
            placement: SurfacePlacement::root(),
            render_backend: SurfaceRenderBackend::NativeWayland,
            render_placement: None,
            visual_clip: None,
            render_target_size: None,
            content_uv_extent: None,
            generation: 1,
            commit_sequence: SurfaceCommitSequence::initial(),
            buffer: crate::render_backend::buffer::CommittedSurfaceBuffer::shm_snapshot(
                identity,
                BufferSize::new(width, height).expect("test size"),
                vec![0; width as usize * height as usize],
            ),
            viewport_source: None,
            viewport_destination: None,
            buffer_scale: 1,
            buffer_transform: wl_output::Transform::Normal,
            damage: RenderableSurfaceDamage::Full,
        }
    }

    #[test]
    fn xwayland_withdrawal_unpublishes_render_tree_without_forgetting_placement() {
        let mut state = CompositorState::default();
        let root_id = 42;
        let child_id = 43;
        state.append_renderable_surface(test_surface(root_id, 10, 10));
        state.append_renderable_surface(test_surface(child_id, 1, 1));
        assert!(state.set_surface_placement(root_id, SurfacePlacement::absolute_root_at(10, 10),));
        assert!(
            state.set_surface_placement(child_id, SurfacePlacement::subsurface(root_id, 1, 1),)
        );
        let generation = state.render_generation;

        assert!(state.withdraw_xwayland_surface_content(root_id));

        assert!(state.renderable_surfaces.is_empty());
        assert_eq!(
            state.surface_placement(root_id),
            SurfacePlacement::absolute_root_at(10, 10),
        );
        assert_eq!(
            state.surface_placement(child_id),
            SurfacePlacement::subsurface(root_id, 1, 1),
        );
        assert!(state.render_generation > generation);
        assert!(!state.withdraw_xwayland_surface_content(root_id));
    }
}
