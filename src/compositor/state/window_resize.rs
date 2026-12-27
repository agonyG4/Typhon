use super::*;

/// Describes whether a new visual geometry is installed immediately or
/// animated from an explicitly captured pre-mutation source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) enum VisualGeometryTransition {
    Immediate,
    Animated {
        source: WindowGeometry,
        kind: PresentationAnimationKind,
    },
}

impl CompositorState {
    pub(in crate::compositor) fn begin_x11_resize_for_test(
        &mut self,
        handle: crate::xwayland::X11WindowHandle,
        geometry: crate::xwayland::xwm::X11Geometry,
    ) -> bool {
        let Some(window_id) = self.window_id_for_x11_handle(handle) else {
            return false;
        };
        let Some(root_surface_id) = self.window(window_id).map(|window| window.root_surface_id)
        else {
            return false;
        };
        self.queue_resize_root_window_to(
            root_surface_id,
            geometry.width,
            geometry.height,
            SurfacePlacement::absolute_root_at(geometry.x, geometry.y),
            ResizeEdges::BOTTOM_RIGHT,
            ResizeInteractionId::new(0x7fff_ffff),
        )
    }

    pub(in crate::compositor) fn finalize_x11_resize_for_test(
        &mut self,
        handle: crate::xwayland::X11WindowHandle,
        geometry: crate::xwayland::xwm::X11Geometry,
    ) -> bool {
        let Some(window_id) = self.window_id_for_x11_handle(handle) else {
            return false;
        };
        let Some(mode) = self.window(window_id).map(|window| window.state.mode()) else {
            return false;
        };
        if let Some(root_surface_id) = self.window(window_id).map(|window| window.root_surface_id)
            && let Some(active) = self.active_toplevel_resizes.get(&root_surface_id).copied()
        {
            // Keep this test-only native entry point equivalent to a pointer
            // release: the final compositor visual geometry is sealed before
            // the XWM content transaction is allowed to present.
            let _ = self.preview_resize_root_window_to(
                root_surface_id,
                geometry.width,
                geometry.height,
                SurfacePlacement::absolute_root_at(geometry.x, geometry.y),
                active.edges,
                active.interaction_id,
            );
        }
        self.queue_backend_finalize_resize(
            window_id,
            WindowGeometry::new(
                SurfacePlacement::absolute_root_at(geometry.x, geometry.y),
                geometry.width,
                geometry.height,
            ),
            mode,
        );
        true
    }

    pub(in crate::compositor) fn queue_resize_root_window_to(
        &mut self,
        surface_id: u32,
        width: u32,
        height: u32,
        placement: SurfacePlacement,
        edges: ResizeEdges,
        interaction_id: ResizeInteractionId,
    ) -> bool {
        let Some(window_id) = self.window_id_for_surface(surface_id) else {
            return false;
        };
        if !self.toplevel_surfaces.contains_key(&surface_id) {
            let geometry = self.clamp_resize_geometry(
                surface_id,
                WindowGeometry::new(placement, width, height),
                edges,
            );
            let applied = self.preview_resize_root_window_to(
                surface_id,
                geometry.width,
                geometry.height,
                geometry.placement,
                edges,
                interaction_id,
            );
            if applied {
                self.queue_backend_configure(
                    window_id,
                    geometry,
                    self.window(window_id)
                        .map(|window| window.state.mode())
                        .unwrap_or(ToplevelMode::Normal),
                    true,
                );
            }
            return applied;
        }
        if !self.toplevel_surfaces.contains_key(&surface_id) {
            return false;
        };
        let geometry = self.queue_resize_configure_target(
            surface_id,
            WindowGeometry::new(placement, width, height),
            edges,
            interaction_id,
        );
        self.preview_resize_root_window_to(
            surface_id,
            geometry.width,
            geometry.height,
            geometry.placement,
            edges,
            interaction_id,
        )
    }

    /// Queues `target` as the next resize configure of an xdg toplevel
    /// without touching its visual geometry. Returns the clamped geometry.
    pub(in crate::compositor) fn queue_resize_configure_target(
        &mut self,
        surface_id: u32,
        target: WindowGeometry,
        edges: ResizeEdges,
        interaction_id: ResizeInteractionId,
    ) -> WindowGeometry {
        let geometry = self.clamp_resize_geometry(surface_id, target, edges);
        let width = geometry.width;
        let height = geometry.height;
        let placement = geometry.placement;
        let pending = PendingResizeConfigure {
            surface_id,
            width,
            height,
            placement,
            edges,
            resizing: true,
            interaction_id,
        };
        self.resize_flow_metrics.configures_requested = self
            .resize_flow_metrics
            .configures_requested
            .saturating_add(1);
        let flow = self.resize_configure_flows.entry(surface_id).or_default();
        let queued_before = flow.queued_latest();
        let capacity_blocked = flow.in_flight_configure_count()
            >= crate::compositor::interaction::MAX_IN_FLIGHT_RESIZE_CONFIGURES;
        let queued = flow.queue(pending);
        self.update_resize_retained_configure_peak(surface_id);
        if !queued {
            self.resize_flow_metrics.duplicate_configure_sizes_skipped = self
                .resize_flow_metrics
                .duplicate_configure_sizes_skipped
                .saturating_add(1);
        }
        let replaced_queued = queued && queued_before.is_some() && queued_before != Some(pending);
        if replaced_queued {
            self.resize_flow_metrics.geometries_coalesced = self
                .resize_flow_metrics
                .geometries_coalesced
                .saturating_add(1);
            self.resize_flow_metrics.pending_resize_updates_replaced = self
                .resize_flow_metrics
                .pending_resize_updates_replaced
                .saturating_add(1);
            if compositor_debug_surface_logging_enabled() {
                eprintln!(
                    "oblivion-one compositor: resize_flow surface={surface_id} decision=coalesced queued_serial=not-sent queued_size={}x{} final_pending=false preview_active=true",
                    pending.width, pending.height,
                );
            }
        }
        if queued && capacity_blocked {
            self.resize_flow_metrics.resize_configure_capacity_blocked = self
                .resize_flow_metrics
                .resize_configure_capacity_blocked
                .saturating_add(1);
        }
        if queued {
            self.resize_flow_debug_event(
                "configure_queued",
                surface_id,
                None,
                None,
                None,
                true,
                Some(WindowGeometry::new(placement, width, height)),
            );
        }
        geometry
    }

    /// The lead for `surface_id` when its interactive resize configures are
    /// timed by the output runtime rather than sent at render admission.
    fn resize_configure_lead_ns(&self, surface_id: u32) -> Option<u64> {
        if !crate::compositor::resize_configure_lead_enabled()
            || !self.toplevel_surfaces.contains_key(&surface_id)
        {
            return None;
        }
        self.resize_configure_lead.lead_ns(surface_id)
    }

    /// Whether a floating resize of `surface_id` shows the client's committed
    /// size (no compositor preview owns it).
    pub(in crate::compositor) fn client_led_resize_surface(&self, surface_id: u32) -> bool {
        self.resize_is_client_led_by_policy(surface_id)
            && !self.active_toplevel_resizes.contains_key(&surface_id)
    }

    /// Whether `surface_id` resizes client-led as long as its client keeps up.
    /// A preview it has anyway took over from a stalled client.
    fn resize_is_client_led_by_policy(&self, surface_id: u32) -> bool {
        self.resize_visual_override
            .unwrap_or_else(crate::compositor::resize_visual_client_led)
            && self.toplevel_surfaces.contains_key(&surface_id)
    }

    /// When the client of `surface_id` counts as stalled, unless it answers
    /// its resize configures first.
    fn resize_stall_deadline(&self, surface_id: u32) -> Option<Instant> {
        self.resize_configure_flows
            .get(&surface_id)?
            .unanswered_since()?
            .checked_add(self.resize_configure_lead.stall_limit())
    }

    pub(in crate::compositor) fn resize_client_stalled(
        &self,
        surface_id: u32,
        now: Instant,
    ) -> bool {
        self.resize_stall_deadline(surface_id)
            .is_some_and(|deadline| now >= deadline)
    }

