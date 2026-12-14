use std::num::NonZeroU64;

use super::*;

fn rectangles_overlap(
    (left_x, left_y, left_width, left_height): (i32, i32, u32, u32),
    (right_x, right_y, right_width, right_height): (i32, i32, u32, u32),
) -> bool {
    let left_right = i64::from(left_x) + i64::from(left_width);
    let right_right = i64::from(right_x) + i64::from(right_width);
    let left_bottom = i64::from(left_y) + i64::from(left_height);
    let right_bottom = i64::from(right_y) + i64::from(right_height);
    i64::from(left_x) < right_right
        && i64::from(right_x) < left_right
        && i64::from(left_y) < right_bottom
        && i64::from(right_y) < left_bottom
}

fn clamp_i64_to_i32(value: i64) -> i32 {
    i32::try_from(value).unwrap_or_else(|_| {
        if value.is_negative() {
            i32::MIN
        } else {
            i32::MAX
        }
    })
}

impl CompositorState {
    /// Resolve stored placement representation into a self-contained output
    /// rectangle. Cascaded placement needs the live root ordering; if the
    /// root is absent, only an unchanged representation can safely retain its
    /// previous materialized origin while its size changes.
    pub(in crate::compositor) fn materialized_x11_client_rect_for_frame(
        &self,
        window_id: WindowId,
        frame: WindowGeometry,
    ) -> Option<PresentationRect> {
        let window = self.window(window_id)?;
        if !matches!(window.backend, WindowBackend::X11(_))
            || frame.placement.parent_surface_id.is_some()
        {
            return None;
        }

        let root_surface_id = window.root_surface_id;
        let materialized = match frame.placement.root_mode {
            RootPlacementMode::Absolute => PresentationRect::new(
                f64::from(frame.placement.local_x),
                f64::from(frame.placement.local_y),
                f64::from(frame.width),
                f64::from(frame.height),
            ),
            RootPlacementMode::CascadedWindow => self
                .presentation_rect_for_geometry(root_surface_id, frame)
                .or_else(|| {
                    let previous = window.x11_geometry?;
                    (previous.frame.placement == frame.placement)
                        .then_some(window.x11_materialized_client_rect?)
                        .and_then(|rect| {
                            PresentationRect::new(
                                rect.x(),
                                rect.y(),
                                f64::from(frame.width),
                                f64::from(frame.height),
                            )
                        })
                }),
        }?;
        Some(materialized)
    }

    pub(in crate::compositor) fn set_x11_materialized_client_rect(
        &mut self,
        window_id: WindowId,
        rect: PresentationRect,
    ) -> bool {
        let Some(window) = self.window_mut(window_id) else {
            return false;
        };
        if !matches!(window.backend, WindowBackend::X11(_)) {
            return false;
        }
        window.x11_materialized_client_rect = Some(rect);
        true
    }

    pub(in crate::compositor) fn toplevel_window_id(&self, surface_id: u32) -> Option<WindowId> {
        self.toplevel_surfaces
            .get(&surface_id)
            .map(|toplevel| toplevel.window_id)
    }

    pub(in crate::compositor) fn toplevel_window_state(
        &self,
        surface_id: u32,
    ) -> Option<&WindowState> {
        let window_id = self.toplevel_window_id(surface_id)?;
        self.window(window_id).map(|window| &window.state)
    }

    pub(in crate::compositor) fn toplevel_window_state_mut(
        &mut self,
        surface_id: u32,
    ) -> Option<&mut WindowState> {
        let window_id = self.toplevel_window_id(surface_id)?;
        self.window_mut(window_id).map(|window| &mut window.state)
    }

    pub(in crate::compositor) fn toplevel_window_constraints(
        &self,
        surface_id: u32,
    ) -> WindowConstraints {
        self.toplevel_window_id(surface_id)
            .or_else(|| self.window_id_for_surface(surface_id))
            .and_then(|window_id| self.window(window_id))
            .map(|window| window.constraints)
            .unwrap_or_default()
    }

    pub(in crate::compositor) fn allocate_window_id(&mut self) -> io::Result<WindowId> {
        let value = NonZeroU64::new(self.next_window_id)
            .ok_or_else(|| io::Error::other(DesktopWindowError::WindowIdExhausted))?;
        self.next_window_id = self.next_window_id.checked_add(1).unwrap_or(0);
        Ok(WindowId::new(value))
    }

    pub(in crate::compositor) fn insert_desktop_window(
        &mut self,
        mut window: DesktopWindow,
    ) -> Result<(), DesktopWindowError> {
        if self.desktop_windows.contains_key(&window.id) {
            return Err(DesktopWindowError::DuplicateWindowId);
        }
        if let WindowBackend::X11(handle) = window.backend
            && self.window_by_x11_handle.contains_key(&handle)
        {
            return Err(DesktopWindowError::DuplicateWindowId);
        }
        if self
            .window_by_root_surface
            .contains_key(&window.root_surface_id)
        {
            return Err(DesktopWindowError::DuplicateRootSurface);
        }
        let previous_x11_geometry = window.x11_geometry;
        let previous_materialized_client_rect = window.x11_materialized_client_rect;
        let initial_frame_extents = match window.backend {
            WindowBackend::X11(_) => {
                self.x11_decoration_frame_extents_for_window(&window, window.state.mode())
            }
            WindowBackend::Xdg(_) => [0; 4],
        };
        let initial_placement = match window.backend {
            WindowBackend::Xdg(_) => Some(self.allocate_initial_frame(None, (800, 600), [0; 4])),
            WindowBackend::X11(_) => match window.x11_placement_policy {
                Some(X11PlacementPolicy::CompositorManaged) => {
                    let size = window
                        .x11_geometry
                        .map(|geometry| (geometry.frame.width.max(1), geometry.frame.height.max(1)))
                        .unwrap_or((1, 1));
                    Some(self.allocate_initial_frame(None, size, initial_frame_extents))
                }
                Some(
                    X11PlacementPolicy::ClientPositioned
                    | X11PlacementPolicy::ParentRelative
                    | X11PlacementPolicy::OverrideRedirect,
                ) => window.x11_geometry.map(|geometry| geometry.frame.placement),
                None => None,
            },
        };
        if let Some(placement) = initial_placement
            && let Some(geometry) = window.x11_geometry.as_mut()
        {
            // Initial placement selection returns an Absolute root placement,
            // so these coordinates are already in output-space.
            if window.x11_placement_policy == Some(X11PlacementPolicy::CompositorManaged) {
                geometry.client.x = placement.local_x;
                geometry.client.y = placement.local_y;
            }
            geometry.frame.placement = placement;
            if let Some(rect) = PresentationRect::new(
                f64::from(placement.local_x),
                f64::from(placement.local_y),
                f64::from(geometry.frame.width),
                f64::from(geometry.frame.height),
            ) {
                window.x11_materialized_client_rect = Some(rect);
            }
        }
        let window_id = window.id;
        let root_surface_id = window.root_surface_id;
        self.ensure_window_scene_nodes(window_id, root_surface_id);
        self.window_by_root_surface
            .insert(root_surface_id, window_id);
        if let WindowBackend::X11(handle) = window.backend {
            self.window_by_x11_handle.insert(handle, window_id);
        }
        window.refresh_workspace_membership(self.initial_window_location());
        self.window_stacking.push(window_id);
        self.desktop_windows.insert(window_id, window);
        self.clear_special_workspace_launch_pending_for_window(window_id);
        self.trace_x11_geometry_authority_change(
            window_id,
            X11GeometryAuthoritySource::InitialManage,
            previous_x11_geometry.map(|geometry| geometry.client),
            previous_x11_geometry.map(|geometry| geometry.frame),
            previous_materialized_client_rect,
        );
        self.mark_astrea_toplevel_structure_dirty();
        if let Some(placement) = initial_placement {
            self.set_surface_placement_with_cause(
                root_surface_id,
                placement,
                RenderGenerationCause::WindowMove,
            );
        }
        self.rebuild_x11_transient_relationships();
        self.reconcile_workspace_inheritance();
        self.normalize_window_stacking();
        Ok(())
    }

    fn allocate_initial_frame(
        &self,
        excluded: Option<WindowId>,
        (width, height): (u32, u32),
        extents: [u32; 4],
    ) -> SurfacePlacement {
        let width = width.max(1);
        let height = height.max(1);
        let occupied = self
            .desktop_windows
            .values()
            .filter(|window| {
                Some(window.id) != excluded
                    && !window.state.is_minimized()
                    && self.window_is_visible_in_active_scene(window.id)
            })
            .filter_map(|window| self.desktop_window_frame(window.id))
            .collect::<Vec<_>>();

        let candidate_count = self
            .desktop_windows
            .len()
            .saturating_add(occupied.len())
            .saturating_add(64);
        let usable = self.usable_output_geometry();
        let [left, right, top, bottom] = extents.map(i64::from);
        let usable_left = usable.x.ceil() as i64;
        let usable_top = usable.y.ceil() as i64;
        let usable_right = (usable.x + usable.width).floor() as i64;
        let usable_bottom = (usable.y + usable.height).floor() as i64;
        let min_x = clamp_i64_to_i32(usable_left.saturating_add(left));
        let min_y = clamp_i64_to_i32(usable_top.saturating_add(top));
        let max_x = clamp_i64_to_i32(
            usable_right
                .saturating_sub(right)
                .saturating_sub(i64::from(width))
                .max(i64::from(min_x)),
        );
        let max_y = clamp_i64_to_i32(
            usable_bottom
                .saturating_sub(bottom)
                .saturating_sub(i64::from(height))
                .max(i64::from(min_y)),
        );
        let mut visible_fallback = None;
        let mut distinct_visible_fallback = None;
        for ordinal in 0..=candidate_count {
            let (x, y) = crate::compositor::render::cascaded_root_position(ordinal);
            let x = x.clamp(min_x, max_x);
            let y = y.clamp(min_y, max_y);
            let candidate = (x, y, width, height);
            let frame_candidate = (
                x.saturating_sub(i32::try_from(left).unwrap_or(i32::MAX)),
                y.saturating_sub(i32::try_from(top).unwrap_or(i32::MAX)),
                width.saturating_add(u32::try_from(left.saturating_add(right)).unwrap_or(u32::MAX)),
                height
                    .saturating_add(u32::try_from(top.saturating_add(bottom)).unwrap_or(u32::MAX)),
            );
            visible_fallback.get_or_insert((x, y, width, height));
            if distinct_visible_fallback.is_none()
                && occupied
                    .iter()
                    .all(|(existing_x, existing_y, _, _)| *existing_x != x || *existing_y != y)
            {
                distinct_visible_fallback = Some(candidate);
            }
            if !occupied
                .iter()
                .any(|existing| rectangles_overlap(frame_candidate, *existing))
            {
                return SurfacePlacement::absolute_root_at(x, y);
            }
        }

        let (x, y, _, _) = distinct_visible_fallback
            .or(visible_fallback)
            .unwrap_or((min_x, min_y, width, height));
        SurfacePlacement::absolute_root_at(x, y)
    }

