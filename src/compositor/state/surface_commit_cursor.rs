use super::*;
use crate::compositor::state_data::SurfaceContentMapping;

impl CompositorState {
    pub(in crate::compositor) fn adopt_current_cursor_surface_content(
        &mut self,
        surface_id: u32,
    ) -> bool {
        let has_cursor_role = matches!(self.surface_role(surface_id), SurfaceRole::Cursor);
        debug_assert!(has_cursor_role);
        if !has_cursor_role || self.client_cursor_surfaces.contains_key(&surface_id) {
            return false;
        }

        let Some(current) = self.current_surface_buffers.get(&surface_id) else {
            return false;
        };
        if !current.rgb_transfer().is_identity() {
            return false;
        }
        let current = current.clone();
        let (materialized, shm_release, copy_to_release_us) = match current {
            CurrentSurfaceBuffer::Materialized(materialized) => (materialized, None, 0),
            CurrentSurfaceBuffer::Unmaterialized(pending) => {
                let copy_started = std::time::Instant::now();
                let (materialized, shm_release) = match pending
                    .materialize_for_publication(None, &RenderableSurfaceDamage::Full)
                {
                    Ok(materialized) => materialized,
                    Err(_) => {
                        self.note_shm_materialization_failure(&pending);
                        return false;
                    }
                };
                (
                    materialized,
                    shm_release,
                    copy_started.elapsed().as_micros() as u64,
                )
            }
        };

        let generation = self.next_render_generation_value();
        let commit_sequence = materialized.commit_sequence;
        let surface = materialized.to_renderable_surface(
            surface_id,
            SurfacePlacement::root(),
            generation,
            RenderableSurfaceDamage::Full,
        );
        let buffer_size = surface.buffer_size();

        // The original commit already established this attachment's lifetime.
        // Replacing only the representation here preserves DMA-BUF release ownership.
        self.current_surface_buffers
            .insert(surface_id, CurrentSurfaceBuffer::Materialized(materialized));
        self.client_cursor_surfaces.insert(surface_id, surface);
        if let Some(release) = shm_release {
            self.release_materialized_shm(release, copy_to_release_us);
        }
        self.record_surface_damage_commit_at(
            surface_id,
            Some(commit_sequence),
            RenderableSurfaceDamage::Full,
            buffer_size.width,
            buffer_size.height,
        );
        self.set_render_generation(generation, RenderGenerationCause::CursorState);
        self.refresh_presentation_feedback_eligibility();
        true
    }