    /// Hands the frame of a client-led resize to the compositor's preview once
    /// its client has left a configure unanswered for too long, so the edge
    /// follows the pointer whether or not the client draws. The preview keeps
    /// the frame until the drag's final commit. Returns when to call again.
    ///
    /// Pointer motion makes the same decision at render admission; this covers
    /// a pointer that stopped while the client owed it a frame.
    pub(in crate::compositor) fn service_resize_stall(&mut self, now: Instant) -> Option<Instant> {
        let surface_id = self.client_led_resize_root()?;
        let deadline = self.resize_stall_deadline(surface_id)?;
        if now < deadline {
            return Some(deadline);
        }
        let interaction = self.window_interaction?;
        let WindowInteractionKind::Resize(edges) = interaction.kind else {
            return None;
        };
        let interaction_id = interaction.resize_interaction_id?;
        let geometry = self
            .pending_floating_resize
            .or(self.resize_configure_lead.target)
            .filter(|target| target.interaction_id == interaction.id)
            .map(|target| target.geometry)
            .or_else(|| {
                let flow = self.resize_configure_flows.get(&surface_id)?;
                flow.queued_latest()
                    .map(|queued| (queued.placement, queued.width, queued.height))
                    .or_else(|| {
                        flow.latest_sent_target()
                            .map(|(sent, _)| (sent.placement, sent.width, sent.height))
                    })
                    .map(|(placement, width, height)| WindowGeometry::new(placement, width, height))
            })?;
        let geometry = self.clamp_resize_geometry(surface_id, geometry, edges);
        self.preview_resize_root_window_to(
            surface_id,
            geometry.width,
            geometry.height,
            geometry.placement,
            edges,
            interaction_id,
        );
        None
    }

    /// The root of the floating resize the pointer drives, when it is
    /// client-led.
    pub(in crate::compositor) fn client_led_resize_root(&self) -> Option<u32> {
        let interaction = self.window_interaction?;
        (matches!(interaction.kind, WindowInteractionKind::Resize(_))
            && !interaction.tiled_resize
            && interaction.drag_committed
            && self.client_led_resize_surface(interaction.root_surface_id))
        .then_some(interaction.root_surface_id)
    }

    /// The root of the interactive resize the pointer drives, client-led or
    /// previewed.
    pub(in crate::compositor) fn interactive_resize_root(&self) -> Option<u32> {
        let interaction = self.window_interaction?;
        (matches!(interaction.kind, WindowInteractionKind::Resize(_)) && !interaction.tiled_resize)
            .then_some(interaction.root_surface_id)
    }

    /// Whether the pointer drives a client-led resize. Its next commit is
    /// always on the way, so a composite without new content is worth
    /// holding for it.
    pub(in crate::compositor) fn client_led_resize_active(&self) -> bool {
        self.client_led_resize_root().is_some()
    }

    /// Records how long before a refresh a composite has to start (render
    /// cost plus margin) so lead configures aim at that start. Only kept
    /// while a client-led resize runs.
    pub(in crate::compositor) fn note_resize_composite_lead(&mut self, lead_ns: u64) {
        self.resize_configure_lead.composite_lead_ns = if self.client_led_resize_root().is_some() {
            lead_ns
        } else {
            0
        };
    }

    /// Whether render admission should only preview `surface_id` and leave
    /// its configure to the lead timer. A lead the runtime did not service
    /// since the previous admission hands the configure back to admission.
    pub(in crate::compositor) fn resize_configure_lead_defers_admission(
        &self,
        surface_id: u32,
    ) -> bool {
        self.resize_configure_lead.unserviced_admissions == 0
            && self.resize_configure_lead_ns(surface_id).is_some()
    }

    pub(in crate::compositor) fn has_pending_resize_configure_lead(&self) -> bool {
        self.resize_configure_lead.target.is_some()
            && crate::compositor::resize_configure_lead_enabled()
    }

    /// Sends the pending interactive resize target once the client's measured
    /// response time says its commit will just make the composite that
    /// starts at `next_refresh_ns`. Returns when to call again, if at all.
    pub(in crate::compositor) fn service_resize_configure_lead(
        &mut self,
        now_ns: u64,
        next_refresh_ns: u64,
        refresh_ns: u64,
    ) -> Option<u64> {
        self.resize_configure_lead.refresh_ns = refresh_ns;
        let target = self.resize_configure_lead.target?;
        let lead_ns = self.resize_configure_lead_ns(target.surface_id)?;
        // A client-led commit is composited when it lands; it has to land
        // before the last composite start that still makes the refresh.
        let client_led = self.client_led_resize_surface(target.surface_id);
        let next_refresh_ns = if client_led {
            self.resize_configure_lead
                .composite_start_ns(now_ns, next_refresh_ns)
        } else {
            next_refresh_ns
        };
        // One configure per refresh: a later pointer target waits for the
        // next interval instead of making the client draw twice.
        if self.resize_configure_lead.already_sent_for(next_refresh_ns) {
            return Some(next_refresh_ns);
        }
        let send_at_ns = next_refresh_ns.saturating_sub(lead_ns);
        if now_ns < send_at_ns {
            return Some(send_at_ns);
        }
        self.resize_configure_lead.target = None;
        self.resize_configure_lead.sent_for_refresh_ns = next_refresh_ns;
        self.resize_configure_lead.unserviced_admissions = 0;
        // Only a composite start that the runtime reported can be missed.
        self.resize_configure_lead.awaiting_start_ns = (client_led
            && self.resize_configure_lead.composite_lead_ns != 0)
            .then_some(next_refresh_ns);
        let Some(interaction) = self.window_interaction else {
            return None;
        };
        if interaction.id != target.interaction_id
            || interaction.root_surface_id != target.surface_id
            || interaction.tiled_resize
            || !matches!(interaction.kind, WindowInteractionKind::Resize(_))
        {
            return None;
        }
        let Some(resize_interaction_id) = interaction.resize_interaction_id else {
            return None;
        };
        self.queue_resize_configure_target(
            target.surface_id,
            target.geometry,
            target.edges,
            resize_interaction_id,
        );
        self.flush_pending_resize_configure();
        None
    }

    pub(in crate::compositor) fn clamp_resize_geometry(
        &self,
        surface_id: u32,
        geometry: WindowGeometry,
        edges: ResizeEdges,
    ) -> WindowGeometry {
        let constraints = self.toplevel_constraints(surface_id);
        let (width, height) = constrain_icccm_size(geometry.width, geometry.height, constraints);
        let mut placement = geometry.placement;
        if edges.left && width != geometry.width {
            let requested_right = placement
                .local_x
                .saturating_add(i32::try_from(geometry.width).unwrap_or(i32::MAX));
            placement.local_x =
                requested_right.saturating_sub(i32::try_from(width).unwrap_or(i32::MAX));
        }
        if edges.top && height != geometry.height {
            let requested_bottom = placement
                .local_y
                .saturating_add(i32::try_from(geometry.height).unwrap_or(i32::MAX));
            placement.local_y =
                requested_bottom.saturating_sub(i32::try_from(height).unwrap_or(i32::MAX));
        }

        WindowGeometry::new(placement, width, height)
    }

    pub(in crate::compositor) fn clamp_toplevel_width(&self, surface_id: u32, width: u32) -> u32 {
        let constraints = self.toplevel_constraints(surface_id);
        constrain_icccm_dimension(
            width,
            constraints.min_width,
            constraints.max_width,
            constraints.base_width,
            constraints.width_increment,
            MIN_WINDOW_WIDTH,
        )
    }

    pub(in crate::compositor) fn clamp_toplevel_height(&self, surface_id: u32, height: u32) -> u32 {
        let constraints = self.toplevel_constraints(surface_id);
        constrain_icccm_dimension(
            height,
            constraints.min_height,
            constraints.max_height,
            constraints.base_height,
            constraints.height_increment,
            MIN_WINDOW_HEIGHT,
        )
    }

    pub(in crate::compositor) fn toplevel_constraints(
        &self,
        surface_id: u32,
    ) -> ToplevelSizeConstraints {
        self.toplevel_window_constraints(surface_id)
    }