    /// A child toplevel, such as a dialog or a properties window, opens over
    /// the middle of its parent. Called at map time, when both sizes are known.
    /// A parent that is not on screen (on another workspace, minimized) can't
    /// be centred over, so the child opens in the middle of the screen instead
    /// of at the cascade origin in the corner: a mod manager's "install this?"
    /// prompt raised while the user is in the browser lands where they look.
    pub(in crate::compositor) fn center_child_toplevel_on_parent(&mut self, root_surface_id: u32) {
        let Some(window) = self
            .window_id_for_surface(root_surface_id)
            .and_then(|window_id| self.window(window_id))
        else {
            return;
        };
        // Maximized, fullscreen and tiled windows have their place already.
        if !matches!(window.backend, WindowBackend::Xdg(_))
            || window.state.mode() != ToplevelMode::Normal
            || window
                .management
                .is_some_and(|management| management.layout() == crate::wm::LayoutMembership::Tiled)
        {
            return;
        }
        let Some(parent_id) = window.relationships.parent else {
            return;
        };
        let parent_visible = self.window_is_visible_in_active_scene(parent_id);
        let [left, right, top, bottom] = self
            .x11_decoration_frame_extents_for_window(window, ToplevelMode::Normal)
            .map(i64::from);
        let location = window.management.map(|management| management.location());
        // The window geometry is not yet known while the first commit is being
        // published as a surface tree, so the committed surface stands in.
        let Some(geometry) = self
            .current_root_window_geometry(root_surface_id)
            .or_else(|| {
                self.renderable_surfaces
                    .iter()
                    .find(|surface| surface.surface_id == root_surface_id)
                    .map(|surface| {
                        WindowGeometry::new(
                            self.surface_placement(root_surface_id),
                            surface.width,
                            surface.height,
                        )
                    })
            })
        else {
            return;
        };
        let usable = location.map_or_else(
            || self.usable_output_geometry(),
            |location| self.usable_output_geometry_for_location(location),
        );
        let parent_frame = parent_visible
            .then(|| self.desktop_window_frame(parent_id))
            .flatten();
        let (parent_x, parent_y, parent_width, parent_height) = parent_frame.unwrap_or_else(|| {
            (
                usable.x.ceil() as i32,
                usable.y.ceil() as i32,
                usable.width.floor().max(1.0) as u32,
                usable.height.floor().max(1.0) as u32,
            )
        });
        // Centred, but kept on screen; a window larger than the screen keeps
        // its top left corner, where the title bar is.
        let axis = |parent: i32, parent_size: u32, size: u32, start: i64, end: i64| {
            let centred = i64::from(parent) + (i64::from(parent_size) - i64::from(size)) / 2;
            clamp_i64_to_i32(centred.min(end - i64::from(size)).max(start))
        };
        let x = axis(
            parent_x,
            parent_width,
            geometry.width,
            usable.x.ceil() as i64 + left,
            (usable.x + usable.width).floor() as i64 - right,
        );
        let y = axis(
            parent_y,
            parent_height,
            geometry.height,
            usable.y.ceil() as i64 + top,
            (usable.y + usable.height).floor() as i64 - bottom,
        );
        self.set_surface_placement_with_cause(
            root_surface_id,
            SurfacePlacement::absolute_root_at(x, y),
            RenderGenerationCause::WindowMove,
        );
    }

    pub(in crate::compositor) fn desktop_window_frame(
        &self,
        window_id: WindowId,
    ) -> Option<(i32, i32, u32, u32)> {
        let window = self.window(window_id)?;
        if window.kind == DesktopWindowKind::Managed
            && window.is_normal_x11_role()
            && matches!(window.backend, WindowBackend::X11(_))
            && let Some(rect) = window.x11_materialized_client_rect
        {
            return Some((
                rect.x().round() as i32,
                rect.y().round() as i32,
                rect.width().round().max(1.0) as u32,
                rect.height().round().max(1.0) as u32,
            ));
        }
        if let Some(geometry) = window.x11_geometry {
            return Some((
                geometry.frame.placement.local_x,
                geometry.frame.placement.local_y,
                geometry.frame.width.max(1),
                geometry.frame.height.max(1),
            ));
        }

        let ordinal = self
            .window_stacking
            .iter()
            .position(|candidate| *candidate == window_id)
            .unwrap_or(0);
        let geometry = self.current_root_window_geometry(window.root_surface_id);
        let placement = geometry
            .map(|geometry| geometry.placement)
            .unwrap_or_else(|| self.surface_placement(window.root_surface_id));
        let (width, height) = geometry
            .map(|geometry| (geometry.width, geometry.height))
            .unwrap_or((800, 600));
        let (cascade_x, cascade_y) = crate::compositor::render::cascaded_root_position(ordinal);
        let (x, y) = match placement.root_mode {
            crate::compositor::RootPlacementMode::CascadedWindow => {
                (cascade_x + placement.local_x, cascade_y + placement.local_y)
            }
            crate::compositor::RootPlacementMode::Absolute => {
                (placement.local_x, placement.local_y)
            }
        };
        Some((x, y, width.max(1), height.max(1)))
    }

    pub(in crate::compositor) fn remove_desktop_window(
        &mut self,
        id: WindowId,
    ) -> Option<DesktopWindow> {
        if self
            .pending_x11_activation
            .is_some_and(|pending| pending.window_id == id)
        {
            self.pending_x11_activation = None;
        }
        if let Some(pending) = self.pending_xwayland_restores.remove(&id) {
            self.trace_pending_xwayland_restore_cancelled(
                pending,
                super::PendingXwaylandRestoreCancellationReason::WindowDestroyed,
            );
        }
        self.lifecycle_teardown_window(id);
        let _ = self.remove_tiled_window_from_layout(id);
        let window_group_scene_node_id = self.scene_node_id_for_window_group(id);
        if let Some(root_surface_id) = self.window(id).map(|window| window.root_surface_id) {
            self.cancel_window_open_presentation_ownership(root_surface_id);
        }
        if let Some(WindowBackend::X11(handle)) =
            self.desktop_windows.get(&id).map(|window| window.backend)
        {
            self.retire_xwayland_drag_target(handle);
        }
        let window = self.desktop_windows.remove(&id)?;
        self.wlr_minimize_hints.remove(&id);
        if let Some(scene_node_id) = window_group_scene_node_id {
            self.presentation_animator.cancel_all(scene_node_id);
        }
        self.remove_window_scene_nodes(id);
        for child in self.desktop_windows.values_mut() {
            if child.relationships.parent == Some(id) {
                child.relationships.parent = None;
            }
            if child.relationships.transient_for == Some(id) {
                child.relationships.transient_for = None;
            }
        }
        if self.window_by_root_surface.get(&window.root_surface_id) == Some(&id) {
            self.window_by_root_surface.remove(&window.root_surface_id);
        }
        self.clear_fullscreen_presentation_owner(window.root_surface_id);
        if let WindowBackend::X11(handle) = window.backend {
            self.window_by_x11_handle.remove(&handle);
        }
        self.window_stacking.retain(|window_id| *window_id != id);
        self.mark_astrea_toplevel_removed(id);
        self.rebuild_x11_transient_relationships();
        self.reconcile_workspace_inheritance();
        self.leave_fullscreen_workspace(id);
        Some(window)
    }

    pub(in crate::compositor) fn detach_x11_surface(&mut self, surface_id: u32) -> bool {
        let Some(window_id) = self.window_by_root_surface.get(&surface_id).copied() else {
            return false;
        };
        let should_detach = self.window(window_id).is_some_and(|window| {
            matches!(window.backend, WindowBackend::X11(_))
                && window.x11_surface_id == Some(surface_id)
        });
        if !should_detach {
            return false;
        }
        self.cancel_window_open_presentation_ownership(surface_id);
        self.detach_surface_from_window_scene(surface_id);
        self.window_by_root_surface.remove(&surface_id);
        self.clear_fullscreen_presentation_owner(surface_id);
        if let Some(window) = self.window_mut(window_id) {
            window.x11_surface_id = None;
        }
        self.mark_astrea_toplevel_structure_dirty();
        true
    }

