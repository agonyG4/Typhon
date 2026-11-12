use super::*;

use crate::wm::LayoutMembership;

impl CompositorState {
    pub(in crate::compositor) fn transition_x11_window_mode_from_source(
        &mut self,
        window_id: WindowId,
        mode: ToplevelMode,
        minimized: bool,
        source: WindowModeRequestSource,
    ) -> bool {
        self.transition_x11_window_mode_with_target(window_id, mode, minimized, None, source)
    }

    pub(in crate::compositor) fn transition_x11_window_mode_for_interaction(
        &mut self,
        window_id: WindowId,
        target_geometry: WindowGeometry,
    ) -> bool {
        self.transition_x11_window_mode_with_target(
            window_id,
            ToplevelMode::Normal,
            false,
            Some((target_geometry, VisualGeometryTransition::Immediate)),
            WindowModeRequestSource::OtherInternal,
        )
    }

    fn transition_x11_window_mode_with_target(
        &mut self,
        window_id: WindowId,
        mode: ToplevelMode,
        minimized: bool,
        interaction_target: Option<(WindowGeometry, VisualGeometryTransition)>,
        source: WindowModeRequestSource,
    ) -> bool {
        let Some((root_surface_id, current_mode, current_minimized, current_geometry)) = self
            .window(window_id)
            .filter(|window| matches!(window.backend, WindowBackend::X11(_)))
            .map(|window| {
                (
                    window.root_surface_id,
                    window.state.mode(),
                    window.state.is_minimized(),
                    window.x11_geometry.map(|geometry| geometry.frame),
                )
            })
        else {
            return false;
        };
        let mode_changed = current_mode != mode;
        let minimized_changed = current_minimized != minimized;
        if !mode_changed && !minimized_changed {
            return false;
        }
        if mode_changed && mode == ToplevelMode::Fullscreen {
            self.settle_workspace_presentation_for_incompatible_transition(
                crate::compositor::state::workspace_presentation::WorkspacePresentationFallbackReason::FullscreenTransition,
            );
        }
        if !mode_changed && minimized_changed && interaction_target.is_none() {
            if minimized {
                if !self.minimize_desktop_window(window_id) {
                    if let Some(window) = self.window_mut(window_id) {
                        window.state.mark_minimized_without_surfaces();
                    }
                    self.queue_backend_state(window_id);
                    self.mark_astrea_toplevel_dirty(window_id);
                }
            } else if !self.restore_minimized_desktop_window(window_id) {
                self.queue_backend_state(window_id);
                self.mark_astrea_toplevel_dirty(window_id);
            }
            return true;
        }
        let source_geometry = self
            .toplevel_visual_geometries
            .contains_key(&root_surface_id)
            .then(|| self.current_visual_root_window_geometry(root_surface_id))
            .flatten()
            .or(current_geometry)
            .or_else(|| self.current_visual_root_window_geometry(root_surface_id))
            .or_else(|| self.current_root_window_geometry(root_surface_id))
            .unwrap_or_else(|| WindowGeometry::new(self.surface_placement(root_surface_id), 1, 1));
        let presentation = self.mode_transition_presentation(root_surface_id);
        let window_open_was_active = self.window_open_presentation_active(root_surface_id);
        let instant_maximize_during_window_open =
            self.suppress_maximize_animation_for_active_window_open(root_surface_id, mode);
        let restore_geometry = if mode_changed && mode != ToplevelMode::Normal {
            Some(source_geometry)
        } else {
            None
        };
        if let Some(restore_geometry) = restore_geometry
            && let Some(window) = self.window_mut(window_id)
        {
            window.state.capture_restore_geometry(restore_geometry);
        }

        if (mode_changed || minimized_changed)
            && let Some(location) = self
                .window(window_id)
                .and_then(|window| window.management)
                .filter(|management| management.layout() == LayoutMembership::Tiled)
                .map(|management| management.location())
        {
            self.cancel_tiled_resize_for_location(
                location,
                WindowInteractionEndReason::ModeTransition,
            );
        }
        if mode_changed {
            self.clear_resize_state_for_surfaces_with_reason(
                &[root_surface_id],
                WindowInteractionEndReason::ModeTransition,
            );
        }
        if !minimized && current_minimized {
            self.restore_minimized_desktop_window(window_id);
        }

        let target_geometry = if let Some((target_geometry, _)) = interaction_target {
            target_geometry
        } else if mode == ToplevelMode::Normal && mode_changed {
            self.current_tiled_geometry(window_id)
                .or_else(|| {
                    self.window_mut(window_id)
                        .and_then(|window| window.state.take_restore_geometry())
                })
                .or_else(|| self.current_root_window_geometry(root_surface_id))
                .or(current_geometry)
                .unwrap_or_else(|| {
                    WindowGeometry::new(self.surface_placement(root_surface_id), 1, 1)
                })
        } else {
            debug_assert_ne!(
                mode,
                ToplevelMode::Normal,
                "Normal X11 geometry must come from window-owned state"
            );
            self.window_geometry_for_surface_mode(root_surface_id, mode)
        };
        if mode_changed {
            self.trace_window_mode_request(root_surface_id, mode, source, Some(target_geometry));
        }
        if let Some(window) = self.window_mut(window_id) {
            window.state.set_mode(mode);
        }

        let geometry_changed = current_geometry != Some(target_geometry);
        let transition = if instant_maximize_during_window_open {
            VisualGeometryTransition::Immediate
        } else {
            interaction_target.map_or_else(
                || mode_visual_transition(presentation, current_mode, mode, source_geometry),
                |(_, transition)| transition,
            )
        };
        if geometry_changed || mode_changed || minimized_changed {
            let _ = self.set_x11_frame_geometry_from_source(
                window_id,
                target_geometry,
                X11GeometryAuthoritySource::WindowMode,
            );
            self.set_surface_placement_with_cause(
                root_surface_id,
                target_geometry.placement,
                RenderGenerationCause::WindowMode,
            );
            if instant_maximize_during_window_open {
                self.cancel_window_open_presentation_ownership(root_surface_id);
            }
            self.install_x11_visual_geometry_with_transition(
                root_surface_id,
                target_geometry,
                transition,
            );
            if interaction_target.is_none() && !instant_maximize_during_window_open {
                self.retarget_window_open_after_mode_transition(
                    root_surface_id,
                    presentation,
                    window_open_was_active,
                );
            }
        }

        if minimized
            && !current_minimized
            && !self.minimize_desktop_window(window_id)
            && let Some(window) = self.window_mut(window_id)
        {
            window.state.mark_minimized_without_surfaces();
        }

        if geometry_changed || mode_changed {
            self.queue_backend_configure(window_id, target_geometry, mode, false);
        }
        if mode == ToplevelMode::Fullscreen && !minimized {
            self.set_fullscreen_presentation_owner(root_surface_id);
        } else {
            self.clear_fullscreen_presentation_owner(root_surface_id);
        }
        if mode_changed
            && (mode == ToplevelMode::Fullscreen || current_mode == ToplevelMode::Fullscreen)
        {
            self.restack_for_window_raise_change();
        }
        self.queue_backend_state(window_id);
        self.mark_astrea_toplevel_dirty(window_id);
        if interaction_target.is_some()
            && let Some(window) = self.window_mut(window_id)
        {
            let _ = window.state.take_restore_geometry();
        }
        true
    }