    pub(in crate::compositor) fn preview_resize_root_window_to(
        &mut self,
        surface_id: u32,
        width: u32,
        height: u32,
        placement: SurfacePlacement,
        edges: ResizeEdges,
        interaction_id: ResizeInteractionId,
    ) -> bool {
        let flow_sequence = self
            .resize_configure_flows
            .get(&surface_id)
            .and_then(ResizeConfigureFlow::in_flight_sequence)
            .unwrap_or_else(|| self.next_resize_configure_sequence.saturating_add(1));
        let previous = self
            .toplevel_visual_geometries
            .get(&surface_id)
            .copied()
            .or_else(|| {
                self.current_visual_root_window_geometry(surface_id)
                    .map(|geometry| ToplevelVisualGeometry {
                        placement: geometry.placement,
                        width: geometry.width,
                        height: geometry.height,
                        active_resize: None,
                        mode_transition: false,
                        xdg_mode_transition_fence: None,
                    })
            });
        let render_target_cleared = self
            .renderable_surfaces
            .iter_mut()
            .find(|surface| surface.surface_id == surface_id)
            .and_then(|surface| surface.render_target_size.take())
            .is_some();
        if previous.is_some_and(|visual| {
            visual.width == width
                && visual.height == height
                && visual.placement == placement
                && visual.active_resize == Some(interaction_id)
        }) && !render_target_cleared
        {
            return false;
        }

        self.toplevel_visual_geometries.insert(
            surface_id,
            ToplevelVisualGeometry {
                placement,
                width,
                height,
                active_resize: Some(interaction_id),
                mode_transition: false,
                xdg_mode_transition_fence: None,
            },
        );
        let previous_resize = self.active_toplevel_resizes.get(&surface_id).copied();
        if previous_resize.is_none() {
            self.active_toplevel_resizes.insert(
                surface_id,
                ActiveToplevelResize {
                    interaction_id,
                    flow_sequence,
                    edges,
                    activated_at: Instant::now(),
                    superseded_by_move: false,
                },
            );
            self.resize_flow_metrics.preview_activations = self
                .resize_flow_metrics
                .preview_activations
                .saturating_add(1);
        } else if previous_resize.is_some_and(|resize| resize.interaction_id != interaction_id) {
            self.active_toplevel_resizes.insert(
                surface_id,
                ActiveToplevelResize {
                    interaction_id,
                    flow_sequence,
                    edges,
                    activated_at: Instant::now(),
                    superseded_by_move: false,
                },
            );
            self.resize_flow_metrics.preview_ownership_transfers = self
                .resize_flow_metrics
                .preview_ownership_transfers
                .saturating_add(1);
        }
        self.update_toplevel_visual_render_assignment(surface_id);
        self.advance_render_generation(RenderGenerationCause::WindowResize);
        self.resize_flow_debug_event(
            "preview_applied",
            surface_id,
            None,
            None,
            Some(flow_sequence),
            true,
            Some(WindowGeometry::new(placement, width, height)),
        );
        true
    }

    pub(in crate::compositor) fn update_toplevel_visual_render_assignment(
        &mut self,
        root_surface_id: u32,
    ) {
        self.update_toplevel_visual_render_assignment_with_root_commit(root_surface_id, None);
    }

    pub(in crate::compositor) fn update_toplevel_visual_render_assignment_after_root_commit(
        &mut self,
        root_surface_id: u32,
        commit_sequence: SurfaceCommitSequence,
    ) {
        if self
            .toplevel_visual_geometries
            .get(&root_surface_id)
            .is_some_and(|visual| visual.xdg_mode_transition_fence.is_some())
        {
            self.update_toplevel_visual_render_assignment_with_root_commit(
                root_surface_id,
                Some(commit_sequence),
            );
        }
    }

    pub(in crate::compositor) fn install_xdg_mode_transition_response_fence(
        &mut self,
        root_surface_id: u32,
        geometry: WindowGeometry,
        configure_serial: u32,
    ) {
        let visual = self
            .toplevel_visual_geometries
            .entry(root_surface_id)
            .or_insert(ToplevelVisualGeometry {
                placement: geometry.placement,
                width: geometry.width,
                height: geometry.height,
                active_resize: None,
                mode_transition: true,
                xdg_mode_transition_fence: None,
            });
        visual.mode_transition = true;
        visual.active_resize = None;
        visual.xdg_mode_transition_fence = Some(XdgModeTransitionResponseFence {
            configure_serial,
            ack_commit_sequence_floor: None,
        });
    }

    pub(in crate::compositor) fn materialize_pending_normal_restore_geometry(
        &mut self,
        root_surface_id: u32,
        geometry: WindowGeometry,
    ) {
        self.store_surface_placement(root_surface_id, geometry.placement);
        if let Some(surface) = self
            .renderable_surfaces
            .iter_mut()
            .find(|surface| surface.surface_id == root_surface_id)
        {
            surface.placement = geometry.placement;
        }
        if let Some(visual) = self.toplevel_visual_geometries.get_mut(&root_surface_id) {
            visual.placement = geometry.placement;
            visual.width = geometry.width;
            visual.height = geometry.height;
            visual.active_resize = None;
            visual.mode_transition = true;
        }
    }

    pub(in crate::compositor) fn update_toplevel_visual_render_assignment_with_root_commit(
        &mut self,
        root_surface_id: u32,
        root_commit_sequence: Option<SurfaceCommitSequence>,
    ) {
        let converged_mode_geometry = self
            .toplevel_visual_geometries
            .get(&root_surface_id)
            .copied()
            .filter(|visual| visual.mode_transition && visual.active_resize.is_none())
            .filter(|_| !self.pending_normal_restores.contains_key(&root_surface_id))
            .and_then(|visual| {
                let client_response_committed =
                    visual.xdg_mode_transition_fence.is_none_or(|fence| {
                        fence
                            .ack_commit_sequence_floor
                            .is_some_and(|ack_commit_floor| {
                                root_commit_sequence.is_some_and(|commit_sequence| {
                                    commit_sequence.get() > ack_commit_floor.get()
                                })
                            })
                    });
                self.current_root_window_geometry(root_surface_id)
                    .filter(|canonical| {
                        client_response_committed
                            && canonical.placement == visual.placement
                            && (visual.width == 0 || visual.width == canonical.width)
                            && (visual.height == 0 || visual.height == canonical.height)
                    })
                    .map(|_| visual)
            });
        if converged_mode_geometry.is_some() {
            self.toplevel_visual_geometries.remove(&root_surface_id);
        }
        let geometry = self
            .effective_xdg_window_geometry(root_surface_id)
            .map(|geometry| geometry.geometry);
        let authoritative = self.surface_placement(root_surface_id);
        // Animation handoff may retain a placement-only visual. Its geometry
        // must follow committed XDG state whenever no preview or mode transition
        // owns it; otherwise client-led resize leaves SSD and hit testing stale.
        // Retain the entry used by interactive moves, but synchronize placement
        // as well (e.g. a left-edge resize anchors the right edge).
        if self.xdg_surface_lifecycles.contains_key(&root_surface_id)
            && !self.active_toplevel_resizes.contains_key(&root_surface_id)
            && !self.pending_normal_restores.contains_key(&root_surface_id)
            && let Some(geometry) = geometry
            && let Some(visual) = self.toplevel_visual_geometries.get_mut(&root_surface_id)
            && visual.active_resize.is_none()
            && !visual.mode_transition
            && visual.xdg_mode_transition_fence.is_none()
        {
            visual.placement = authoritative;
            visual.width = geometry.width as u32;
            visual.height = geometry.height as u32;
        }
        let visual = self
            .toplevel_visual_geometries
            .get(&root_surface_id)
            .copied()
            .map(|visual| {
                (
                    visual.placement,
                    visual.width,
                    visual.height,
                    visual.active_resize,
                )
            })
            .or_else(|| {
                (authoritative.root_mode == RootPlacementMode::Absolute
                    || self.toplevel_surfaces.contains_key(&root_surface_id))
                .then(|| {
                    let surface = self
                        .renderable_surfaces
                        .iter()
                        .find(|surface| surface.surface_id == root_surface_id);
                    let size = if self.xdg_surface_lifecycles.contains_key(&root_surface_id) {
                        self.xdg_window_geometry_size(root_surface_id)
                    } else {
                        surface.map(|surface| (surface.width, surface.height))
                    };
                    let (width, height) = size.unwrap_or_default();
                    (authoritative, width, height, None)
                })
            });
        let Some((visual_placement, visual_width, visual_height, active_resize)) = visual else {
            for surface in &mut self.renderable_surfaces {
                if self.surface_topology.root_surface_id(surface.surface_id) == root_surface_id {
                    surface.render_placement = None;
                    surface.visual_clip = None;
                }
            }
            self.invalidate_surface_origin_cache();
            self.refresh_active_scene_surface_tree(root_surface_id);
            self.reconcile_surface_tree_output_memberships(root_surface_id);
            return;
        };
        let content_placement = active_resize.and(geometry).and_then(|geometry| {
            self.stalled_resize_content_placement(
                root_surface_id,
                WindowGeometry::new(visual_placement, visual_width, visual_height),
                geometry,
            )
        });
        let root_render_placement =
            derive_root_render_placement(content_placement.unwrap_or(visual_placement), geometry);
        if crate::compositor::state::roles::surface_tree_debug_enabled() {
            let window_geometry = geometry.map_or_else(
                || "none".to_string(),
                |geometry| {
                    format!(
                        "{},{},{},{}",
                        geometry.x, geometry.y, geometry.width, geometry.height
                    )
                },
            );
            eprintln!(
                "event=xdg_root_render_assignment root={} frame={},{} window_geometry={} render_placement={},{}",
                root_surface_id,
                visual_placement.local_x,
                visual_placement.local_y,
                window_geometry,
                root_render_placement.local_x,
                root_render_placement.local_y,
            );
        }
        let clip = render::SurfaceTargetRect::new(
            visual_placement.local_x,
            visual_placement.local_y,
            visual_width,
            visual_height,
        );
        // A mode-transition visual can have no usable aperture before the
        // first matching client configure, while its frame origin is valid.
        let has_visual_frame = visual_width > 0 && visual_height > 0;
        let content_pending = self
            .pending_xwayland_visual_content
            .contains(&root_surface_id);
        let root_surface_info = self
            .renderable_surfaces
            .iter()
            .find(|surface| surface.surface_id == root_surface_id)
            .map(RenderableSurface::buffer_size);
        let visual_clip =
            (has_visual_frame && (active_resize.is_some() || content_pending)).then(|| {
                if active_resize.is_some()
                    && let (Some(geometry), Some(root_buffer)) = (geometry, root_surface_info)
                {
                    // The aperture is resolved in the root render-placement
                    // coordinate space. `surface_render_space_assignments` adds
                    // the committed surface origin exactly once when it maps the
                    // aperture to output coordinates.
                    match content_placement {
                        Some(content) => resolve_root_visual_aperture_for_stalled_client(
                            root_buffer,
                            geometry,
                            (content.local_x, content.local_y),
                            clip,
                        ),
                        None => {
                            resolve_root_visual_aperture_for_preview(root_buffer, geometry, clip)
                        }
                    }
                } else {
                    SurfaceVisualAperture::logical_only(clip)
                }
            });
        for surface in &mut self.renderable_surfaces {
            if self.surface_topology.root_surface_id(surface.surface_id) != root_surface_id {
                continue;
            }
            if surface.surface_id == root_surface_id {
                if has_visual_frame {
                    surface.visual_clip = visual_clip.clone();
                }
                surface.render_placement = Some(root_render_placement);
            } else {
                surface.visual_clip = None;
            }
        }
        self.invalidate_surface_origin_cache();
        self.refresh_active_scene_surface_tree(root_surface_id);
        self.reconcile_surface_tree_output_memberships(root_surface_id);
    }