    pub(in crate::compositor) fn attach_x11_surface(
        &mut self,
        handle: X11WindowHandle,
        surface_id: u32,
    ) -> Result<Option<u32>, X11SurfaceAttachmentError> {
        let window_id = self
            .window_by_x11_handle
            .get(&handle)
            .copied()
            .ok_or(X11SurfaceAttachmentError::UnknownWindow)?;
        if let Some(owner) = self.window_by_root_surface.get(&surface_id)
            && *owner != window_id
        {
            return Err(X11SurfaceAttachmentError::DuplicateSurface);
        }
        self.xwayland.retired_surface_ids.remove(&surface_id);
        let old_surface_id = self
            .window(window_id)
            .and_then(|window| window.x11_surface_id);
        let replacement_placement = self
            .window(window_id)
            .and_then(|window| window.x11_geometry)
            .map(|geometry| geometry.frame.placement);
        if old_surface_id == Some(surface_id) {
            return Ok(None);
        }
        if let Some(old_surface_id) = old_surface_id
            && self.window_by_root_surface.get(&old_surface_id) == Some(&window_id)
        {
            self.detach_surface_from_window_scene(old_surface_id);
            self.window_by_root_surface.remove(&old_surface_id);
        }
        if old_surface_id.is_some()
            && let Some(window) = self.window_mut(window_id)
        {
            window.state.clear_minimized_lifecycle_target();
        }
        self.window_by_root_surface.insert(surface_id, window_id);
        let window = self
            .window_mut(window_id)
            .ok_or(X11SurfaceAttachmentError::UnknownWindow)?;
        window.root_surface_id = surface_id;
        window.x11_surface_id = Some(surface_id);
        let fullscreen =
            window.state.mode() == ToplevelMode::Fullscreen && !window.state.is_minimized();
        self.attach_surface_to_window_scene(surface_id, window_id);
        if fullscreen {
            if let Some(old_surface_id) = old_surface_id {
                self.clear_fullscreen_presentation_owner(old_surface_id);
            }
            self.set_fullscreen_presentation_owner(surface_id);
            self.restack_for_window_raise_change();
        }
        self.mark_astrea_toplevel_structure_dirty();
        if let Some(placement) = replacement_placement {
            let active_visual_placement = self
                .toplevel_visual_geometries
                .get(&surface_id)
                .filter(|visual| visual.active_resize.is_some())
                .map(|visual| visual.placement);
            self.set_surface_placement_with_cause(
                surface_id,
                placement,
                RenderGenerationCause::WindowMove,
            );
            if let Some(visual_placement) = active_visual_placement {
                if let Some(visual) = self.toplevel_visual_geometries.get_mut(&surface_id) {
                    visual.placement = visual_placement;
                }
                self.update_toplevel_visual_render_assignment(surface_id);
            }
        }
        Ok(old_surface_id)
    }

    pub(in crate::compositor) fn can_attach_x11_surface(
        &self,
        handle: X11WindowHandle,
        surface_id: u32,
    ) -> bool {
        let Some(window_id) = self.window_by_x11_handle.get(&handle).copied() else {
            return false;
        };
        if self
            .window_by_root_surface
            .get(&surface_id)
            .is_some_and(|owner| *owner != window_id)
        {
            return false;
        }
        self.surface_role(surface_id) == SurfaceRole::Xwayland
            && self
                .xwayland
                .surface_states
                .get(&surface_id)
                .is_some_and(|state| {
                    state.generation == handle.generation()
                        && state.committed_serial.is_some()
                        && state.association_object_alive
                })
            && self.surface_resource_by_id(surface_id).is_some()
    }

    pub(in crate::compositor) fn insert_x11_window(
        &mut self,
        snapshot: crate::xwayland::xwm::X11WindowSnapshot,
    ) -> Result<WindowId, X11WindowAdmissionError> {
        let generation = snapshot.handle.generation();
        if self
            .xwayland
            .client_identity
            .as_ref()
            .is_none_or(|identity| identity.generation != generation)
        {
            return Err(X11WindowAdmissionError::StaleGeneration);
        }
        if !matches!(
            self.surface_role(snapshot.surface_id),
            SurfaceRole::Xwayland
        ) {
            return Err(X11WindowAdmissionError::SurfaceNotXwayland);
        }
        if self
            .xwayland
            .surface_states
            .get(&snapshot.surface_id)
            .is_none_or(|state| state.generation != generation || state.committed_serial.is_none())
        {
            return Err(X11WindowAdmissionError::SurfaceNotAssociated);
        }
        if self.window_by_x11_handle.contains_key(&snapshot.handle) {
            return Err(X11WindowAdmissionError::DuplicateX11Window);
        }
        if self
            .window_by_root_surface
            .contains_key(&snapshot.surface_id)
        {
            return Err(X11WindowAdmissionError::DuplicateRootSurface);
        }
        let window_id = self
            .allocate_window_id()
            .map_err(|_| X11WindowAdmissionError::WindowIdExhausted)?;
        let handle = snapshot.handle;
        let requested_geometry = snapshot.geometry;
        let requested_state = snapshot.state;
        let mut initial_window = DesktopWindow::new_x11(window_id, snapshot);
        let usable_area = self.usable_output_geometry();
        let frame_extents =
            self.x11_decoration_frame_extents_for_window(&initial_window, ToplevelMode::Normal);
        let normalized_geometry = crate::xwayland::xwm::icccm::apply_configure_request(
            requested_geometry,
            requested_geometry,
            crate::xwayland::xwm::X11ConfigureFlags::all(),
            initial_window.constraints,
        );
        let policy = crate::compositor::x11_geometry_policy::ManagedX11GeometryPolicy {
            role: initial_window.x11_role,
            placement: initial_window.x11_placement_policy,
            mode: ToplevelMode::Normal,
            tiled: false,
            usable_area,
            frame_extents,
        };
        let policy_result =
            crate::compositor::x11_geometry_policy::apply_managed_x11_geometry_policy(
                normalized_geometry,
                normalized_geometry,
                crate::xwayland::xwm::X11ConfigureFlags::all(),
                &policy,
            );
        let mut accepted_geometry = policy_result.accepted;
        let compositor_managed = initial_window.kind == DesktopWindowKind::Managed
            && initial_window.is_normal_x11_role()
            && initial_window.x11_placement_policy == Some(X11PlacementPolicy::CompositorManaged);
        let placement = if compositor_managed {
            let placement = self.allocate_initial_frame(
                None,
                (accepted_geometry.width, accepted_geometry.height),
                frame_extents,
            );
            accepted_geometry.x = placement.local_x;
            accepted_geometry.y = placement.local_y;
            placement
        } else {
            SurfacePlacement::absolute_root_at(accepted_geometry.x, accepted_geometry.y)
        };
        if let Some(geometry) = initial_window.x11_geometry.as_mut() {
            geometry.client = accepted_geometry;
            geometry.frame = WindowGeometry::new(
                placement,
                accepted_geometry.width.max(1),
                accepted_geometry.height.max(1),
            );
        }
        initial_window.x11_materialized_client_rect =
            crate::presentation_animation::PresentationRect::new(
                f64::from(accepted_geometry.x),
                f64::from(accepted_geometry.y),
                f64::from(accepted_geometry.width.max(1)),
                f64::from(accepted_geometry.height.max(1)),
            );
        self.insert_desktop_window(initial_window)
            .map_err(|_| X11WindowAdmissionError::DuplicateRootSurface)?;
        let mut constraint_reasons = Vec::new();
        if normalized_geometry != requested_geometry {
            constraint_reasons.push("icccm");
        }
        constraint_reasons.extend(policy_result.reasons);
        if compositor_managed {
            constraint_reasons.push("compositor_initial_placement");
        }
        let constraint_reason = if constraint_reasons.is_empty() {
            "none".to_owned()
        } else {
            constraint_reasons.join("+")
        };
        if super::windows::lifecycle_diagnostics_enabled() {
            let role = self
                .window(window_id)
                .and_then(|window| window.x11_role)
                .map_or_else(|| "unknown".to_owned(), |role| format!("{role:?}"));
            let placement_policy = self
                .window(window_id)
                .and_then(|window| window.x11_placement_policy)
                .map_or_else(|| "unknown".to_owned(), |policy| format!("{policy:?}"));
            let visible_mode = if requested_state.fullscreen {
                ToplevelMode::Fullscreen
            } else if requested_state.maximized {
                ToplevelMode::Maximized
            } else {
                ToplevelMode::Normal
            };
            let [left, right, top, bottom] = frame_extents;
            eprintln!(
                "typhon.x11_geometry event=initial_acceptance window_id={} xid={} role={} placement_policy={} requested_x={} requested_y={} requested_width={} requested_height={} icccm_x={} icccm_y={} icccm_width={} icccm_height={} accepted_x={} accepted_y={} accepted_width={} accepted_height={} usable_x={:.1} usable_y={:.1} usable_width={:.1} usable_height={:.1} frame_extents_left={} frame_extents_right={} frame_extents_top={} frame_extents_bottom={} accepted_mode=Normal visible_mode={visible_mode:?} constraint_reason={constraint_reason}",
                window_id.get(),
                handle.xid(),
                role,
                placement_policy,
                requested_geometry.x,
                requested_geometry.y,
                requested_geometry.width,
                requested_geometry.height,
                normalized_geometry.x,
                normalized_geometry.y,
                normalized_geometry.width,
                normalized_geometry.height,
                accepted_geometry.x,
                accepted_geometry.y,
                accepted_geometry.width,
                accepted_geometry.height,
                usable_area.x,
                usable_area.y,
                usable_area.width,
                usable_area.height,
                left,
                right,
                top,
                bottom,
            );
        }
        self.rebuild_x11_transient_relationships();
        self.apply_initial_x11_state(handle, requested_state, accepted_geometry);
        Ok(window_id)
    }