    #[cfg(test)]
    pub(in crate::compositor) fn set_x11_frame_geometry(
        &mut self,
        window_id: WindowId,
        geometry: WindowGeometry,
    ) -> bool {
        self.set_x11_frame_geometry_from_source(
            window_id,
            geometry,
            X11GeometryAuthoritySource::CompositorPolicy,
        )
    }

    pub(in crate::compositor) fn set_x11_frame_geometry_from_source(
        &mut self,
        window_id: WindowId,
        geometry: WindowGeometry,
        source: X11GeometryAuthoritySource,
    ) -> bool {
        let Some(materialized_client_rect) =
            self.materialized_x11_client_rect_for_frame(window_id, geometry)
        else {
            return false;
        };
        let old_geometry = self
            .window(window_id)
            .and_then(|window| window.x11_geometry);
        let old_materialized = self
            .window(window_id)
            .and_then(|window| window.x11_materialized_client_rect);
        let Some(window) = self.window_mut(window_id) else {
            return false;
        };
        let Some(x11_geometry) = window.x11_geometry.as_mut() else {
            return false;
        };
        x11_geometry.client = crate::xwayland::xwm::X11Geometry {
            x: materialized_client_rect.x().round() as i32,
            y: materialized_client_rect.y().round() as i32,
            width: geometry.width,
            height: geometry.height,
        };
        x11_geometry.frame = geometry;
        window.x11_materialized_client_rect = Some(materialized_client_rect);
        self.trace_x11_geometry_authority_change(
            window_id,
            source,
            old_geometry.map(|geometry| geometry.client),
            old_geometry.map(|geometry| geometry.frame),
            old_materialized,
        );
        true
    }