    /// The origin of a window's frame given that of its root surface. They
    /// differ only while a stalled client's content is held at the edges the
    /// pointer does not drag.
    pub(in crate::compositor) fn window_frame_origin(
        &self,
        root_surface_id: u32,
        root_origin: (i32, i32),
    ) -> (i32, i32) {
        if self.active_toplevel_resizes.is_empty() {
            return root_origin;
        }
        let Some((frame, content)) = self
            .toplevel_visual_geometries
            .get(&root_surface_id)
            .filter(|visual| visual.active_resize.is_some())
            .map(|visual| visual.window_geometry())
            .zip(self.effective_xdg_window_geometry(root_surface_id))
            .and_then(|(frame, committed)| {
                self.stalled_resize_content_placement(root_surface_id, frame, committed.geometry)
                    .map(|content| (frame.placement, content))
            })
        else {
            return root_origin;
        };
        (
            root_origin
                .0
                .saturating_sub(content.local_x.saturating_sub(frame.local_x)),
            root_origin
                .1
                .saturating_sub(content.local_y.saturating_sub(frame.local_y)),
        )
    }

    /// Where the committed content of a stalled client-led resize sits inside
    /// the preview `frame`: against the edges the pointer does not drag, which
    /// is where the client's own commits put it. Neither the takeover nor a
    /// late commit moves it then. None for the plain preview, whose content
    /// follows the frame's origin.
    fn stalled_resize_content_placement(
        &self,
        root_surface_id: u32,
        frame: WindowGeometry,
        committed: XdgWindowGeometry,
    ) -> Option<SurfacePlacement> {
        let active = self.active_toplevel_resizes.get(&root_surface_id)?;
        if !self.resize_is_client_led_by_policy(root_surface_id) {
            return None;
        }
        let offset = |frame: u32, committed: i32| {
            i32::try_from(frame)
                .unwrap_or(i32::MAX)
                .saturating_sub(committed)
        };
        let mut placement = frame.placement;
        if active.edges.left {
            placement.local_x = placement
                .local_x
                .saturating_add(offset(frame.width, committed.width));
        }
        if active.edges.top {
            placement.local_y = placement
                .local_y
                .saturating_add(offset(frame.height, committed.height));
        }
        Some(placement)
    }

    pub(in crate::compositor) fn install_toplevel_visual_geometry(
        &mut self,
        root_surface_id: u32,
        geometry: WindowGeometry,
    ) {
        self.install_toplevel_visual_geometry_with_transition(
            root_surface_id,
            geometry,
            VisualGeometryTransition::Immediate,
        );
    }

    pub(in crate::compositor) fn install_toplevel_visual_geometry_with_transition(
        &mut self,
        root_surface_id: u32,
        geometry: WindowGeometry,
        transition: VisualGeometryTransition,
    ) {
        self.install_toplevel_visual_geometry_with_response_fence(
            root_surface_id,
            geometry,
            transition,
            None,
        );
    }

    pub(in crate::compositor) fn install_xdg_mode_transition_visual_geometry(
        &mut self,
        root_surface_id: u32,
        geometry: WindowGeometry,
        transition: VisualGeometryTransition,
        configure_serial: Option<u32>,
    ) {
        let xdg_mode_transition_fence =
            configure_serial.map(|configure_serial| XdgModeTransitionResponseFence {
                configure_serial,
                ack_commit_sequence_floor: None,
            });
        self.install_toplevel_visual_geometry_with_response_fence(
            root_surface_id,
            geometry,
            transition,
            xdg_mode_transition_fence,
        );
    }