    pub(in crate::compositor) fn commit_cursor_surface_buffer(
        &mut self,
        surface_id: u32,
        pending: PendingSurfaceBuffer,
        _damage: RenderableSurfaceDamage,
        frame_callbacks: Vec<wl_callback::WlCallback>,
    ) -> bool {
        let commit_sequence = pending.commit_sequence;
        let commit_id = SurfaceCommitId::from_sequence(commit_sequence);
        let copy_started = std::time::Instant::now();
        let (materialized, shm_release) =
            match pending.materialize_for_publication(None, &RenderableSurfaceDamage::Full) {
                Ok(materialized) => materialized,
                Err(_) => {
                    self.note_shm_materialization_failure(&pending);
                    self.release_unmaterialized_pending_buffer(pending, false);
                    self.complete_frame_callbacks(frame_callbacks);
                    return false;
                }
            };
        let copy_to_release_us = copy_started.elapsed().as_micros() as u64;
        self.unmap_surface_content(surface_id);
        let generation = self.next_render_generation_value();
        let damage = RenderableSurfaceDamage::Full;
        let surface = materialized.to_renderable_surface(
            surface_id,
            SurfacePlacement::root(),
            generation,
            damage,
        );
        let buffer_size = surface.buffer_size();
        let hotspot = self
            .focused_client_cursor
            .as_ref()
            .and_then(ClientCursorChoice::surface)
            .filter(|active| active.surface_id == surface_id)
            .map(|active| (active.hotspot_x, active.hotspot_y));
        let client = self
            .surface_resources
            .get(&surface_id)
            .map(wayland_resource_client_label)
            .unwrap_or_else(|| "unknown".to_string());
        let output_scale = f64::from(self.output_scale.preferred_scale()) / 120.0;
        pointer_debug_log_lazy(|| {
            cursor_geometry_debug_message(
                "published",
                &client,
                surface_id,
                &format!("{:?}", surface.buffer_source()),
                buffer_size.width,
                buffer_size.height,
                surface.buffer_scale,
                surface.buffer_transform,
                surface.width,
                surface.height,
                hotspot,
                surface.viewport_destination,
                output_scale,
            )
        });
        self.note_explicit_commit_published(commit_id);
        self.track_committed_buffer_lifetime(surface_id, &pending);
        self.replace_current_surface_buffer(
            surface_id,
            CurrentSurfaceBuffer::Materialized(materialized),
        );
        if let Some(release) = shm_release {
            self.release_materialized_shm(release, copy_to_release_us);
        }
        self.client_cursor_surfaces.insert(surface_id, surface);
        if let Some(active) = self
            .focused_client_cursor
            .as_ref()
            .and_then(ClientCursorChoice::surface)
            .filter(|active| active.surface_id == surface_id)
            .cloned()
            && self
                .cursor_visibility
                .client_hidden_pointer
                .as_ref()
                .is_some_and(|pointer| same_wayland_resource(pointer, &active.pointer))
        {
            self.cursor_visibility.client_hidden_pointer = None;
            self.cursor_visibility.client_cursor_pointer = Some(active.pointer);
            self.sync_cursor_visibility_request();
            pointer_debug_log_lazy(|| {
                format!(
                    "cursor surface buffer restored surface={} reason=new-client-buffer",
                    surface_id
                )
            });
        }
        self.record_surface_damage_commit_at(
            surface_id,
            Some(commit_sequence),
            RenderableSurfaceDamage::Full,
            buffer_size.width,
            buffer_size.height,
        );
        self.set_render_generation(generation, RenderGenerationCause::CursorCommit);
        if self
            .focused_client_cursor
            .as_ref()
            .and_then(ClientCursorChoice::surface)
            .is_some_and(|active| active.surface_id == surface_id)
        {
            self.queue_frame_callbacks_for_surface(surface_id, frame_callbacks);
        } else {
            self.complete_frame_callbacks(frame_callbacks);
        }
        self.refresh_presentation_feedback_eligibility();
        true
    }