    pub(in crate::compositor) fn promote_x11_resize_geometry(
        &mut self,
        handle: crate::xwayland::X11WindowHandle,
        geometry: crate::xwayland::xwm::X11Geometry,
        resize_epoch: u64,
    ) -> bool {
        let Some(window_id) = self.window_id_for_x11_handle(handle) else {
            return false;
        };
        let Some(root_surface_id) = self.window(window_id).map(|window| window.root_surface_id)
        else {
            return false;
        };
        let Some(active) = self.active_toplevel_resizes.get(&root_surface_id).copied() else {
            return false;
        };
        let Some(visual) = self.toplevel_visual_geometries.get(&root_surface_id) else {
            return false;
        };
        if active.interaction_id.get() != resize_epoch
            || active.superseded_by_move
            || visual.active_resize != Some(active.interaction_id)
        {
            return false;
        }
        let Some(filtered) = self.filter_x11_geometry(handle, geometry) else {
            return false;
        };
        let placement = SurfacePlacement::absolute_root_at(filtered.x, filtered.y);
        let frame = WindowGeometry::new(placement, filtered.width, filtered.height);
        let Some(materialized_client_rect) =
            self.materialized_x11_client_rect_for_frame(window_id, frame)
        else {
            return false;
        };
        let old_geometry = self
            .window(window_id)
            .and_then(|window| window.x11_geometry);
        let old_materialized = self
            .window(window_id)
            .and_then(|window| window.x11_materialized_client_rect);
        let Some(window) = self.window_mut(window_id) else {
            return false;
        };
        let placement_policy = window.x11_placement_policy;
        let Some(x11_geometry) = window.x11_geometry.as_mut() else {
            return false;
        };
        x11_geometry.client = if placement_policy == Some(X11PlacementPolicy::CompositorManaged) {
            crate::xwayland::xwm::X11Geometry {
                x: placement.local_x,
                y: placement.local_y,
                ..filtered
            }
        } else {
            crate::xwayland::xwm::X11Geometry {
                x: materialized_client_rect.x().round() as i32,
                y: materialized_client_rect.y().round() as i32,
                width: filtered.width,
                height: filtered.height,
            }
        };
        x11_geometry.frame = frame;
        window.x11_materialized_client_rect = Some(materialized_client_rect);
        self.trace_x11_geometry_authority_change(
            window_id,
            X11GeometryAuthoritySource::InteractiveResize,
            old_geometry.map(|geometry| geometry.client),
            old_geometry.map(|geometry| geometry.frame),
            old_materialized,
        );
        resize_debug_log(|| {
            format!(
                "event=xwayland_resize_geometry_promoted xid={} resize_epoch={} geometry={:?} visual_preserved=true",
                handle.xid(),
                resize_epoch,
                filtered,
            )
        });
        true
    }

    pub(in crate::compositor) fn install_x11_visual_geometry(
        &mut self,
        root_surface_id: u32,
        geometry: WindowGeometry,
    ) {
        self.install_x11_visual_geometry_with_transition(
            root_surface_id,
            geometry,
            VisualGeometryTransition::Immediate,
        );
    }

    pub(in crate::compositor) fn install_x11_visual_geometry_with_transition(
        &mut self,
        root_surface_id: u32,
        geometry: WindowGeometry,
        transition: VisualGeometryTransition,
    ) {
        // Snapshot the content before the visual geometry moves the
        // surfaces' render placement to the target box.
        let mode_veil = match transition {
            VisualGeometryTransition::Animated { kind, .. } => {
                self.prepare_mode_transition_veil(root_surface_id, kind)
            }
            VisualGeometryTransition::Immediate => None,
        };
        let target_cleared = self
            .renderable_surfaces
            .iter_mut()
            .find(|surface| surface.surface_id == root_surface_id)
            .and_then(|surface| surface.render_target_size.take())
            .is_some();
        let changed = self.toplevel_visual_geometries.insert(
            root_surface_id,
            ToplevelVisualGeometry {
                placement: geometry.placement,
                width: geometry.width,
                height: geometry.height,
                active_resize: None,
                mode_transition: false,
                xdg_mode_transition_fence: None,
            },
        ) != Some(ToplevelVisualGeometry {
            placement: geometry.placement,
            width: geometry.width,
            height: geometry.height,
            active_resize: None,
            mode_transition: false,
            xdg_mode_transition_fence: None,
        });
        self.update_pending_xwayland_visual_content(root_surface_id);
        self.update_toplevel_visual_render_assignment(root_surface_id);
        if changed || target_cleared {
            self.advance_render_generation(RenderGenerationCause::WindowMode);
        }
        if changed {
            self.advance_pointer_hit_generation();
            match transition {
                VisualGeometryTransition::Immediate => {
                    self.cancel_presentation_geometry_for_root(root_surface_id);
                }
                VisualGeometryTransition::Animated { source, kind } => {
                    self.animate_toplevel_visual_geometry(root_surface_id, source, geometry, kind);
                    if let Some(mode_veil) = mode_veil {
                        self.begin_mode_transition_veil(mode_veil, kind);
                    }
                }
            }
        }
    }
}