    fn install_toplevel_visual_geometry_with_response_fence(
        &mut self,
        root_surface_id: u32,
        geometry: WindowGeometry,
        transition: VisualGeometryTransition,
        xdg_mode_transition_fence: Option<XdgModeTransitionResponseFence>,
    ) {
        let target_cleared = self
            .renderable_surfaces
            .iter_mut()
            .find(|surface| surface.surface_id == root_surface_id)
            .and_then(|surface| surface.render_target_size.take())
            .is_some();
        let visual = ToplevelVisualGeometry {
            placement: geometry.placement,
            width: geometry.width,
            height: geometry.height,
            active_resize: None,
            mode_transition: true,
            xdg_mode_transition_fence,
        };
        let changed = self
            .toplevel_visual_geometries
            .insert(root_surface_id, visual)
            != Some(visual);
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
                }
            }
        }
    }

    pub(in crate::compositor) fn clear_toplevel_visual_render_assignment(
        &mut self,
        root_surface_id: u32,
    ) {
        for surface in &mut self.renderable_surfaces {
            if self.surface_topology.root_surface_id(surface.surface_id) == root_surface_id {
                surface.render_placement = None;
                surface.visual_clip = None;
            }
        }
        self.invalidate_surface_origin_cache();
        self.refresh_active_scene_surface_tree(root_surface_id);
    }

    pub(in crate::compositor) fn flush_pending_resize_configure(&mut self) -> bool {
        let mut sent = false;
        loop {
            let surface_ids = self
                .resize_configure_flows
                .iter()
                .filter_map(|(surface_id, flow)| flow.has_sendable().then_some(*surface_id))
                .collect::<Vec<_>>();
            if surface_ids.is_empty() {
                break;
            }
            let mut sent_this_round = false;
            for surface_id in surface_ids {
                let desired = self
                    .resize_configure_flows
                    .get_mut(&surface_id)
                    .and_then(ResizeConfigureFlow::take_sendable);
                if let Some(desired) = desired {
                    let configured = self.send_resize_configure(desired);
                    sent |= configured;
                    sent_this_round |= configured;
                }
            }
            if !sent_this_round {
                break;
            }
        }
        sent
    }

    /// Without a preview the visual is the client's last commit, which can
    /// trail the pointer by several configures. The final configure has to
    /// carry the pointer's last target instead: the one the lead timer still
    /// holds, else the newest one sent.
    fn client_led_resize_end_target(
        &mut self,
        surface_id: u32,
        edges: ResizeEdges,
        interaction_id: ResizeInteractionId,
    ) -> Option<PendingResizeConfigure> {
        if self.active_toplevel_resizes.contains_key(&surface_id) {
            return None;
        }
        let pointer_target = self
            .resize_configure_lead
            .target
            .take_if(|target| target.surface_id == surface_id)
            .map(|target| self.clamp_resize_geometry(surface_id, target.geometry, target.edges));
        let geometry = pointer_target.or_else(|| {
            let (sent, sent_interaction) = self
                .resize_configure_flows
                .get(&surface_id)?
                .latest_sent_target()?;
            (sent_interaction == interaction_id)
                .then(|| WindowGeometry::new(sent.placement, sent.width, sent.height))
        })?;
        Some(PendingResizeConfigure {
            surface_id,
            width: geometry.width,
            height: geometry.height,
            placement: geometry.placement,
            edges,
            resizing: false,
            interaction_id,
        })
    }

    pub(in crate::compositor) fn send_resize_end_configure(
        &mut self,
        surface_id: u32,
        edges: ResizeEdges,
        interaction_id: ResizeInteractionId,
    ) -> bool {
        let Some(window_id) = self.window_id_for_surface(surface_id) else {
            return false;
        };
        if !self.toplevel_surfaces.contains_key(&surface_id) {
            let Some(geometry) = self
                .current_visual_root_window_geometry(surface_id)
                .or_else(|| self.current_root_window_geometry(surface_id))
            else {
                return false;
            };
            self.queue_backend_finalize_resize(
                window_id,
                geometry,
                self.window(window_id)
                    .map(|window| window.state.mode())
                    .unwrap_or(ToplevelMode::Normal),
            );
            return true;
        }
        let desired = self
            .resize_configure_flows
            .get(&surface_id)
            .and_then(ResizeConfigureFlow::latest_desired)
            .filter(|pending| pending.interaction_id == interaction_id)
            .map(|pending| PendingResizeConfigure {
                resizing: false,
                ..pending
            })
            .or_else(|| self.client_led_resize_end_target(surface_id, edges, interaction_id))
            .or_else(|| {
                self.current_visual_root_window_geometry(surface_id)
                    .map(|geometry| PendingResizeConfigure {
                        surface_id,
                        width: geometry.width,
                        height: geometry.height,
                        placement: geometry.placement,
                        edges,
                        resizing: false,
                        interaction_id,
                    })
            });
        let Some(desired) = desired else {
            return false;
        };
        self.resize_flow_metrics.configures_requested = self
            .resize_flow_metrics
            .configures_requested
            .saturating_add(1);
        let queued = self
            .resize_configure_flows
            .entry(surface_id)
            .or_default()
            .queue_final(desired);
        self.update_resize_retained_configure_peak(surface_id);
        if queued {
            self.resize_flow_debug_event(
                "final_queued",
                surface_id,
                None,
                None,
                None,
                false,
                Some(WindowGeometry::new(
                    desired.placement,
                    desired.width,
                    desired.height,
                )),
            );
        }
        if compositor_debug_surface_logging_enabled() {
            eprintln!(
                "oblivion-one compositor: resize_flow surface={surface_id} decision=coalesced queued_serial=not-sent queued_size={}x{} final_pending=true preview_active={}",
                desired.width,
                desired.height,
                self.active_toplevel_resizes.contains_key(&surface_id),
            );
        }
        self.flush_pending_resize_configure()
    }

    pub(in crate::compositor) fn pending_resize_configure_is_flushable(&self) -> bool {
        self.resize_configure_flows
            .values()
            .any(ResizeConfigureFlow::has_sendable)
    }

    pub(in crate::compositor) fn send_resize_configure(
        &mut self,
        desired: PendingResizeConfigure,
    ) -> bool {
        let surface_id = desired.surface_id;
        let geometry = self.clamp_resize_geometry(
            surface_id,
            WindowGeometry::new(desired.placement, desired.width, desired.height),
            desired.edges,
        );
        let width = geometry.width;
        let height = geometry.height;
        let placement = geometry.placement;
        let resizing_states = [xdg_toplevel::State::Resizing];
        let states = if desired.resizing {
            &resizing_states[..]
        } else {
            &[][..]
        };
        let Some(serial) = self.send_configure_root_window_to(
            surface_id,
            ToplevelConfigureSize::Suggested { width, height },
            states,
        ) else {
            return false;
        };
        let resize = PendingResizeConfigure {
            surface_id,
            width: width.max(MIN_WINDOW_WIDTH),
            height: height.max(MIN_WINDOW_HEIGHT),
            placement,
            edges: desired.edges,
            resizing: desired.resizing,
            interaction_id: desired.interaction_id,
        };
        self.next_resize_configure_sequence = self.next_resize_configure_sequence.saturating_add(1);
        let sequence = self.next_resize_configure_sequence;
        self.resize_configure_flows
            .entry(surface_id)
            .or_default()
            .mark_sent(resize, serial, sequence);
        self.update_resize_retained_configure_peak(surface_id);
        if !resize.resizing {
            self.resize_flow_metrics.final_configures_sent = self
                .resize_flow_metrics
                .final_configures_sent
                .saturating_add(1);
        }
        self.resize_flow_metrics.configures_sent =
            self.resize_flow_metrics.configures_sent.saturating_add(1);
        self.resize_flow_metrics.max_in_flight_configures =
            self.resize_flow_metrics.max_in_flight_configures.max(
                self.resize_configure_flows
                    .get(&surface_id)
                    .map_or(0, ResizeConfigureFlow::in_flight_configure_count),
            );
        self.resize_flow_debug_event(
            if resize.resizing {
                "configure_sent"
            } else {
                "final_sent"
            },
            surface_id,
            None,
            Some(serial),
            Some(sequence),
            resize.resizing,
            Some(WindowGeometry::new(placement, width, height)),
        );
        if compositor_debug_surface_logging_enabled() {
            eprintln!(
                "oblivion-one compositor: resize_flow surface={surface_id} decision=sent serial={serial} sequence={sequence} size={}x{} placement={},{} edges={:?} resizing={} in_flight_serial={serial}",
                resize.width,
                resize.height,
                resize.placement.local_x,
                resize.placement.local_y,
                resize.edges,
                resize.resizing,
            );
        }
        true
    }

    #[cfg(test)]
    pub(in crate::compositor) fn finalize_x11_resize(
        &mut self,
        handle: crate::xwayland::X11WindowHandle,
    ) -> bool {
        self.finalize_x11_resize_with_geometry(handle, None)
    }

    #[cfg(test)]
    pub(in crate::compositor) fn finalize_x11_resize_with_geometry(
        &mut self,
        handle: crate::xwayland::X11WindowHandle,
        presented_geometry: Option<crate::xwayland::xwm::X11Geometry>,
    ) -> bool {
        let Some(window_id) = self.window_id_for_x11_handle(handle) else {
            return false;
        };
        let Some(surface_id) = self.window(window_id).map(|window| window.root_surface_id) else {
            return false;
        };
        let Some(active) = self.active_toplevel_resizes.get(&surface_id).copied() else {
            return false;
        };
        let Some(visual) = self.toplevel_visual_geometries.get(&surface_id).copied() else {
            self.active_toplevel_resizes.remove(&surface_id);
            return true;
        };
        // A completion event identifies content, not pointer ownership.  If a
        // newer resize has already replaced the interaction ID, this event is
        // for an older content epoch and must not retire the newer preview.
        if visual.active_resize != Some(active.interaction_id) {
            return false;
        }
        if let Some(presented_geometry) = presented_geometry
            && (visual.width != presented_geometry.width
                || visual.height != presented_geometry.height)
        {
            // The XWM event belongs to an older content transaction.  A
            // newer pointer-owned resize has changed the expected content
            // size, so that completion cannot retire the newer preview.
            return false;
        }
        if presented_geometry.is_some_and(|_| {
            self.window_interaction.as_ref().is_some_and(|interaction| {
                interaction.root_surface_id == surface_id
                    && matches!(interaction.kind, WindowInteractionKind::Resize(_))
            })
        }) {
            // A newer pointer-owned resize is still active.  Its visual
            // geometry is a newer epoch than this presentation event.
            return false;
        }
        self.active_toplevel_resizes.remove(&surface_id);
        let placement = visual.placement;
        if let Some(visual) = self.toplevel_visual_geometries.get_mut(&surface_id) {
            visual.active_resize = None;
        }
        self.set_surface_placement_with_cause(
            surface_id,
            placement,
            RenderGenerationCause::WindowResize,
        );
        self.update_pending_xwayland_visual_content(surface_id);
        self.update_toplevel_visual_render_assignment(surface_id);
        true
    }

    pub(in crate::compositor) fn x11_resize_active(
        &self,
        handle: crate::xwayland::X11WindowHandle,
    ) -> bool {
        self.window_id_for_x11_handle(handle)
            .and_then(|window_id| self.window(window_id))
            .is_some_and(|window| {
                self.active_toplevel_resizes
                    .contains_key(&window.root_surface_id)
            })
    }

    pub(in crate::compositor) fn x11_resize_interaction_epoch(
        &self,
        handle: crate::xwayland::X11WindowHandle,
    ) -> Option<u64> {
        let root_surface_id = self
            .window_id_for_x11_handle(handle)
            .and_then(|window_id| self.window(window_id))
            .map(|window| window.root_surface_id)?;
        let active = self.active_toplevel_resizes.get(&root_surface_id)?;
        let visual = self.toplevel_visual_geometries.get(&root_surface_id)?;
        (visual.active_resize == Some(active.interaction_id)).then_some(active.interaction_id.get())
    }

    pub(in crate::compositor) fn x11_resize_interaction_active(
        &self,
        handle: crate::xwayland::X11WindowHandle,
    ) -> bool {
        let Some(root_surface_id) = self
            .window_id_for_x11_handle(handle)
            .and_then(|window_id| self.window(window_id))
            .map(|window| window.root_surface_id)
        else {
            return false;
        };
        self.window_interaction
            .is_some_and(|interaction| interaction.root_surface_id == root_surface_id)
    }

    pub(in crate::compositor) fn finalize_x11_resize_for_epoch(
        &mut self,
        handle: crate::xwayland::X11WindowHandle,
        presented_geometry: crate::xwayland::xwm::X11Geometry,
        resize_epoch: Option<u64>,
    ) -> bool {
        let Some(resize_epoch) = resize_epoch else {
            return false;
        };
        let Some((surface_id, active, visual)) = self.x11_resize_state(handle) else {
            return false;
        };
        if active.interaction_id.get() != resize_epoch
            || visual.active_resize != Some(active.interaction_id)
            || self.x11_resize_interaction_active(handle)
        {
            return false;
        }
        if active.superseded_by_move {
            self.retire_x11_resize_preview(surface_id, visual);
            resize_debug_log(|| {
                format!(
                    "event=xwayland_resize_final_retired xid={} resize_epoch={} promoted=false reason=superseded_by_move",
                    handle.xid(),
                    resize_epoch,
                )
            });
            return false;
        }
        if !x11_geometry_matches_visual(presented_geometry, visual.window_geometry())
            || !self.promote_x11_resize_geometry(handle, presented_geometry, resize_epoch)
        {
            return false;
        }
        self.retire_x11_resize_preview(surface_id, visual);
        resize_debug_log(|| {
            format!(
                "event=xwayland_resize_final_retired xid={} resize_epoch={} promoted=true reason=final_content_epoch",
                handle.xid(),
                resize_epoch,
            )
        });
        true
    }

    pub(in crate::compositor) fn finalize_x11_resize_timeout_for_epoch(
        &mut self,
        handle: crate::xwayland::X11WindowHandle,
        fallback_geometry: Option<crate::xwayland::xwm::X11Geometry>,
        resize_epoch: Option<u64>,
        local_resize_followup_pending: bool,
    ) -> bool {
        let Some(resize_epoch) = resize_epoch else {
            return false;
        };
        let Some((surface_id, active, visual)) = self.x11_resize_state(handle) else {
            return false;
        };
        if active.interaction_id.get() != resize_epoch
            || visual.active_resize != Some(active.interaction_id)
        {
            return false;
        }
        let promoted = if active.superseded_by_move {
            false
        } else if let Some(fallback_geometry) = fallback_geometry {
            self.promote_x11_resize_geometry(handle, fallback_geometry, resize_epoch)
        } else {
            false
        };
        if self.x11_resize_interaction_active(handle) {
            return promoted;
        }
        if local_resize_followup_pending && !active.superseded_by_move {
            // A queued local final keeps an ordinary resize epoch alive so
            // that its strict finalization can still be translated. A move
            // has superseded that final, so retire the old context and let
            // the queued move fall back to ConfigureFrame.
            return promoted;
        }
        if fallback_geometry.is_some() && !active.superseded_by_move && !promoted {
            return false;
        }
        if fallback_geometry.is_none() && !active.superseded_by_move {
            let canonical = self
                .window_id_for_x11_handle(handle)
                .and_then(|window_id| self.window(window_id))
                .and_then(|window| window.x11_geometry)
                .map(|geometry| geometry.frame);
            if let Some(canonical) = canonical {
                self.retire_x11_resize_preview_to_geometry(surface_id, canonical);
                resize_debug_log(|| {
                    format!(
                        "event=xwayland_resize_final_retired xid={} resize_epoch={} promoted=false reason=timeout_without_fallback_reverted_to_canonical",
                        handle.xid(),
                        resize_epoch,
                    )
                });
                return true;
            }
        }
        if promoted {
            let canonical = self
                .window_id_for_x11_handle(handle)
                .and_then(|window_id| self.window(window_id))
                .and_then(|window| window.x11_geometry)
                .map(|geometry| geometry.frame);
            if let Some(canonical) = canonical {
                self.retire_x11_resize_preview_to_geometry(surface_id, canonical);
            } else {
                self.retire_x11_resize_preview(surface_id, visual);
            }
        } else {
            self.retire_x11_resize_preview(surface_id, visual);
        }
        resize_debug_log(|| {
            format!(
                "event=xwayland_resize_final_retired xid={} resize_epoch={} promoted={} reason=timeout_fallback",
                handle.xid(),
                resize_epoch,
                promoted,
            )
        });
        true
    }

    fn x11_resize_state(
        &self,
        handle: crate::xwayland::X11WindowHandle,
    ) -> Option<(u32, ActiveToplevelResize, ToplevelVisualGeometry)> {
        let surface_id = self
            .window_id_for_x11_handle(handle)
            .and_then(|window_id| self.window(window_id))
            .map(|window| window.root_surface_id)?;
        let active = self.active_toplevel_resizes.get(&surface_id).copied()?;
        let visual = self.toplevel_visual_geometries.get(&surface_id).copied()?;
        Some((surface_id, active, visual))
    }

    fn retire_x11_resize_preview(&mut self, surface_id: u32, visual: ToplevelVisualGeometry) {
        self.retire_x11_resize_preview_to_geometry(surface_id, visual.window_geometry());
    }

    fn retire_x11_resize_preview_to_geometry(&mut self, surface_id: u32, geometry: WindowGeometry) {
        self.active_toplevel_resizes.remove(&surface_id);
        if let Some(visual) = self.toplevel_visual_geometries.get_mut(&surface_id) {
            visual.placement = geometry.placement;
            visual.width = geometry.width;
            visual.height = geometry.height;
            visual.active_resize = None;
        }
        self.set_surface_placement_with_cause(
            surface_id,
            geometry.placement,
            RenderGenerationCause::WindowResize,
        );
        self.update_pending_xwayland_visual_content(surface_id);
        self.update_toplevel_visual_render_assignment(surface_id);
    }
}