    pub(in crate::compositor) fn apply_initial_x11_state(
        &mut self,
        handle: X11WindowHandle,
        state: crate::xwayland::xwm::X11PublishedState,
        geometry: crate::xwayland::xwm::X11Geometry,
    ) -> bool {
        let Some(window_id) = self.window_id_for_x11_handle(handle) else {
            return false;
        };
        let root_surface_id = self.window(window_id).map(|window| window.root_surface_id);
        let Some(root_surface_id) = root_surface_id else {
            return false;
        };
        let placement_policy = self
            .window(window_id)
            .and_then(|window| window.x11_placement_policy);
        let current_placement = self.surface_placement(root_surface_id);
        let floating_placement = match placement_policy {
            Some(X11PlacementPolicy::CompositorManaged) => current_placement,
            Some(
                X11PlacementPolicy::ClientPositioned
                | X11PlacementPolicy::ParentRelative
                | X11PlacementPolicy::OverrideRedirect,
            )
            | None => SurfacePlacement::absolute_root_at(geometry.x, geometry.y),
        };
        let restore_geometry = WindowGeometry::new(
            floating_placement,
            geometry.width.max(1),
            geometry.height.max(1),
        );
        let mode = if state.fullscreen {
            ToplevelMode::Fullscreen
        } else if state.maximized {
            ToplevelMode::Maximized
        } else {
            ToplevelMode::Normal
        };
        if mode == ToplevelMode::Normal {
            if let Some(window) = self.window_mut(window_id) {
                window.state.set_mode(mode);
            }
            let current_frame = self
                .window(window_id)
                .and_then(|window| window.x11_geometry)
                .map(|geometry| geometry.frame);
            if current_frame != Some(restore_geometry) {
                let _ = self.set_x11_frame_geometry_from_source(
                    window_id,
                    restore_geometry,
                    X11GeometryAuthoritySource::InitialManage,
                );
            }
            self.set_surface_placement_with_cause(
                root_surface_id,
                floating_placement,
                RenderGenerationCause::WindowMode,
            );
            self.install_x11_visual_geometry(root_surface_id, restore_geometry);
            if state.hidden
                && !self.minimize_desktop_window(window_id)
                && let Some(window) = self.window_mut(window_id)
            {
                window.state.mark_minimized_without_surfaces();
            }
            self.clear_fullscreen_presentation_owner(root_surface_id);
            self.queue_backend_state(window_id);
        } else {
            self.transition_x11_window_mode_from_source(
                window_id,
                mode,
                state.hidden,
                WindowModeRequestSource::X11Ewmh,
            );
        }
        true
    }

    pub(in crate::compositor) fn window_id_for_x11_handle(
        &self,
        handle: X11WindowHandle,
    ) -> Option<WindowId> {
        self.window_by_x11_handle.get(&handle).copied()
    }

    pub(in crate::compositor) fn apply_x11_metadata_delta(
        &mut self,
        handle: X11WindowHandle,
        delta: crate::xwayland::xwm::X11MetadataDelta,
    ) -> bool {
        let Some(window_id) = self.window_id_for_x11_handle(handle) else {
            return false;
        };
        let transient_handle = match &delta {
            crate::xwayland::xwm::X11MetadataDelta::TransientFor(parent) => *parent,
            _ => None,
        };
        let accepted_transient_handle = transient_handle
            .filter(|parent| !self.x11_transient_would_cycle(window_id, Some(*parent)));
        let transient_parent_id =
            accepted_transient_handle.and_then(|parent| self.window_id_for_x11_handle(parent));
        let constraints_changed = matches!(
            delta,
            crate::xwayland::xwm::X11MetadataDelta::Constraints(_)
        );
        let structure_dirty = matches!(
            delta,
            crate::xwayland::xwm::X11MetadataDelta::TransientFor(_)
                | crate::xwayland::xwm::X11MetadataDelta::WindowTypes(_)
                | crate::xwayland::xwm::X11MetadataDelta::Kind(_)
        );
        let old_policy = self
            .window(window_id)
            .and_then(|window| window.x11_placement_policy);
        let old_scene_visibility = self
            .window(window_id)
            .is_some_and(|window| self.surface_is_visible_in_active_scene(window.root_surface_id));
        let app_id_changed = matches!(&delta, crate::xwayland::xwm::X11MetadataDelta::AppId(app_id)
            if self.window(window_id).is_some_and(|window| &window.metadata.app_id != app_id));
        if app_id_changed {
            if let Some(root) = self.window(window_id).map(|window| window.root_surface_id) {
                self.invalidate_vrr_root(root);
            }
        }
        let Some(window) = self.window_mut(window_id) else {
            return false;
        };
        match delta {
            crate::xwayland::xwm::X11MetadataDelta::Title(title) => {
                window.metadata.title = title;
            }
            crate::xwayland::xwm::X11MetadataDelta::AppId(app_id) => {
                window.metadata.app_id = app_id;
            }
            crate::xwayland::xwm::X11MetadataDelta::Pid(pid) => {
                window.metadata.pid = pid;
            }
            crate::xwayland::xwm::X11MetadataDelta::Constraints(constraints) => {
                window.constraints = constraints;
            }
            crate::xwayland::xwm::X11MetadataDelta::TransientFor(_) => {
                window.relationships.transient_for = transient_parent_id;
                window.x11_transient_for = accepted_transient_handle;
                window.x11_role = Some(crate::compositor::desktop_window::classify_x11_role(
                    window.kind,
                    &window.x11_window_types,
                    accepted_transient_handle.is_some(),
                    window.kind == DesktopWindowKind::OverrideRedirect,
                ));
                window.x11_placement_policy = window
                    .x11_role
                    .map(crate::compositor::desktop_window::x11_placement_policy);
                window.stack_layer = window
                    .x11_role
                    .map(crate::compositor::desktop_window::x11_stack_layer)
                    .unwrap_or(DesktopStackLayer::Normal);
            }
            crate::xwayland::xwm::X11MetadataDelta::WindowTypes(window_types) => {
                window.x11_window_types = window_types;
                window.x11_role = Some(crate::compositor::desktop_window::classify_x11_role(
                    window.kind,
                    &window.x11_window_types,
                    window.x11_transient_for.is_some(),
                    window.kind == DesktopWindowKind::OverrideRedirect,
                ));
                window.x11_placement_policy = window
                    .x11_role
                    .map(crate::compositor::desktop_window::x11_placement_policy);
                window.stack_layer = window
                    .x11_role
                    .map(crate::compositor::desktop_window::x11_stack_layer)
                    .unwrap_or(DesktopStackLayer::Normal);
            }
            crate::xwayland::xwm::X11MetadataDelta::DecorationHints(decoration_hints) => {
                window.x11_decoration_hints = decoration_hints;
            }
            crate::xwayland::xwm::X11MetadataDelta::Kind(kind) => {
                window.kind = kind;
                window.x11_role = Some(crate::compositor::desktop_window::classify_x11_role(
                    window.kind,
                    &window.x11_window_types,
                    window.x11_transient_for.is_some(),
                    window.kind == DesktopWindowKind::OverrideRedirect,
                ));
                window.x11_placement_policy = window
                    .x11_role
                    .map(crate::compositor::desktop_window::x11_placement_policy);
                window.stack_layer = window
                    .x11_role
                    .map(crate::compositor::desktop_window::x11_stack_layer)
                    .unwrap_or(DesktopStackLayer::Normal);
            }
            crate::xwayland::xwm::X11MetadataDelta::AcceptsInput(accepts_input) => {
                window.x11_accepts_input = accepts_input;
            }
            crate::xwayland::xwm::X11MetadataDelta::Protocols { .. } => {}
        }
        if structure_dirty {
            let initial_location = self.initial_window_location();
            if let Some(window) = self.window_mut(window_id) {
                window.refresh_workspace_membership(initial_location);
            }
            self.clear_special_workspace_launch_pending_for_window(window_id);
            self.rebuild_x11_transient_relationships();
            self.reconcile_workspace_inheritance();
        }
        let new_scene_visibility = self
            .window(window_id)
            .is_some_and(|window| self.surface_is_visible_in_active_scene(window.root_surface_id));
        if old_scene_visibility != new_scene_visibility {
            self.rebuild_active_scene_view();
            self.reconcile_idle_inhibition();
            self.refresh_pointer_focus_at_last_position();
            self.mark_astrea_toplevel_structure_dirty();
            self.advance_render_generation(RenderGenerationCause::WindowMode);
        }
        self.mark_astrea_toplevel_dirty(window_id);
        if structure_dirty {
            self.mark_astrea_toplevel_structure_dirty();
        }
        let new_policy = self
            .window(window_id)
            .and_then(|window| window.x11_placement_policy);
        if old_policy != new_policy {
            self.migrate_x11_placement_policy(window_id, old_policy, new_policy);
        }
        if constraints_changed {
            let _ = self.reconcile_tiled_constraints(window_id);
        }
        if app_id_changed {
            self.advance_render_generation(RenderGenerationCause::WindowDecoration);
        }
        true
    }