    pub(in crate::compositor) fn commit_cursor_surface_mapping_only(
        &mut self,
        surface_id: u32,
        commit_sequence: SurfaceCommitSequence,
        damage: Option<RenderableSurfaceDamage>,
        mapping: SurfaceContentMapping,
    ) -> bool {
        let Some(current) = self.current_surface_buffers.get(&surface_id).cloned() else {
            return false;
        };
        let Ok(buffer_width) = current.width() else {
            return false;
        };
        let Ok(buffer_height) = current.height() else {
            return false;
        };
        let Some(buffer_size) = BufferSize::new(buffer_width, buffer_height) else {
            return false;
        };
        let mapping_changed = current.current_content_mapping() != Ok(mapping);
        if damage.is_none() && !mapping_changed {
            if let Some(current) = self.current_surface_buffers.get_mut(&surface_id) {
                current.update_content_mapping(mapping, commit_sequence);
            }
            return true;
        }
        let damage = damage.unwrap_or(RenderableSurfaceDamage::Empty);
        let damage = if mapping_changed {
            RenderableSurfaceDamage::Full
        } else {
            damage
        };
        let generation = self.next_render_generation_value();
        let Some(existing) = self.client_cursor_surfaces.get_mut(&surface_id) else {
            return false;
        };
        let damage = if existing.buffer_size() == buffer_size {
            damage.normalized_for_surface(buffer_width, buffer_height)
        } else {
            RenderableSurfaceDamage::Full
        };
        existing.width = mapping.surface_size.width;
        existing.height = mapping.surface_size.height;
        existing.x = mapping.x;
        existing.y = mapping.y;
        existing.generation = generation;
        existing.commit_sequence = commit_sequence;
        existing.buffer_scale = mapping.buffer_scale;
        existing.buffer_transform = mapping.buffer_transform;
        existing.viewport_source = mapping.viewport_source;
        existing.viewport_destination = mapping.viewport_destination;
        if let Some(current) = self.current_surface_buffers.get_mut(&surface_id) {
            current.update_content_mapping(mapping, commit_sequence);
        }
        let journal_damage = damage.clone();
        existing.damage = existing.damage.clone().union(
            damage,
            existing.buffer_size().width,
            existing.buffer_size().height,
        );
        let logical_width = existing.width;
        let logical_height = existing.height;
        let buffer_scale = existing.buffer_scale;
        let buffer_transform = existing.buffer_transform;
        let viewport_destination = existing.viewport_destination;
        let client = self
            .surface_resources
            .get(&surface_id)
            .map(wayland_resource_client_label)
            .unwrap_or_else(|| "unknown".to_string());
        let output_scale = f64::from(self.output_scale.preferred_scale()) / 120.0;
        pointer_debug_log_lazy(|| {
            cursor_geometry_debug_message(
                "retained-mapping",
                &client,
                surface_id,
                "unchanged",
                buffer_size.width,
                buffer_size.height,
                buffer_scale,
                buffer_transform,
                logical_width,
                logical_height,
                None,
                viewport_destination,
                output_scale,
            )
        });
        let journal_size = existing.buffer_size();
        self.record_surface_damage_commit_at(
            surface_id,
            Some(commit_sequence),
            journal_damage,
            journal_size.width,
            journal_size.height,
        );
        self.set_render_generation(generation, RenderGenerationCause::CursorCommit);
        if let Some(active) = self
            .focused_client_cursor
            .as_ref()
            .and_then(ClientCursorChoice::surface)
            .filter(|active| active.surface_id == surface_id)
            .cloned()
            && self
                .cursor_visibility
                .client_hidden_pointer
                .as_ref()
                .is_some_and(|pointer| same_wayland_resource(pointer, &active.pointer))
        {
            self.cursor_visibility.client_hidden_pointer = None;
            self.cursor_visibility.client_cursor_pointer = Some(active.pointer);
            self.sync_cursor_visibility_request();
        }
        true
    }

    pub(in crate::compositor) fn commit_cursor_surface_removal_request(&mut self, surface_id: u32) {
        let removed = self.client_cursor_surfaces.remove(&surface_id).is_some();
        self.remove_current_surface_buffer(surface_id);
        if let Some(release) = self.active_dmabuf_buffers.remove(&surface_id) {
            self.queue_dmabuf_buffer_release(release);
        }
        let active_cursor_pointer = self
            .focused_client_cursor
            .as_ref()
            .and_then(ClientCursorChoice::surface)
            .filter(|active| active.surface_id == surface_id)
            .map(|active| active.pointer.clone());
        if let Some(pointer) = active_cursor_pointer {
            self.focused_client_cursor = Some(ClientCursorChoice::Hidden {
                pointer: pointer.clone(),
            });
            self.cursor_visibility.client_cursor_pointer = None;
            self.cursor_visibility.client_hidden_pointer = Some(pointer);
            self.advance_render_generation(RenderGenerationCause::CursorState);
            self.sync_cursor_visibility_request();
            pointer_debug_log_lazy(|| {
                format!(
                    "cursor surface buffer removed surface={} reason=null-buffer-commit",
                    surface_id
                )
            });
        } else if removed {
            self.advance_render_generation(RenderGenerationCause::CursorCommit);
            pointer_debug_log_lazy(|| {
                format!("cursor surface buffer removed surface={}", surface_id)
            });
        }
    }
}