fn x11_geometry_matches_visual(
    geometry: crate::xwayland::xwm::X11Geometry,
    visual: WindowGeometry,
) -> bool {
    geometry.x == visual.placement.local_x
        && geometry.y == visual.placement.local_y
        && geometry.width == visual.width
        && geometry.height == visual.height
}

pub(crate) fn derive_root_render_placement(
    frame: SurfacePlacement,
    committed_geometry: Option<XdgWindowGeometry>,
) -> SurfacePlacement {
    let Some(committed_geometry) = committed_geometry else {
        return frame;
    };
    SurfacePlacement {
        parent_surface_id: None,
        local_x: frame.local_x.saturating_sub(committed_geometry.x),
        local_y: frame.local_y.saturating_sub(committed_geometry.y),
        root_mode: frame.root_mode,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WindowVisualExtents {
    pub(crate) left: u32,
    pub(crate) top: u32,
    pub(crate) right: u32,
    pub(crate) bottom: u32,
}

impl WindowVisualExtents {
    pub(crate) fn from_root_buffer_and_window_geometry(
        root_buffer: BufferSize,
        geometry: XdgWindowGeometry,
    ) -> Self {
        let buffer_right = i64::from(root_buffer.width);
        let buffer_bottom = i64::from(root_buffer.height);
        let geometry_right = i64::from(geometry.x).saturating_add(i64::from(geometry.width));
        let geometry_bottom = i64::from(geometry.y).saturating_add(i64::from(geometry.height));
        Self {
            left: non_negative_extent(i64::from(geometry.x)),
            top: non_negative_extent(i64::from(geometry.y)),
            right: non_negative_extent(buffer_right.saturating_sub(geometry_right)),
            bottom: non_negative_extent(buffer_bottom.saturating_sub(geometry_bottom)),
        }
    }
}

fn non_negative_extent(value: i64) -> u32 {
    u32::try_from(value.max(0)).unwrap_or(u32::MAX)
}

pub(crate) fn resolve_root_visual_aperture_for_preview(
    root_buffer: BufferSize,
    committed_geometry: XdgWindowGeometry,
    logical_target: SurfaceTargetRect,
) -> SurfaceVisualAperture {
    resolve_root_visual_aperture_at(
        root_buffer,
        committed_geometry,
        (logical_target.x(), logical_target.y()),
        logical_target,
    )
}

/// Covers the corner radius and the outline of the common toolkits.
const CLIENT_CORNER_EXTENT: u32 = 18;
const CLIENT_OUTLINE_EXTENT: u32 = 2;

/// The aperture of a preview whose content sits at `content_origin` instead of
/// the frame's origin. The client's shadow is kept only as far out from the
/// frame as it was drawn, so a frame smaller than the content does not leave
/// it hanging where the edge used to be. A frame larger than the content is
/// filled up with the content's edge pixels.
fn resolve_root_visual_aperture_for_stalled_client(
    root_buffer: BufferSize,
    committed_geometry: XdgWindowGeometry,
    content_origin: (i32, i32),
    logical_target: SurfaceTargetRect,
) -> SurfaceVisualAperture {
    let extents =
        WindowVisualExtents::from_root_buffer_and_window_geometry(root_buffer, committed_geometry);
    let signed = |extent: u32| i32::try_from(extent).unwrap_or(i32::MAX);
    let extent_bounds = SurfaceTargetRect::new(
        logical_target.x().saturating_sub(signed(extents.left)),
        logical_target.y().saturating_sub(signed(extents.top)),
        logical_target
            .width()
            .saturating_add(extents.left)
            .saturating_add(extents.right),
        logical_target
            .height()
            .saturating_add(extents.top)
            .saturating_add(extents.bottom),
    );
    let aperture = resolve_root_visual_aperture_at(
        root_buffer,
        committed_geometry,
        content_origin,
        logical_target,
    )
    .with_extents_within(extent_bounds);
    // A root smaller than its window leaves the edges to subsurfaces.
    let covers = |start: i32, size: i32, buffer: u32| {
        start >= 0 && i64::from(start) + i64::from(size) <= i64::from(buffer)
    };
    if !covers(
        committed_geometry.x,
        committed_geometry.width,
        root_buffer.width,
    ) || !covers(
        committed_geometry.y,
        committed_geometry.height,
        root_buffer.height,
    ) {
        return aperture;
    }
    // A client that draws its own shadow also rounds and outlines its edges.
    if extents.left > 0 || extents.top > 0 {
        aperture.with_edge_fill(CLIENT_CORNER_EXTENT, CLIENT_OUTLINE_EXTENT)
    } else {
        aperture.with_edge_fill(0, 0)
    }
}

fn resolve_root_visual_aperture_at(
    root_buffer: BufferSize,
    committed_geometry: XdgWindowGeometry,
    content_origin: (i32, i32),
    logical_target: SurfaceTargetRect,
) -> SurfaceVisualAperture {
    let extents =
        WindowVisualExtents::from_root_buffer_and_window_geometry(root_buffer, committed_geometry);
    let root_origin = (
        content_origin.0.saturating_sub(committed_geometry.x),
        content_origin.1.saturating_sub(committed_geometry.y),
    );
    SurfaceVisualAperture::for_root_window_preview(
        root_origin,
        root_buffer,
        (extents.left, extents.top, extents.right, extents.bottom),
        logical_target,
    )
}

#[cfg(test)]
mod task_3_red_tests {
    use super::*;

    #[test]
    fn root_render_placement_is_frame_origin_minus_committed_window_geometry() {
        assert_eq!(
            derive_root_render_placement(
                SurfacePlacement::absolute_root_at(100, 100),
                Some(XdgWindowGeometry::new(16, 10, 1000, 700)),
            ),
            SurfacePlacement::absolute_root_at(84, 90),
        );
    }

    #[test]
    fn root_render_placement_derivation_is_deterministic_across_repeated_calculations() {
        let frame = SurfacePlacement::absolute_root_at(100, 100);
        let committed_geometry = Some(XdgWindowGeometry::new(16, 10, 1000, 700));
        let expected = SurfacePlacement::absolute_root_at(84, 90);

        for cycle in 0..100 {
            assert_eq!(
                derive_root_render_placement(frame, committed_geometry),
                expected,
                "derived root placement changed during cycle {cycle}"
            );
        }

        assert_eq!(
            derive_root_render_placement(
                SurfacePlacement::absolute_root_at(120, 130),
                committed_geometry,
            ),
            SurfacePlacement::absolute_root_at(104, 120),
        );
    }

    #[test]
    fn window_visual_extents_use_signed_root_and_xdg_rectangles() {
        let root_buffer = BufferSize::new(332, 242).expect("test root buffer");

        assert_eq!(
            WindowVisualExtents::from_root_buffer_and_window_geometry(
                root_buffer,
                XdgWindowGeometry::new(16, 10, 300, 200),
            ),
            WindowVisualExtents {
                left: 16,
                top: 10,
                right: 16,
                bottom: 32,
            }
        );
        assert_eq!(
            WindowVisualExtents::from_root_buffer_and_window_geometry(
                root_buffer,
                XdgWindowGeometry::new(-12, -8, 300, 200),
            ),
            WindowVisualExtents {
                left: 0,
                top: 0,
                right: 44,
                bottom: 50,
            }
        );
        assert_eq!(
            WindowVisualExtents::from_root_buffer_and_window_geometry(
                root_buffer,
                XdgWindowGeometry::new(40, 20, 360, 260),
            ),
            WindowVisualExtents {
                left: 40,
                top: 20,
                right: 0,
                bottom: 0,
            }
        );
    }

    #[test]
    fn window_visual_extents_clamp_extreme_signed_offsets_without_underflow() {
        let extents = WindowVisualExtents::from_root_buffer_and_window_geometry(
            BufferSize::new(332, 242).expect("test root buffer"),
            XdgWindowGeometry::new(i32::MIN, i32::MIN, i32::MAX, i32::MAX),
        );

        assert_eq!(extents.left, 0);
        assert_eq!(extents.top, 0);
        assert_eq!(extents.right, 333);
        assert_eq!(extents.bottom, 243);
    }

    #[test]
    fn left_edge_preview_preserves_root_extent_and_bounds_logical_content() {
        let aperture = resolve_root_visual_aperture_for_preview(
            BufferSize::new(332, 242).expect("test root buffer"),
            XdgWindowGeometry::new(16, 10, 300, 200),
            SurfaceTargetRect::new(160, 150, 340, 200),
        );

        assert_eq!(
            aperture.logical_target(),
            SurfaceTargetRect::new(160, 150, 340, 200)
        );
        assert_eq!(
            aperture.committed_content_target(),
            Some(SurfaceTargetRect::new(160, 150, 300, 200))
        );
        assert!(
            aperture
                .committed_extent_regions()
                .contains(&SurfaceTargetRect::new(144, 140, 332, 10))
        );
        assert!(
            aperture
                .committed_extent_regions()
                .contains(&SurfaceTargetRect::new(144, 350, 332, 32))
        );
        assert!(
            aperture
                .committed_extent_regions()
                .contains(&SurfaceTargetRect::new(144, 150, 16, 200))
        );
        assert!(
            aperture
                .committed_extent_regions()
                .iter()
                .all(|strip| !strip.intersects(aperture.logical_target()))
        );
    }

    #[test]
    fn top_edge_preview_preserves_top_extent_and_anchor() {
        let aperture = resolve_root_visual_aperture_for_preview(
            BufferSize::new(332, 242).expect("test root buffer"),
            XdgWindowGeometry::new(-12, 10, 300, 200),
            SurfaceTargetRect::new(120, 100, 300, 250),
        );

        assert_eq!(
            aperture.logical_target(),
            SurfaceTargetRect::new(120, 100, 300, 250)
        );
        assert_eq!(
            aperture.committed_content_target(),
            Some(SurfaceTargetRect::new(132, 100, 288, 200))
        );
        assert!(
            aperture
                .committed_extent_regions()
                .iter()
                .any(|strip| strip.y() < 100)
        );
        assert!(
            aperture
                .committed_extent_regions()
                .iter()
                .all(|strip| !strip.intersects(aperture.logical_target()))
        );
    }

    #[test]
    fn top_left_preview_preserves_both_extent_axes_and_resize_anchor() {
        let aperture = resolve_root_visual_aperture_for_preview(
            BufferSize::new(332, 242).expect("test root buffer"),
            XdgWindowGeometry::new(16, 10, 300, 200),
            SurfaceTargetRect::new(140, 120, 260, 170),
        );

        assert_eq!(
            aperture.logical_target(),
            SurfaceTargetRect::new(140, 120, 260, 170)
        );
        assert!(
            aperture
                .committed_extent_regions()
                .iter()
                .any(|strip| strip.x() < 140)
        );
        assert!(
            aperture
                .committed_extent_regions()
                .iter()
                .any(|strip| strip.y() < 120)
        );
        assert!(
            aperture
                .committed_extent_regions()
                .iter()
                .all(|strip| !strip.intersects(aperture.logical_target()))
        );
    }

    #[test]
    fn right_and_bottom_edge_previews_keep_extent_regions_bounded() {
        let aperture = resolve_root_visual_aperture_for_preview(
            BufferSize::new(332, 242).expect("test root buffer"),
            XdgWindowGeometry::new(16, 10, 300, 200),
            SurfaceTargetRect::new(100, 80, 300, 200),
        );

        assert_eq!(
            aperture.committed_content_target(),
            Some(SurfaceTargetRect::new(100, 80, 300, 200))
        );
        assert!(aperture.committed_extent_regions().iter().any(|strip| {
            strip.x()
                >= aperture
                    .logical_target()
                    .x()
                    .saturating_add(i32::try_from(aperture.logical_target().width()).unwrap())
        }));
        assert!(aperture.committed_extent_regions().iter().any(|strip| {
            strip.y()
                >= aperture
                    .logical_target()
                    .y()
                    .saturating_add(i32::try_from(aperture.logical_target().height()).unwrap())
        }));
        assert!(
            aperture
                .committed_extent_regions()
                .iter()
                .all(|strip| !strip.intersects(aperture.logical_target()))
        );
    }

    #[test]
    fn all_corner_grow_and_shrink_previews_keep_anchor_and_clip_stale_content() {
        let root_buffer = BufferSize::new(332, 242).expect("test root buffer");
        let geometry = XdgWindowGeometry::new(16, 10, 300, 200);
        let grown = resolve_root_visual_aperture_for_preview(
            root_buffer,
            geometry,
            SurfaceTargetRect::new(100, 80, 400, 300),
        );
        let shrunk = resolve_root_visual_aperture_for_preview(
            root_buffer,
            geometry,
            SurfaceTargetRect::new(100, 80, 220, 140),
        );

        assert_eq!(
            grown.logical_target(),
            SurfaceTargetRect::new(100, 80, 400, 300)
        );
        assert_eq!(
            grown.committed_content_target(),
            Some(SurfaceTargetRect::new(100, 80, 300, 200))
        );
        assert_eq!(
            shrunk.logical_target(),
            SurfaceTargetRect::new(100, 80, 220, 140)
        );
        assert_eq!(
            shrunk.committed_content_target(),
            Some(SurfaceTargetRect::new(100, 80, 220, 140))
        );
        for aperture in [&grown, &shrunk] {
            assert!(
                aperture
                    .committed_extent_regions()
                    .iter()
                    .all(|strip| !strip.intersects(aperture.logical_target()))
            );
        }
        assert!(shrunk.committed_extent_regions().iter().any(|strip| {
            strip.x()
                >= shrunk
                    .logical_target()
                    .x()
                    .saturating_add(i32::try_from(shrunk.logical_target().width()).unwrap())
        }));
        assert!(shrunk.committed_extent_regions().iter().any(|strip| {
            strip.y()
                >= shrunk
                    .logical_target()
                    .y()
                    .saturating_add(i32::try_from(shrunk.logical_target().height()).unwrap())
        }));
    }

    #[test]
    fn m7_a_csd_extents_survive_one_hundred_edge_and_corner_resize_cycles() {
        let root_buffer = BufferSize::new(332, 242).expect("test root buffer");
        let cases = [
            (
                XdgWindowGeometry::new(16, 10, 300, 200),
                SurfaceTargetRect::new(160, 150, 340, 200),
            ),
            (
                XdgWindowGeometry::new(16, 10, 300, 200),
                SurfaceTargetRect::new(100, 80, 220, 140),
            ),
            (
                XdgWindowGeometry::new(-12, 10, 300, 200),
                SurfaceTargetRect::new(120, 100, 300, 250),
            ),
            (
                XdgWindowGeometry::new(16, -8, 300, 200),
                SurfaceTargetRect::new(120, 100, 300, 250),
            ),
            (
                XdgWindowGeometry::new(-12, -8, 300, 200),
                SurfaceTargetRect::new(140, 120, 260, 170),
            ),
            (
                XdgWindowGeometry::new(16, 10, 300, 200),
                SurfaceTargetRect::new(140, 120, 400, 300),
            ),
            (
                XdgWindowGeometry::new(-12, 10, 300, 200),
                SurfaceTargetRect::new(140, 120, 400, 300),
            ),
            (
                XdgWindowGeometry::new(16, -8, 300, 200),
                SurfaceTargetRect::new(140, 120, 220, 140),
            ),
        ];

        for cycle in 0..100 {
            for (geometry, logical_target) in cases {
                let aperture =
                    resolve_root_visual_aperture_for_preview(root_buffer, geometry, logical_target);
                let root_bounds = SurfaceTargetRect::new(
                    logical_target.x().saturating_sub(geometry.x),
                    logical_target.y().saturating_sub(geometry.y),
                    root_buffer.width,
                    root_buffer.height,
                );
                assert_eq!(aperture.logical_target(), logical_target, "cycle {cycle}");
                assert!(aperture.committed_extent_regions().iter().all(|region| {
                    region.intersection(root_bounds) == Some(*region)
                        && !region.intersects(logical_target)
                }));
            }
        }
    }

    #[test]
    fn root_aperture_does_not_clip_unrelated_subsurfaces_or_leak_stale_content() {
        let root = SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(140, 120, 260, 170));
        let child = SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(0, 0, 40, 40));

        assert!(
            root.content_regions()
                .iter()
                .all(|region| region.intersects(SurfaceTargetRect::new(140, 120, 260, 170)))
        );
        assert_eq!(
            child,
            SurfaceVisualAperture::logical_only(SurfaceTargetRect::new(0, 0, 40, 40))
        );
    }
}