    fn migrate_x11_placement_policy(
        &mut self,
        window_id: WindowId,
        old_policy: Option<X11PlacementPolicy>,
        new_policy: Option<X11PlacementPolicy>,
    ) {
        let Some((surface_id, client, current_frame, old_materialized)) =
            self.window(window_id).map(|window| {
                (
                    window.root_surface_id,
                    window.x11_geometry.map(|geometry| geometry.client),
                    window.x11_geometry.map(|geometry| geometry.frame),
                    window.x11_materialized_client_rect,
                )
            })
        else {
            return;
        };
        let old_geometry = self
            .window(window_id)
            .and_then(|window| window.x11_geometry);
        let Some(client) = client else {
            return;
        };
        let frame_extents = self
            .window(window_id)
            .and_then(|window| match window.backend {
                WindowBackend::X11(handle) => Some(self.x11_decoration_frame_extents(handle)),
                WindowBackend::Xdg(_) => None,
            })
            .unwrap_or([0; 4]);
        let placement = match new_policy {
            Some(X11PlacementPolicy::CompositorManaged) => {
                if old_policy == Some(X11PlacementPolicy::CompositorManaged) {
                    current_frame
                        .map(|geometry| geometry.placement)
                        .unwrap_or_else(|| {
                            self.allocate_initial_frame(
                                Some(window_id),
                                (client.width.max(1), client.height.max(1)),
                                frame_extents,
                            )
                        })
                } else {
                    self.allocate_initial_frame(
                        Some(window_id),
                        (client.width.max(1), client.height.max(1)),
                        frame_extents,
                    )
                }
            }
            Some(
                X11PlacementPolicy::ClientPositioned
                | X11PlacementPolicy::ParentRelative
                | X11PlacementPolicy::OverrideRedirect,
            )
            | None => SurfacePlacement::absolute_root_at(client.x, client.y),
        };
        let frame = WindowGeometry::new(placement, client.width.max(1), client.height.max(1));
        let materialized_client_rect =
            self.materialized_x11_client_rect_for_frame(window_id, frame);
        if let Some(window) = self.window_mut(window_id)
            && let Some(geometry) = window.x11_geometry.as_mut()
        {
            if new_policy == Some(X11PlacementPolicy::CompositorManaged)
                && let Some(rect) = materialized_client_rect
            {
                geometry.client.x = rect.x().round() as i32;
                geometry.client.y = rect.y().round() as i32;
            }
            geometry.frame = frame;
        }
        if let Some(rect) = materialized_client_rect {
            self.set_x11_materialized_client_rect(window_id, rect);
        }
        self.trace_x11_geometry_authority_change(
            window_id,
            X11GeometryAuthoritySource::PlacementMigration,
            old_geometry.map(|geometry| geometry.client),
            old_geometry.map(|geometry| geometry.frame),
            old_materialized,
        );
        self.set_surface_placement_with_cause(
            surface_id,
            placement,
            RenderGenerationCause::WindowMove,
        );
    }

    fn x11_transient_would_cycle(
        &self,
        child_id: WindowId,
        parent_handle: Option<crate::xwayland::X11WindowHandle>,
    ) -> bool {
        let Some(mut current) =
            parent_handle.and_then(|handle| self.window_id_for_x11_handle(handle))
        else {
            return false;
        };
        let mut seen = std::collections::HashSet::new();
        while seen.insert(current) {
            if current == child_id {
                return true;
            }
            let Some(parent) = self
                .window(current)
                .and_then(|window| window.relationships.transient_for)
            else {
                return false;
            };
            current = parent;
        }
        true
    }

    fn rebuild_x11_transient_relationships(&mut self) {
        let mut handles_by_id = std::collections::HashMap::new();
        for window in self.desktop_windows.values() {
            let WindowBackend::X11(handle) = window.backend else {
                continue;
            };
            handles_by_id.insert(handle, window.id);
        }
        let requested = self
            .desktop_windows
            .values()
            .filter_map(|window| {
                window.participates_in_x11_transient_family().then_some((
                    window.id,
                    window
                        .x11_transient_for
                        .and_then(|parent| handles_by_id.get(&parent).copied())
                        .filter(|parent_id| {
                            self.window(*parent_id)
                                .is_some_and(DesktopWindow::participates_in_x11_transient_family)
                        }),
                ))
            })
            .collect::<std::collections::HashMap<_, _>>();
        for window in self.desktop_windows.values_mut().filter(|window| {
            matches!(window.backend, WindowBackend::X11(_))
                && !window.participates_in_x11_transient_family()
        }) {
            window.relationships.transient_for = None;
        }

        // Resolve parent handles against the complete admission set, then
        // reject any edge that would leave a cycle in the relationship graph.
        let mut accepted = requested
            .iter()
            .map(|(id, parent)| (*id, *parent))
            .collect::<std::collections::HashMap<_, _>>();
        let mut rejected = std::collections::HashSet::new();
        for id in requested.keys().copied().collect::<Vec<_>>() {
            if relationship_cycle(id, &accepted) {
                accepted.insert(id, None);
                rejected.insert(id);
            }
        }
        for (id, parent) in accepted {
            if let Some(window) = self.window_mut(id) {
                window.relationships.transient_for = parent;
                if rejected.contains(&id)
                    && window
                        .x11_transient_for
                        .and_then(|handle| handles_by_id.get(&handle).copied())
                        .is_some()
                {
                    window.x11_transient_for = None;
                }
            }
        }

        let roots = self
            .desktop_windows
            .values()
            .filter_map(|window| {
                window
                    .participates_in_x11_transient_family()
                    .then_some(window.id)
                    .filter(|id| {
                        self.window(*id)
                            .and_then(|candidate| candidate.relationships.transient_for)
                            .is_none()
                    })
            })
            .collect::<Vec<_>>();
        for root in roots {
            self.reorder_x11_family(root);
        }
        self.normalize_window_stacking();
    }

    pub(in crate::compositor) fn normalize_window_stacking(&mut self) -> bool {
        let layers = self
            .desktop_windows
            .values()
            .map(|window| (window.id, window.stack_layer))
            .collect::<std::collections::HashMap<_, _>>();
        self.window_stacking.sort_by_key(|window_id| {
            layers
                .get(window_id)
                .copied()
                .unwrap_or(DesktopStackLayer::Normal)
        });
        self.reorder_renderable_surfaces_by_window_stack()
    }

    pub(in crate::compositor) fn filter_x11_geometry(
        &self,
        handle: X11WindowHandle,
        requested: crate::xwayland::xwm::X11Geometry,
    ) -> Option<crate::xwayland::xwm::X11Geometry> {
        let window_id = self.window_id_for_x11_handle(handle)?;
        let window = self.window(window_id)?;
        let width = requested
            .width
            .max(1)
            .max(window.constraints.min_width.unwrap_or(1))
            .min(window.constraints.max_width.unwrap_or(u32::MAX));
        let height = requested
            .height
            .max(1)
            .max(window.constraints.min_height.unwrap_or(1))
            .min(window.constraints.max_height.unwrap_or(u32::MAX));
        Some(crate::xwayland::xwm::X11Geometry {
            width,
            height,
            ..requested
        })
    }

    #[cfg(test)]
    pub(in crate::compositor) fn x11_client_render_target_size(
        &self,
        surface_id: u32,
        committed_size: BufferSize,
    ) -> Option<BufferSize> {
        let window_id = self.window_id_for_surface(surface_id)?;
        let window = self.window(window_id)?;
        if window.root_surface_id != surface_id
            || window.kind != DesktopWindowKind::Managed
            || !window.is_normal_x11_role()
            || window.x11_placement_policy != Some(X11PlacementPolicy::CompositorManaged)
            || self
                .active_toplevel_resizes
                .contains_key(&window.root_surface_id)
        {
            return None;
        }
        let geometry = window.x11_geometry?.frame;
        let target_size = BufferSize::new(geometry.width, geometry.height)?;
        (target_size != committed_size).then_some(target_size)
    }

    #[cfg(test)]
    pub(in crate::compositor) fn set_x11_geometry(
        &mut self,
        handle: X11WindowHandle,
        geometry: crate::xwayland::xwm::X11Geometry,
    ) -> bool {
        self.set_x11_geometry_from_source(
            handle,
            geometry,
            X11GeometryAuthoritySource::CompositorPolicy,
        )
    }