fn constrain_icccm_size(width: u32, height: u32, constraints: WindowConstraints) -> (u32, u32) {
    let mut width = constrain_icccm_dimension(
        width,
        constraints.min_width,
        constraints.max_width,
        constraints.base_width,
        constraints.width_increment,
        MIN_WINDOW_WIDTH,
    );
    let mut height = constrain_icccm_dimension(
        height,
        constraints.min_height,
        constraints.max_height,
        constraints.base_height,
        constraints.height_increment,
        MIN_WINDOW_HEIGHT,
    );
    if let Some(min_aspect) = constraints.min_aspect.filter(|aspect| *aspect > 0.0)
        && f64::from(width) / f64::from(height) < min_aspect
    {
        width = constrain_icccm_dimension(
            (f64::from(height) * min_aspect).ceil() as u32,
            constraints.min_width,
            constraints.max_width,
            constraints.base_width,
            constraints.width_increment,
            MIN_WINDOW_WIDTH,
        );
    }
    if let Some(max_aspect) = constraints.max_aspect.filter(|aspect| *aspect > 0.0)
        && f64::from(width) / f64::from(height) > max_aspect
    {
        height = constrain_icccm_dimension(
            (f64::from(width) / max_aspect).ceil() as u32,
            constraints.min_height,
            constraints.max_height,
            constraints.base_height,
            constraints.height_increment,
            MIN_WINDOW_HEIGHT,
        );
    }
    (width, height)
}

fn constrain_icccm_dimension(
    requested: u32,
    min: Option<u32>,
    max: Option<u32>,
    base: Option<u32>,
    increment: Option<u32>,
    fallback_min: u32,
) -> u32 {
    let fixed = min
        .zip(max)
        .filter(|(min, max)| min == max)
        .map(|(min, _)| min);
    if let Some(fixed) = fixed {
        return fixed.max(1);
    }
    let lower = min
        .or(base)
        .unwrap_or(if max.is_none() { fallback_min } else { 1 });
    let upper = max.unwrap_or(u32::MAX).max(lower);
    let requested = requested.max(lower).min(upper);
    let Some(increment) = increment.filter(|increment| *increment > 0) else {
        return requested;
    };
    let anchor = base.unwrap_or(lower).min(upper);
    let steps = requested.saturating_sub(anchor) / increment;
    anchor
        .saturating_add(steps.saturating_mul(increment))
        .max(lower)
        .min(upper)
}

#[cfg(test)]
mod icccm_tests {
    use super::*;

    #[test]
    fn x11_resize_respects_base_size_and_increments() {
        let constraints = WindowConstraints {
            min_width: Some(320),
            min_height: Some(200),
            base_width: Some(320),
            base_height: Some(200),
            width_increment: Some(8),
            height_increment: Some(10),
            ..WindowConstraints::default()
        };
        assert_eq!(constrain_icccm_size(327, 209, constraints), (320, 200));
        assert_eq!(constrain_icccm_size(329, 211, constraints), (328, 210));
    }

    #[test]
    fn fixed_size_constraints_win_over_generic_minimum() {
        let constraints = WindowConstraints {
            min_width: Some(100),
            max_width: Some(100),
            min_height: Some(80),
            max_height: Some(80),
            ..WindowConstraints::default()
        };
        assert_eq!(constrain_icccm_size(900, 700, constraints), (100, 80));
    }
}