    pub(in crate::compositor) fn set_x11_geometry_from_source(
        &mut self,
        handle: X11WindowHandle,
        geometry: crate::xwayland::xwm::X11Geometry,
        source: X11GeometryAuthoritySource,
    ) -> bool {
        let Some(window_id) = self.window_id_for_x11_handle(handle) else {
            return false;
        };
        let Some(filtered) = self.filter_x11_geometry(handle, geometry) else {
            return false;
        };
        let Some((root_surface_id, placement_policy, normal_managed, resize_active)) =
            self.window(window_id).map(|window| {
                (
                    window.root_surface_id,
                    window.x11_placement_policy,
                    window.kind == DesktopWindowKind::Managed
                        && window.is_normal_x11_role()
                        && window.x11_placement_policy
                            == Some(X11PlacementPolicy::CompositorManaged),
                    self.active_toplevel_resizes
                        .contains_key(&window.root_surface_id),
                )
            })
        else {
            return false;
        };
        let old_geometry = self
            .window(window_id)
            .and_then(|window| window.x11_geometry);
        let old_materialized = self
            .window(window_id)
            .and_then(|window| window.x11_materialized_client_rect);
        let placement = match placement_policy {
            Some(X11PlacementPolicy::CompositorManaged) => {
                SurfacePlacement::absolute_root_at(filtered.x, filtered.y)
            }
            Some(
                X11PlacementPolicy::ClientPositioned
                | X11PlacementPolicy::ParentRelative
                | X11PlacementPolicy::OverrideRedirect,
            )
            | None => SurfacePlacement::absolute_root_at(filtered.x, filtered.y),
        };
        let frame = WindowGeometry::new(placement, filtered.width.max(1), filtered.height.max(1));
        let materialized_client_rect =
            self.materialized_x11_client_rect_for_frame(window_id, frame);
        let previous_visual = self
            .current_visual_root_window_geometry(root_surface_id)
            .or_else(|| self.current_root_window_geometry(root_surface_id));
        if let Some(window) = self.window_mut(window_id)
            && let Some(x11_geometry) = window.x11_geometry.as_mut()
        {
            x11_geometry.client = if placement_policy == Some(X11PlacementPolicy::CompositorManaged)
            {
                materialized_client_rect.map_or(x11_geometry.client, |rect| {
                    crate::xwayland::xwm::X11Geometry {
                        x: rect.x().round() as i32,
                        y: rect.y().round() as i32,
                        ..filtered
                    }
                })
            } else {
                filtered
            };
            x11_geometry.frame = frame;
        }

        if let Some(rect) = materialized_client_rect {
            self.set_x11_materialized_client_rect(window_id, rect);
        }
        if source != X11GeometryAuthoritySource::ClientConfigureRequest {
            self.trace_x11_geometry_authority_change(
                window_id,
                source,
                old_geometry.map(|geometry| geometry.client),
                old_geometry.map(|geometry| geometry.frame),
                old_materialized,
            );
        }
        let visual_changed = normal_managed && !resize_active && previous_visual != Some(frame);
        // A client that moves or resizes itself has already drawn for the new
        // geometry; like KWin and macOS, show it at once instead of animating.
        let client_requested = source == X11GeometryAuthoritySource::ClientConfigureRequest;
        let animation_kind = if visual_changed && !client_requested {
            previous_visual.map(|previous| {
                if previous.width != frame.width || previous.height != frame.height {
                    PresentationAnimationKind::ProgrammaticResize
                } else {
                    PresentationAnimationKind::ProgrammaticMove
                }
            })
        } else {
            None
        };
        let placement_changed = self.set_surface_placement_with_cause(
            root_surface_id,
            placement,
            if visual_changed {
                RenderGenerationCause::WindowResize
            } else {
                RenderGenerationCause::WindowMove
            },
        );
        if visual_changed {
            let transition = animation_kind.map_or(VisualGeometryTransition::Immediate, |kind| {
                VisualGeometryTransition::Animated {
                    source: previous_visual.expect("visual change has a source geometry"),
                    kind,
                }
            });
            self.install_x11_visual_geometry_with_transition(root_surface_id, frame, transition);
        } else if placement_changed {
            self.update_toplevel_visual_render_assignment(root_surface_id);
        }
        let _ = self.complete_pending_xwayland_restore_for_surface(root_surface_id);
        true
    }

    pub(in crate::compositor) fn trace_x11_geometry_authority_change(
        &self,
        window_id: WindowId,
        source: X11GeometryAuthoritySource,
        old_client: Option<crate::xwayland::xwm::X11Geometry>,
        old_frame: Option<WindowGeometry>,
        old_materialized: Option<PresentationRect>,
    ) {
        if !matches!(
            std::env::var("ASTREA_LIFECYCLE_DIAGNOSTICS").as_deref(),
            Ok("1" | "true" | "on")
        ) {
            return;
        }
        let Some(window) = self.window(window_id) else {
            return;
        };
        let WindowBackend::X11(handle) = window.backend else {
            return;
        };
        let Some(geometry) = window.x11_geometry else {
            return;
        };
        let new_materialized = window.x11_materialized_client_rect;
        if old_client == Some(geometry.client)
            && old_frame == Some(geometry.frame)
            && old_materialized == new_materialized
        {
            return;
        }
        let rect_fields = |prefix: &str, rect: Option<PresentationRect>| match rect {
            Some(rect) => format!(
                "{prefix}_x={:.1} {prefix}_y={:.1} {prefix}_width={:.1} {prefix}_height={:.1}",
                rect.x(),
                rect.y(),
                rect.width(),
                rect.height(),
            ),
            None => {
                format!("{prefix}_x=none {prefix}_y=none {prefix}_width=none {prefix}_height=none")
            }
        };
        let client_fields =
            |prefix: &str, value: Option<crate::xwayland::xwm::X11Geometry>| match value {
                Some(value) => format!(
                    "{prefix}_x={} {prefix}_y={} {prefix}_width={} {prefix}_height={}",
                    value.x, value.y, value.width, value.height,
                ),
                None => format!(
                    "{prefix}_x=none {prefix}_y=none {prefix}_width=none {prefix}_height=none"
                ),
            };
        let usable = self.usable_output_geometry();
        let [left, right, top, bottom] = self.x11_decoration_frame_extents(handle);
        let layout = window
            .management
            .map(|management| format!("{:?}", management.layout()))
            .unwrap_or_else(|| "none".to_string());
        eprintln!(
            "typhon.x11_geometry event=authority_change window_id={} xid={} source={} window_minimized={} pending_restore={} active_resize={} layout_membership={} mode={:?} {} {} old_frame={:?} new_frame={:?} {} {} usable_x={:.1} usable_y={:.1} usable_width={:.1} usable_height={:.1} frame_extents_left={} frame_extents_right={} frame_extents_top={} frame_extents_bottom={} requested_x=none requested_y=none requested_width=none requested_height=none request_fields=none",
            window_id.get(),
            handle.xid(),
            source.as_str(),
            window.state.is_minimized(),
            self.pending_xwayland_restores.contains_key(&window_id),
            self.active_toplevel_resizes
                .contains_key(&window.root_surface_id),
            layout,
            format_args!("{:?}", window.state.mode()),
            client_fields("old_client", old_client),
            client_fields("new_client", Some(geometry.client)),
            old_frame,
            geometry.frame,
            rect_fields("old_materialized", old_materialized),
            rect_fields("new_materialized", new_materialized),
            usable.x,
            usable.y,
            usable.width,
            usable.height,
            left,
            right,
            top,
            bottom,
        );
    }

    pub(in crate::compositor) fn reconcile_x11_configure_notify(
        &mut self,
        handle: X11WindowHandle,
        geometry: crate::xwayland::xwm::X11Geometry,
    ) -> bool {
        let Some(window_id) = self.window_id_for_x11_handle(handle) else {
            return false;
        };
        let old_geometry = self
            .window(window_id)
            .and_then(|window| window.x11_geometry);
        let old_materialized = self
            .window(window_id)
            .and_then(|window| window.x11_materialized_client_rect);
        let Some((root_surface_id, placement_policy, persisted_placement)) =
            self.window(window_id).map(|window| {
                (
                    window.root_surface_id,
                    window.x11_placement_policy,
                    window.x11_geometry.map(|geometry| geometry.frame.placement),
                )
            })
        else {
            return false;
        };
        let frame_extents = self
            .window(window_id)
            .and_then(|window| match window.backend {
                WindowBackend::X11(handle) => Some(self.x11_decoration_frame_extents(handle)),
                WindowBackend::Xdg(_) => None,
            })
            .unwrap_or([0; 4]);
        let placement = match placement_policy {
            Some(X11PlacementPolicy::CompositorManaged) => {
                persisted_placement.unwrap_or_else(|| {
                    self.allocate_initial_frame(
                        None,
                        (geometry.width.max(1), geometry.height.max(1)),
                        frame_extents,
                    )
                })
            }
            Some(
                X11PlacementPolicy::ClientPositioned
                | X11PlacementPolicy::ParentRelative
                | X11PlacementPolicy::OverrideRedirect,
            )
            | None => SurfacePlacement::absolute_root_at(geometry.x, geometry.y),
        };
        let frame = WindowGeometry::new(placement, geometry.width.max(1), geometry.height.max(1));
        let materialized_client_rect =
            self.materialized_x11_client_rect_for_frame(window_id, frame);
        if let Some(window) = self.window_mut(window_id)
            && let Some(x11_geometry) = window.x11_geometry.as_mut()
        {
            x11_geometry.client = if placement_policy == Some(X11PlacementPolicy::CompositorManaged)
            {
                materialized_client_rect.map_or(x11_geometry.client, |rect| {
                    crate::xwayland::xwm::X11Geometry {
                        x: rect.x().round() as i32,
                        y: rect.y().round() as i32,
                        ..geometry
                    }
                })
            } else {
                geometry
            };
            x11_geometry.frame = frame;
        }
        if let Some(rect) = materialized_client_rect {
            self.set_x11_materialized_client_rect(window_id, rect);
        }
        self.trace_x11_geometry_authority_change(
            window_id,
            X11GeometryAuthoritySource::ConfigureNotify,
            old_geometry.map(|geometry| geometry.client),
            old_geometry.map(|geometry| geometry.frame),
            old_materialized,
        );
        if self.active_toplevel_resizes.contains_key(&root_surface_id) {
            return false;
        }
        let changed = self.surface_placement(root_surface_id) != placement
            || self
                .current_visual_root_window_geometry(root_surface_id)
                .is_some_and(|current| {
                    current.width != geometry.width || current.height != geometry.height
                });
        self.set_surface_placement_with_cause(
            root_surface_id,
            placement,
            RenderGenerationCause::WindowMove,
        );
        if let Some(visual) = self.toplevel_visual_geometries.get_mut(&root_surface_id) {
            visual.placement = placement;
            visual.width = geometry.width;
            visual.height = geometry.height;
            self.update_toplevel_visual_render_assignment(root_surface_id);
        }
        let child_surfaces = self
            .renderable_surfaces
            .iter()
            .filter_map(|surface| {
                (self.root_surface_id_for_surface(surface.surface_id) == root_surface_id)
                    .then_some(surface.surface_id)
            })
            .collect::<Vec<_>>();
        for surface_id in child_surfaces {
            if let Some(surface) = self
                .renderable_surfaces
                .iter_mut()
                .find(|surface| surface.surface_id == surface_id)
            {
                surface.placement = placement;
            }
        }
        if changed {
            self.advance_render_generation(RenderGenerationCause::WindowMove);
        }
        changed
    }

    /// Returns the canonical geometry Typhon has accepted as applied for X11.
    /// Interactive resize preview geometry is stored separately.
    pub(in crate::compositor) fn x11_authoritative_geometry(
        &self,
        handle: X11WindowHandle,
    ) -> Option<crate::xwayland::xwm::X11Geometry> {
        let window_id = self.window_id_for_x11_handle(handle)?;
        let window = self.window(window_id)?;
        window.x11_geometry.map(|geometry| geometry.client)
    }

    pub(in crate::compositor) fn x11_placement_policy(
        &self,
        handle: X11WindowHandle,
    ) -> Option<X11PlacementPolicy> {
        self.window_id_for_x11_handle(handle)
            .and_then(|window_id| self.window(window_id))
            .and_then(|window| window.x11_placement_policy)
    }

    pub(in crate::compositor) fn effective_managed_x11_border_width(
        &self,
        handle: X11WindowHandle,
        requested: u32,
    ) -> u32 {
        let Some(window_id) = self.window_id_for_x11_handle(handle) else {
            return requested;
        };
        let Some(window) = self.window(window_id) else {
            return requested;
        };
        if window.kind == DesktopWindowKind::Managed
            && window.is_normal_x11_role()
            && window.x11_placement_policy == Some(X11PlacementPolicy::CompositorManaged)
        {
            0
        } else {
            requested
        }
    }

    pub(in crate::compositor) fn apply_x11_published_state(
        &mut self,
        handle: X11WindowHandle,
        state: crate::xwayland::xwm::X11PublishedState,
    ) -> bool {
        let Some(window_id) = self.window_id_for_x11_handle(handle) else {
            return false;
        };
        let mode = if state.fullscreen {
            ToplevelMode::Fullscreen
        } else if state.maximized {
            ToplevelMode::Maximized
        } else {
            ToplevelMode::Normal
        };
        self.transition_x11_window_mode_from_source(
            window_id,
            mode,
            state.hidden,
            WindowModeRequestSource::X11Ewmh,
        );
        true
    }

    pub(in crate::compositor) fn apply_x11_state_request(
        &mut self,
        handle: X11WindowHandle,
        request: crate::xwayland::xwm::X11StateRequest,
    ) -> Option<crate::xwayland::xwm::X11PublishedState> {
        let window_id = self.window_id_for_x11_handle(handle)?;
        let window = self.window(window_id)?;
        let mut state = crate::xwayland::xwm::X11PublishedState {
            fullscreen: window.state.mode() == ToplevelMode::Fullscreen,
            maximized: window.state.mode() == ToplevelMode::Maximized,
            hidden: window.state.is_minimized(),
            activated: self.focused_window_id == Some(window_id),
        };
        let mut maximized_horizontal = state.maximized;
        let mut maximized_vertical = state.maximized;
        for atom in [request.first, request.second].into_iter().flatten() {
            let value = match atom {
                crate::xwayland::xwm::X11StateAtom::Fullscreen => &mut state.fullscreen,
                crate::xwayland::xwm::X11StateAtom::MaximizedHorizontal => {
                    &mut maximized_horizontal
                }
                crate::xwayland::xwm::X11StateAtom::MaximizedVertical => &mut maximized_vertical,
                crate::xwayland::xwm::X11StateAtom::Hidden => &mut state.hidden,
            };
            *value = crate::xwayland::xwm::ewmh::apply_state_action(*value, request.action);
        }
        state.maximized = crate::xwayland::xwm::ewmh::aggregate_maximize(
            maximized_horizontal,
            maximized_vertical,
        );
        self.apply_x11_published_state(handle, state);
        Some(state)
    }

    pub(in crate::compositor) fn raise_window_id(&mut self, id: WindowId) -> bool {
        if !self.desktop_windows.contains_key(&id) {
            return false;
        }
        let x11_window = self
            .window(id)
            .is_some_and(|window| matches!(window.backend, WindowBackend::X11(_)));
        let raised = self.x11_subtree_order(id);
        if raised.is_empty() {
            return false;
        }
        if self.window_stacking.ends_with(&raised) {
            if raised.len() == 1
                && self
                    .window(id)
                    .is_some_and(DesktopWindow::is_normal_x11_role)
            {
                return false;
            }
            return true;
        }
        self.window_stacking
            .retain(|window_id| !raised.contains(window_id));
        self.window_stacking.extend(raised);
        self.normalize_window_stacking();
        if x11_window {
            self.backend_commands.push(
                crate::compositor::window_backend::WindowBackendCommand::RestackExact {
                    windows: self.x11_stack_window_ids(),
                },
            );
        }
        true
    }

    pub(in crate::compositor) fn apply_x11_stack_request(
        &mut self,
        handle: X11WindowHandle,
        sibling: Option<X11WindowHandle>,
        mode: crate::xwayland::xwm::X11StackMode,
    ) -> bool {
        let Some(window_id) = self.window_id_for_x11_handle(handle) else {
            return false;
        };
        let sibling_id = sibling.and_then(|handle| self.window_id_for_x11_handle(handle));
        let original = self.window_stacking.clone();
        let raised = self.x11_subtree_order(window_id);
        let raised_set = raised
            .iter()
            .copied()
            .collect::<std::collections::HashSet<_>>();
        let Some(sibling_id) = sibling_id.filter(|id| !raised_set.contains(id)) else {
            if sibling.is_some() {
                return false;
            }
            if !matches!(
                mode,
                crate::xwayland::xwm::X11StackMode::Above
                    | crate::xwayland::xwm::X11StackMode::Below
            ) {
                return false;
            }
            self.window_stacking
                .retain(|candidate| !raised_set.contains(candidate));
            if matches!(mode, crate::xwayland::xwm::X11StackMode::Above) {
                self.window_stacking.extend(raised);
            } else {
                let mut reordered = raised;
                reordered.extend(std::mem::take(&mut self.window_stacking));
                self.window_stacking = reordered;
            }
            self.rebuild_x11_transient_relationships();
            return self.window_stacking != original;
        };
        let original_window_index = original
            .iter()
            .position(|candidate| *candidate == window_id)
            .unwrap_or(0);
        let sibling_index = original
            .iter()
            .position(|candidate| *candidate == sibling_id)
            .unwrap_or(0);
        let effective_mode = match mode {
            crate::xwayland::xwm::X11StackMode::TopIf => (original_window_index < sibling_index)
                .then_some(crate::xwayland::xwm::X11StackMode::Above),
            crate::xwayland::xwm::X11StackMode::BottomIf => (original_window_index > sibling_index)
                .then_some(crate::xwayland::xwm::X11StackMode::Below),
            crate::xwayland::xwm::X11StackMode::Opposite => {
                Some(if original_window_index < sibling_index {
                    crate::xwayland::xwm::X11StackMode::Above
                } else {
                    crate::xwayland::xwm::X11StackMode::Below
                })
            }
            mode => Some(mode),
        };
        let Some(effective_mode) = effective_mode else {
            return false;
        };
        self.window_stacking
            .retain(|candidate| !raised_set.contains(candidate));
        let sibling_index = self
            .window_stacking
            .iter()
            .position(|candidate| *candidate == sibling_id)
            .unwrap_or(self.window_stacking.len());
        let insertion = matches!(effective_mode, crate::xwayland::xwm::X11StackMode::Above)
            .then_some(sibling_index.saturating_add(1))
            .unwrap_or(sibling_index);
        self.window_stacking.splice(insertion..insertion, raised);
        self.rebuild_x11_transient_relationships();
        self.window_stacking != original
    }

    fn reorder_x11_family(&mut self, root: WindowId) -> bool {
        let family = self.x11_subtree_order(root);
        if family.len() < 2 {
            return false;
        }
        let original_stack = self.window_stacking.clone();
        let mut ordered = family;
        ordered.sort_by_key(|id| {
            let mut depth = 0usize;
            let mut current = *id;
            let mut seen = std::collections::HashSet::new();
            while current != root && seen.insert(current) {
                let Some(parent) = self
                    .window(current)
                    .and_then(|window| window.relationships.transient_for)
                else {
                    break;
                };
                current = parent;
                depth += 1;
            }
            (
                depth,
                self.window_stacking
                    .iter()
                    .position(|candidate| candidate == id),
            )
        });
        for child in ordered.into_iter().filter(|id| *id != root) {
            let Some(parent) = self
                .window(child)
                .and_then(|window| window.relationships.transient_for)
            else {
                continue;
            };
            let Some(parent_index) = self.window_stacking.iter().position(|id| *id == parent)
            else {
                continue;
            };
            let Some(child_index) = self.window_stacking.iter().position(|id| *id == child) else {
                continue;
            };
            if child_index < parent_index {
                let child = self.window_stacking.remove(child_index);
                let parent_index = self
                    .window_stacking
                    .iter()
                    .position(|id| *id == parent)
                    .unwrap_or(self.window_stacking.len());
                self.window_stacking.insert(parent_index + 1, child);
            }
        }
        let stack_changed = self.window_stacking != original_stack;
        if stack_changed {
            self.reorder_renderable_surfaces_by_window_stack();
        }
        stack_changed
    }

    pub(in crate::compositor) fn raise_x11_family_for_surface(&mut self, surface_id: u32) -> bool {
        let Some(id) = self.window_id_for_surface(surface_id) else {
            return false;
        };
        self.raise_window_id(id)
    }

    pub(in crate::compositor) fn x11_subtree_order(&self, id: WindowId) -> Vec<WindowId> {
        let members = self
            .desktop_windows
            .values()
            .filter(|window| {
                if matches!(window.backend, WindowBackend::X11(_))
                    && !window.participates_in_x11_transient_family()
                {
                    return false;
                }
                let mut current = window.id;
                let mut seen = std::collections::HashSet::new();
                while seen.insert(current) {
                    if current == id {
                        return true;
                    }
                    let Some(parent) = self
                        .window(current)
                        .and_then(|candidate| candidate.relationships.transient_for)
                    else {
                        break;
                    };
                    current = parent;
                }
                false
            })
            .map(|window| window.id)
            .collect::<std::collections::HashSet<_>>();
        self.window_stacking
            .iter()
            .copied()
            .filter(|candidate| members.contains(candidate))
            .collect()
    }

    pub(in crate::compositor) fn x11_client_lists(
        &self,
    ) -> (
        Vec<crate::xwayland::X11WindowHandle>,
        Vec<crate::xwayland::X11WindowHandle>,
    ) {
        let mut client_list = self
            .desktop_windows
            .values()
            .filter(|window| {
                window.kind == DesktopWindowKind::Managed && window.is_normal_x11_role()
            })
            .filter_map(|window| match window.backend {
                WindowBackend::X11(handle) => Some((window.id, handle)),
                WindowBackend::Xdg(_) => None,
            })
            .collect::<Vec<_>>();
        client_list.sort_by_key(|(id, _)| *id);
        let client_list = client_list
            .iter()
            .map(|(_, handle)| *handle)
            .collect::<Vec<_>>();
        let stacking = self
            .window_stacking
            .iter()
            .filter_map(|id| self.window(*id))
            .filter(|window| {
                window.kind == DesktopWindowKind::Managed && window.is_normal_x11_role()
            })
            .filter_map(|window| match window.backend {
                WindowBackend::X11(handle) => Some(handle),
                WindowBackend::Xdg(_) => None,
            })
            .collect::<Vec<_>>();
        (client_list, stacking)
    }

    pub(in crate::compositor) fn x11_stack_window_ids(&self) -> Vec<WindowId> {
        self.window_stacking
            .iter()
            .filter_map(|id| self.window(*id))
            .filter(|window| window.participates_in_x11_transient_family())
            .map(|window| window.id)
            .collect()
    }

    pub(in crate::compositor) fn x11_stack_handles(&self) -> Vec<X11WindowHandle> {
        self.window_stacking
            .iter()
            .filter_map(|id| self.window(*id))
            .filter(|window| window.participates_in_x11_transient_family())
            .filter_map(|window| match window.backend {
                WindowBackend::X11(handle) => Some(handle),
                WindowBackend::Xdg(_) => None,
            })
            .collect()
    }

    pub(in crate::compositor) fn queue_backend_configure(
        &mut self,
        window_id: WindowId,
        geometry: WindowGeometry,
        mode: ToplevelMode,
        resizing: bool,
    ) {
        let resize_epoch = self
            .window(window_id)
            .and_then(|window| match window.backend {
                WindowBackend::X11(handle) => self.x11_resize_interaction_epoch(handle),
                WindowBackend::Xdg(_) => None,
            });
        // Consecutive intermediate updates in one X11 resize epoch are replaceable.
        // Do not cross a finalize, move, focus, mode change, or other command barrier.
        if resizing
            && resize_epoch.is_some()
            && let Some(crate::compositor::window_backend::WindowBackendCommand::Configure {
                window: previous_window,
                geometry: previous_geometry,
                mode: previous_mode,
                resizing: true,
                resize_epoch: previous_epoch,
            }) = self.backend_commands.last_mut()
            && *previous_window == window_id
            && *previous_mode == mode
            && *previous_epoch == resize_epoch
        {
            *previous_geometry = geometry;
            return;
        }
        self.backend_commands.push(
            crate::compositor::window_backend::WindowBackendCommand::Configure {
                window: window_id,
                geometry,
                mode,
                resizing,
                resize_epoch,
            },
        );
    }

    pub(in crate::compositor) fn queue_backend_finalize_resize(
        &mut self,
        window_id: WindowId,
        geometry: WindowGeometry,
        mode: ToplevelMode,
    ) {
        let resize_epoch = self
            .window(window_id)
            .and_then(|window| match window.backend {
                WindowBackend::X11(handle) => self.x11_resize_interaction_epoch(handle),
                WindowBackend::Xdg(_) => None,
            });
        self.backend_commands.push(
            crate::compositor::window_backend::WindowBackendCommand::FinalizeResize {
                window: window_id,
                geometry,
                mode,
                resize_epoch,
            },
        );
    }

    pub(in crate::compositor) fn queue_backend_activation(
        &mut self,
        window_id: WindowId,
        activated: bool,
    ) {
        if self
            .window(window_id)
            .is_some_and(|window| matches!(window.backend, WindowBackend::X11(_)))
        {
            self.backend_commands.push(
                crate::compositor::window_backend::WindowBackendCommand::SetActivated {
                    window: window_id,
                    activated,
                },
            );
        }
    }

    pub(in crate::compositor) fn update_desktop_focus_window(
        &mut self,
        new_surface_id: u32,
        _surface_changed: bool,
    ) -> Option<WindowId> {
        let old_window_id = self.focused_window_id;
        let new_window_id = self.window_id_for_focus_surface(new_surface_id);
        if old_window_id != new_window_id {
            if let Some(window_id) = old_window_id {
                self.queue_backend_activation(window_id, false);
            }
            if let Some(window_id) = new_window_id {
                self.queue_backend_activation(window_id, true);
            }
        }
        new_window_id
    }

    pub(in crate::compositor) fn queue_backend_state(&mut self, window_id: WindowId) {
        let Some(window) = self.window(window_id) else {
            return;
        };
        if matches!(window.backend, WindowBackend::X11(_)) {
            self.backend_commands.push(
                crate::compositor::window_backend::WindowBackendCommand::PublishState {
                    window: window_id,
                    mode: window.state.mode(),
                    minimized: window.state.is_minimized()
                        && !self.pending_xwayland_restores.contains_key(&window_id),
                    activated: self.focused_window_id == Some(window_id),
                },
            );
        }
    }

    pub(in crate::compositor) fn take_backend_commands(
        &mut self,
    ) -> Vec<crate::compositor::window_backend::WindowBackendCommand> {
        std::mem::take(&mut self.backend_commands)
    }

    pub(in crate::compositor) fn has_pending_xwayland_backend_commands(&self) -> bool {
        let is_x11_window = |window_id: &WindowId| {
            self.window(*window_id)
                .is_some_and(|window| matches!(window.backend, WindowBackend::X11(_)))
        };

        self.backend_commands.iter().any(|command| match command {
            crate::compositor::window_backend::WindowBackendCommand::Configure { window, .. }
            | crate::compositor::window_backend::WindowBackendCommand::FinalizeResize {
                window, ..
            }
            | crate::compositor::window_backend::WindowBackendCommand::Close { window }
            | crate::compositor::window_backend::WindowBackendCommand::SetMapped { window, .. }
            | crate::compositor::window_backend::WindowBackendCommand::SetActivated { window, .. }
            | crate::compositor::window_backend::WindowBackendCommand::Restack { window }
            | crate::compositor::window_backend::WindowBackendCommand::PublishState { window, .. }
            | crate::compositor::window_backend::WindowBackendCommand::SetWorkspace { window, .. }
            | crate::compositor::window_backend::WindowBackendCommand::ClearWorkspace { window } => {
                is_x11_window(window)
            }
            crate::compositor::window_backend::WindowBackendCommand::RestackExact { windows } => {
                windows.iter().any(is_x11_window)
            }
            crate::compositor::window_backend::WindowBackendCommand::PublishWorkspaceState {
                ..
            } => true,
        })
    }

    pub(in crate::compositor) fn has_pending_x11_resize_backend_command(
        &self,
        handle: crate::xwayland::X11WindowHandle,
        resize_epoch: u64,
    ) -> bool {
        let Some(window_id) = self.window_id_for_x11_handle(handle) else {
            return false;
        };

        self.backend_commands.iter().any(|command| match command {
            crate::compositor::window_backend::WindowBackendCommand::Configure {
                window,
                resizing,
                resize_epoch: command_epoch,
                ..
            } => *window == window_id && *resizing && *command_epoch == Some(resize_epoch),
            crate::compositor::window_backend::WindowBackendCommand::FinalizeResize {
                window,
                resize_epoch: command_epoch,
                ..
            } => *window == window_id && *command_epoch == Some(resize_epoch),
            _ => false,
        })
    }

    pub(in crate::compositor) fn window_id_for_surface(&self, surface_id: u32) -> Option<WindowId> {
        self.window_by_root_surface.get(&surface_id).copied()
    }

    pub(in crate::compositor) fn window(&self, id: WindowId) -> Option<&DesktopWindow> {
        self.desktop_windows.get(&id)
    }

    pub(in crate::compositor) fn window_mut(&mut self, id: WindowId) -> Option<&mut DesktopWindow> {
        self.desktop_windows.get_mut(&id)
    }
}

fn relationship_cycle(
    child: WindowId,
    parents: &std::collections::HashMap<WindowId, Option<WindowId>>,
) -> bool {
    let mut current = child;
    let mut seen = std::collections::HashSet::new();
    while seen.insert(current) {
        let Some(Some(parent)) = parents.get(&current) else {
            return false;
        };
        current = *parent;
        if current == child {
            return true;
        }
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) enum X11SurfaceAttachmentError {
    UnknownWindow,
    DuplicateSurface,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) enum X11WindowAdmissionError {
    StaleGeneration,
    SurfaceNotXwayland,
    SurfaceNotAssociated,
    DuplicateX11Window,
    DuplicateRootSurface,
    WindowIdExhausted,
}
