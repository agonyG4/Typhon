use super::super::decoration::types::DecorationHit;
use super::*;
use crate::wm::LayoutMembership;

const MAX_WINDOW_INTERACTION_RELEASE_DEBUG_RECORDS: usize = 64;

#[derive(Debug, Clone, Copy)]
pub(in crate::compositor) enum HeldPointerPressRejection {
    SerialNotHeld,
    DeadSurface,
    WrongClient,
    WrongRoot,
    WrongWindow,
    ImplicitGrabMismatch,
}

impl HeldPointerPressRejection {
    const fn label(self) -> &'static str {
        match self {
            Self::SerialNotHeld => "serial_not_held",
            Self::DeadSurface => "dead_surface",
            Self::WrongClient => "wrong_client",
            Self::WrongRoot => "wrong_root",
            Self::WrongWindow => "wrong_window",
            Self::ImplicitGrabMismatch => "implicit_grab_mismatch",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(in crate::compositor) struct BeginWindowInteraction {
    pub(super) window_id: Option<WindowId>,
    pub(super) root_surface_id: u32,
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) kind: WindowInteractionKind,
    pub(super) source: WindowInteractionSource,
    pub(super) trigger_button: Option<u32>,
    pub(super) trigger_serial: Option<u32>,
    pub(super) pointer_motion_surface_id: Option<u32>,
    pub(super) decoration_owned: bool,
}

#[cfg(test)]
impl BeginWindowInteraction {
    pub(in crate::compositor) const fn for_test(
        window_id: Option<WindowId>,
        root_surface_id: u32,
        x: f64,
        y: f64,
        kind: WindowInteractionKind,
        source: WindowInteractionSource,
        pointer_motion_surface_id: Option<u32>,
    ) -> Self {
        Self {
            window_id,
            root_surface_id,
            x,
            y,
            kind,
            source,
            trigger_button: None,
            trigger_serial: None,
            pointer_motion_surface_id,
            decoration_owned: false,
        }
    }
}

impl CompositorState {
    pub(in crate::compositor) fn begin_pending_normal_restore(
        &mut self,
        root_surface_id: u32,
        window_id: WindowId,
        restore_placement: SurfacePlacement,
        policy: PendingNormalRestorePolicy,
        retained_visual_geometry: WindowGeometry,
    ) -> bool {
        if self.window_id_for_surface(root_surface_id) != Some(window_id) {
            return false;
        }
        self.cancel_pending_normal_restore(root_surface_id, "superseded");
        self.clear_resize_state_for_surfaces_with_reason(
            &[root_surface_id],
            WindowInteractionEndReason::ModeTransition,
        );
        let Some(configure_serial) = self.send_configure_root_window_to(
            root_surface_id,
            ToplevelConfigureSize::Unspecified,
            &[],
        ) else {
            return false;
        };
        if let Some(current) = self.window_mut(window_id) {
            current.state.set_mode(ToplevelMode::Normal);
        } else {
            return false;
        }
        self.mark_astrea_toplevel_dirty(window_id);
        self.clear_fullscreen_presentation_owner(root_surface_id);
        self.install_xdg_mode_transition_response_fence(
            root_surface_id,
            retained_visual_geometry,
            configure_serial,
        );
        self.pending_normal_restores.insert(
            root_surface_id,
            PendingNormalRestore {
                root_surface_id,
                window_id,
                configure_serial,
                restore_placement,
                policy,
                response_commit_sequence: None,
            },
        );
        if compositor_debug_surface_logging_enabled() {
            eprintln!(
                "oblivion-one compositor: event=normal_restore_requested root_surface_id={root_surface_id} window_id={} restore_size=unknown restore_placement={restore_placement:?} configure_serial={configure_serial} policy={policy:?}",
                window_id.get(),
            );
        }
        true
    }

    pub(in crate::compositor) fn cancel_pending_normal_restore(
        &mut self,
        root_surface_id: u32,
        reason: &str,
    ) -> bool {
        let Some(pending) = self.pending_normal_restores.remove(&root_surface_id) else {
            return false;
        };
        if let Some(visual) = self.toplevel_visual_geometries.get_mut(&root_surface_id)
            && visual
                .xdg_mode_transition_fence
                .is_some_and(|fence| fence.configure_serial == pending.configure_serial)
        {
            visual.xdg_mode_transition_fence = None;
        }
        if compositor_debug_surface_logging_enabled() {
            eprintln!(
                "oblivion-one compositor: event=normal_restore_cancelled root_surface_id={root_surface_id} window_id={} configure_serial={} reason={reason}",
                pending.window_id.get(),
                pending.configure_serial,
            );
        }
        true
    }

    pub(in crate::compositor) fn attach_window_interaction_to_pending_normal_restore(
        &mut self,
        root_surface_id: u32,
        window_id: WindowId,
        interaction_id: WindowInteractionId,
    ) {
        if let Some(pending) = self.pending_normal_restores.get_mut(&root_surface_id)
            && pending.window_id == window_id
            && let PendingNormalRestorePolicy::InteractivePointer {
                interaction_id: pending_interaction_id,
                ..
            } = &mut pending.policy
        {
            *pending_interaction_id = Some(interaction_id);
        }
    }

    fn update_pending_normal_restore_pointer(
        &mut self,
        root_surface_id: u32,
        interaction_id: WindowInteractionId,
        x: f64,
        y: f64,
    ) -> bool {
        let Some(pending) = self.pending_normal_restores.get_mut(&root_surface_id) else {
            return false;
        };
        let PendingNormalRestorePolicy::InteractivePointer {
            latest_pointer_x,
            latest_pointer_y,
            interaction_id: pending_interaction_id,
            ..
        } = &mut pending.policy
        else {
            return false;
        };
        if *pending_interaction_id != Some(interaction_id) {
            return false;
        }
        *latest_pointer_x = x;
        *latest_pointer_y = y;
        true
    }

    pub(in crate::compositor) fn qualify_pending_normal_restore_response(
        &mut self,
        root_surface_id: u32,
        commit_sequence: SurfaceCommitSequence,
    ) -> bool {
        let Some(pending) = self.pending_normal_restores.get(&root_surface_id).copied() else {
            return false;
        };
        if pending.response_commit_sequence.is_some() {
            return false;
        }
        let identity_matches = pending.root_surface_id == root_surface_id
            && self.window_id_for_surface(root_surface_id) == Some(pending.window_id)
            && self
                .window(pending.window_id)
                .is_some_and(|window| window.root_surface_id == root_surface_id);
        if !identity_matches
            || !self
                .window(pending.window_id)
                .is_some_and(|window| window.state.mode() == ToplevelMode::Normal)
        {
            self.cancel_pending_normal_restore(root_surface_id, "root_or_mode_replaced");
            return false;
        }
        let Some(fence) = self
            .toplevel_visual_geometries
            .get(&root_surface_id)
            .and_then(|visual| visual.xdg_mode_transition_fence)
            .filter(|fence| fence.configure_serial == pending.configure_serial)
        else {
            self.cancel_pending_normal_restore(root_surface_id, "response_fence_missing");
            return false;
        };
        let Some(ack_commit_floor) = fence.ack_commit_sequence_floor else {
            return false;
        };
        if commit_sequence.get() <= ack_commit_floor.get() {
            return false;
        }

        let Some(pending) = self.pending_normal_restores.get_mut(&root_surface_id) else {
            return false;
        };
        pending.response_commit_sequence = Some(commit_sequence);
        if compositor_debug_surface_logging_enabled() {
            eprintln!(
                "oblivion-one compositor: event=normal_restore_response_qualified root_surface_id={root_surface_id} window_id={} configure_serial={} root_commit_sequence={}",
                pending.window_id.get(),
                pending.configure_serial,
                commit_sequence.get(),
            );
        }
        true
    }

    pub(in crate::compositor::state) fn try_finalize_pending_normal_restore_from_committed_state(
        &mut self,
        root_surface_id: u32,
    ) -> bool {
        if self.surface_tree_generation.is_some() {
            return false;
        }
        self.finalize_pending_normal_restore_from_committed_state(root_surface_id)
    }

    pub(in crate::compositor::state) fn finalize_pending_normal_restore_at_surface_tree_boundary(
        &mut self,
        root_surface_id: u32,
    ) -> bool {
        debug_assert!(self.surface_tree_generation.is_some());
        self.finalize_pending_normal_restore_from_committed_state(root_surface_id)
    }

    fn finalize_pending_normal_restore_from_committed_state(
        &mut self,
        root_surface_id: u32,
    ) -> bool {
        let Some(pending) = self.pending_normal_restores.get(&root_surface_id).copied() else {
            return false;
        };
        let Some(response_commit_sequence) = pending.response_commit_sequence else {
            return false;
        };
        let identity_matches = pending.root_surface_id == root_surface_id
            && self.window_id_for_surface(root_surface_id) == Some(pending.window_id)
            && self
                .window(pending.window_id)
                .is_some_and(|window| window.root_surface_id == root_surface_id);
        if !identity_matches
            || !self
                .window(pending.window_id)
                .is_some_and(|window| window.state.mode() == ToplevelMode::Normal)
        {
            self.cancel_pending_normal_restore(root_surface_id, "root_or_mode_replaced");
            return false;
        }
        let Some(observation) = self.normal_restore_geometry_observation(root_surface_id) else {
            if compositor_debug_surface_logging_enabled() {
                eprintln!(
                    "oblivion-one compositor: event=normal_restore_geometry_unavailable root_surface_id={root_surface_id} window_id={} configure_serial={} response_commit_sequence={}",
                    pending.window_id.get(),
                    pending.configure_serial,
                    response_commit_sequence.get(),
                );
            }
            return false;
        };
        let committed_geometry = observation.geometry;
        if committed_geometry.width <= 0 || committed_geometry.height <= 0 {
            return false;
        }
        if compositor_debug_surface_logging_enabled() {
            eprintln!(
                "oblivion-one compositor: event=normal_restore_geometry_observed root_surface_id={root_surface_id} source={} geometry={},{},{},{}",
                observation.source.label(),
                committed_geometry.x,
                committed_geometry.y,
                committed_geometry.width,
                committed_geometry.height,
            );
        }
        let Ok(width) = u32::try_from(committed_geometry.width) else {
            return false;
        };
        let Ok(height) = u32::try_from(committed_geometry.height) else {
            return false;
        };
        let restore_geometry = WindowGeometry::new(pending.restore_placement, width, height);
        let target = match pending.policy {
            PendingNormalRestorePolicy::StoredPlacement => restore_geometry,
            PendingNormalRestorePolicy::InteractivePointer {
                horizontal_ratio,
                vertical_offset,
                latest_pointer_x,
                latest_pointer_y,
                ..
            } => {
                let Some(base_rect) =
                    self.presentation_rect_for_geometry(root_surface_id, restore_geometry)
                else {
                    return false;
                };
                let desired_x = latest_pointer_x - horizontal_ratio * f64::from(width);
                let desired_y = latest_pointer_y - vertical_offset;
                let delta_x = (desired_x - base_rect.x()).round() as i32;
                let delta_y = (desired_y - base_rect.y()).round() as i32;
                WindowGeometry::new(
                    SurfacePlacement {
                        local_x: pending.restore_placement.local_x.saturating_add(delta_x),
                        local_y: pending.restore_placement.local_y.saturating_add(delta_y),
                        ..pending.restore_placement
                    },
                    width,
                    height,
                )
            }
        };
        let previous_visual_geometry = self.current_visual_root_window_geometry(root_surface_id);
        let pointer_hit_generation_before_publication = self.pointer_hit_generation;
        self.pending_normal_restores.remove(&root_surface_id);
        if let Some(window) = self.toplevel_window_state_mut(root_surface_id) {
            let _ = window.take_normal_restore_target();
        }
        self.materialize_pending_normal_restore_geometry(root_surface_id, target);
        self.update_toplevel_visual_render_assignment_after_root_commit(
            root_surface_id,
            response_commit_sequence,
        );
        self.retarget_window_open_after_pending_normal_restore(
            root_surface_id,
            previous_visual_geometry != Some(target),
        );
        self.refresh_pointer_focus_after_geometry_change(
            true,
            pointer_hit_generation_before_publication,
        );
        if let PendingNormalRestorePolicy::InteractivePointer {
            latest_pointer_x,
            latest_pointer_y,
            interaction_id: Some(interaction_id),
            ..
        } = pending.policy
            && let Some(interaction) = self.window_interaction.as_mut()
            && interaction.id == interaction_id
            && interaction.window_id == pending.window_id
            && interaction.root_surface_id == root_surface_id
            && matches!(interaction.kind, WindowInteractionKind::Move)
        {
            interaction.start_placement = target.placement;
            interaction.start_width = width;
            interaction.start_height = height;
            interaction.start_pointer_x = latest_pointer_x;
            interaction.start_pointer_y = latest_pointer_y;
            self.pending_window_interaction_pointer = None;
        }
        if compositor_debug_surface_logging_enabled() {
            eprintln!(
                "oblivion-one compositor: event=normal_restore_finalized root_surface_id={root_surface_id} window_id={} configure_serial={} response_commit_sequence={} geometry_source={} client_geometry=({}, {}, {}, {}) pointer_policy={:?} canonical_frame=({},{},{},{})",
                pending.window_id.get(),
                pending.configure_serial,
                response_commit_sequence.get(),
                observation.source.label(),
                committed_geometry.x,
                committed_geometry.y,
                committed_geometry.width,
                committed_geometry.height,
                pending.policy,
                target.placement.local_x,
                target.placement.local_y,
                target.width,
                target.height,
            );
        }
        true
    }

    pub(in crate::compositor) fn begin_window_move_at(&mut self, x: f64, y: f64) -> bool {
        self.begin_window_move_at_with_trigger(x, y, 0)
    }

    pub(in crate::compositor) fn begin_window_move_at_with_trigger(
        &mut self,
        x: f64,
        y: f64,
        trigger_button: u32,
    ) -> bool {
        let hit = self.pointer_scene_hit_at(x, y);
        match hit {
            PointerSceneHit::Decoration {
                window_id,
                root_surface_id,
                hit: DecorationHit::Titlebar,
            } => self.begin_window_interaction_for_root(BeginWindowInteraction {
                window_id: Some(window_id),
                root_surface_id,
                x,
                y,
                kind: WindowInteractionKind::Move,
                source: WindowInteractionSource::NativeBinding,
                trigger_button: (trigger_button != 0).then_some(trigger_button),
                trigger_serial: None,
                pointer_motion_surface_id: None,
                decoration_owned: true,
            }),
            PointerSceneHit::Client { .. } => self.begin_window_interaction_from_scene_hit(
                x,
                y,
                WindowInteractionKind::Move,
                WindowInteractionSource::NativeBinding,
                Some(trigger_button),
                None,
                &hit,
            ),
            PointerSceneHit::Decoration { .. } | PointerSceneHit::None => false,
        }
    }

    pub(in crate::compositor) fn begin_window_resize_at(&mut self, x: f64, y: f64) -> bool {
        self.begin_window_resize_at_with_trigger(x, y, 0)
    }

    pub(in crate::compositor) fn begin_window_resize_at_with_trigger(
        &mut self,
        x: f64,
        y: f64,
        trigger_button: u32,
    ) -> bool {
        let hit = self.pointer_scene_hit_at(x, y);
        match hit {
            PointerSceneHit::Decoration {
                window_id,
                root_surface_id,
                hit: DecorationHit::Resize(edge),
            } => self.begin_window_interaction_for_root(BeginWindowInteraction {
                window_id: Some(window_id),
                root_surface_id,
                x,
                y,
                kind: WindowInteractionKind::Resize(resize_edges_for_decoration_edge(edge)),
                source: WindowInteractionSource::NativeBinding,
                trigger_button: (trigger_button != 0).then_some(trigger_button),
                trigger_serial: None,
                pointer_motion_surface_id: None,
                decoration_owned: true,
            }),
            PointerSceneHit::Client { target } => {
                let surface_id = compositor_surface_id(&target.surface);
                let root_surface_id = self.presentation_owner_root_for_surface(surface_id);
                let kind = self
                    .root_window_local_point_at(root_surface_id, x, y)
                    .map(|(local_x, local_y, width, height)| {
                        WindowInteractionKind::Resize(resize_edges_for_window_point(
                            local_x, local_y, width, height,
                        ))
                    })
                    .unwrap_or(WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT));
                self.begin_window_interaction_for_root(BeginWindowInteraction {
                    window_id: self.window_id_for_surface(root_surface_id),
                    root_surface_id,
                    x,
                    y,
                    kind,
                    source: WindowInteractionSource::NativeBinding,
                    trigger_button: (trigger_button != 0).then_some(trigger_button),
                    trigger_serial: None,
                    pointer_motion_surface_id: Some(surface_id),
                    decoration_owned: false,
                })
            }
            PointerSceneHit::Decoration { .. } | PointerSceneHit::None => {
                log_begin_rejection_without_target(
                    "no_surface_at_pointer",
                    x,
                    y,
                    WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT),
                    WindowInteractionSource::NativeBinding,
                    trigger_button,
                );
                false
            }
        }
    }

    pub(in crate::compositor) fn begin_window_frame_action_at(&mut self, x: f64, y: f64) -> bool {
        let Some(hit) = self.window_frame_hit_at(x, y) else {
            log_begin_rejection_without_target(
                "no_surface_at_pointer",
                x,
                y,
                WindowInteractionKind::Move,
                WindowInteractionSource::NativeBinding,
                0,
            );
            return false;
        };
        self.begin_window_interaction_for_root(BeginWindowInteraction {
            window_id: Some(hit.window_id),
            root_surface_id: hit.root_surface_id,
            x,
            y,
            kind: hit.kind,
            source: WindowInteractionSource::NativeBinding,
            trigger_button: None,
            trigger_serial: None,
            pointer_motion_surface_id: None,
            decoration_owned: hit.decoration_owned,
        })
    }

    #[cfg(test)]
    pub(in crate::compositor) fn begin_window_interaction_at(
        &mut self,
        x: f64,
        y: f64,
        kind: WindowInteractionKind,
        source: WindowInteractionSource,
        trigger_button: Option<u32>,
        trigger_serial: Option<u32>,
    ) -> bool {
        let hit = self.pointer_scene_hit_at(x, y);
        self.begin_window_interaction_from_scene_hit(
            x,
            y,
            kind,
            source,
            trigger_button,
            trigger_serial,
            &hit,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "interaction start keeps the resolved scene hit and protocol trigger metadata together"
    )]
    fn begin_window_interaction_from_scene_hit(
        &mut self,
        x: f64,
        y: f64,
        kind: WindowInteractionKind,
        source: WindowInteractionSource,
        trigger_button: Option<u32>,
        trigger_serial: Option<u32>,
        hit: &PointerSceneHit,
    ) -> bool {
        let PointerSceneHit::Client { target } = hit else {
            log_begin_rejection_without_target(
                "no_surface_at_pointer",
                x,
                y,
                kind,
                source,
                trigger_button.unwrap_or_default(),
            );
            return false;
        };
        let surface_id = compositor_surface_id(&target.surface);
        let root_surface_id = self.presentation_owner_root_for_surface(surface_id);
        self.begin_window_interaction_for_root(BeginWindowInteraction {
            window_id: self.window_id_for_surface(root_surface_id),
            root_surface_id,
            x,
            y,
            kind,
            source,
            trigger_button,
            trigger_serial,
            pointer_motion_surface_id: Some(surface_id),
            decoration_owned: false,
        })
    }

    pub(in crate::compositor) fn begin_client_window_move(
        &mut self,
        surface: &wl_surface::WlSurface,
        serial: u32,
    ) -> bool {
        let root_surface_id =
            self.presentation_owner_root_for_surface(compositor_surface_id(surface));
        let press =
            match self.held_pointer_press_for_surface_serial(root_surface_id, surface, serial) {
                Ok(press) => {
                    log_xdg_pointer_press_admission(
                        serial,
                        WindowInteractionKind::Move,
                        Some(&press),
                        None,
                    );
                    press
                }
                Err(reason) => {
                    log_xdg_pointer_press_admission(
                        serial,
                        WindowInteractionKind::Move,
                        None,
                        Some(reason),
                    );
                    return false;
                }
            };
        self.begin_window_interaction_for_root(BeginWindowInteraction {
            window_id: self.window_id_for_surface(root_surface_id),
            root_surface_id,
            x: press.output_x,
            y: press.output_y,
            kind: WindowInteractionKind::Move,
            source: WindowInteractionSource::XdgToplevelMove,
            trigger_button: Some(press.button),
            trigger_serial: Some(press.serial),
            pointer_motion_surface_id: Some(compositor_surface_id(&press.surface)),
            decoration_owned: false,
        })
    }

    pub(in crate::compositor) fn begin_client_window_resize(
        &mut self,
        surface: &wl_surface::WlSurface,
        serial: u32,
        edges: ResizeEdges,
    ) -> bool {
        let root_surface_id =
            self.presentation_owner_root_for_surface(compositor_surface_id(surface));
        let press =
            match self.held_pointer_press_for_surface_serial(root_surface_id, surface, serial) {
                Ok(press) => {
                    log_xdg_pointer_press_admission(
                        serial,
                        WindowInteractionKind::Resize(edges),
                        Some(&press),
                        None,
                    );
                    press
                }
                Err(reason) => {
                    log_xdg_pointer_press_admission(
                        serial,
                        WindowInteractionKind::Resize(edges),
                        None,
                        Some(reason),
                    );
                    return false;
                }
            };
        self.begin_window_interaction_for_root(BeginWindowInteraction {
            window_id: self.window_id_for_surface(root_surface_id),
            root_surface_id,
            x: press.output_x,
            y: press.output_y,
            kind: WindowInteractionKind::Resize(edges),
            source: WindowInteractionSource::XdgToplevelResize,
            trigger_button: Some(press.button),
            trigger_serial: Some(press.serial),
            pointer_motion_surface_id: Some(compositor_surface_id(&press.surface)),
            decoration_owned: false,
        })
    }

    pub(in crate::compositor) fn begin_x11_client_window_interaction(
        &mut self,
        handle: X11WindowHandle,
        x: f64,
        y: f64,
        kind: WindowInteractionKind,
        x11_button: u32,
    ) -> X11MoveResizeBeginResult {
        let Some(window_id) = self.window_id_for_x11_handle(handle) else {
            return self.log_x11_move_resize_result(
                handle,
                x,
                y,
                kind,
                x11_button,
                X11MoveResizeBeginResult::WindowNotRenderable,
            );
        };
        let Some(root_surface_id) = self.window(window_id).map(|window| window.root_surface_id)
        else {
            return self.log_x11_move_resize_result(
                handle,
                x,
                y,
                kind,
                x11_button,
                X11MoveResizeBeginResult::WindowNotRenderable,
            );
        };
        if self
            .window(window_id)
            .is_some_and(|window| !window.is_normal_x11_role())
        {
            return self.log_x11_move_resize_result(
                handle,
                x,
                y,
                kind,
                x11_button,
                X11MoveResizeBeginResult::WindowNotFocusable,
            );
        }
        if self
            .renderable_surfaces
            .iter()
            .all(|surface| surface.surface_id != root_surface_id)
        {
            return self.log_x11_move_resize_result(
                handle,
                x,
                y,
                kind,
                x11_button,
                X11MoveResizeBeginResult::WindowNotRenderable,
            );
        }
        if self.window_interaction.is_some() {
            return self.log_x11_move_resize_result(
                handle,
                x,
                y,
                kind,
                x11_button,
                X11MoveResizeBeginResult::ExistingInteraction,
            );
        }
        let requested_button = x11_button_to_evdev(x11_button);
        let Some(press) = self
            .held_pointer_buttons
            .iter()
            .rev()
            .find(|press| requested_button.is_none_or(|button| press.button == button))
        else {
            let result = if self.held_pointer_buttons.is_empty() {
                X11MoveResizeBeginResult::NoPressedButton
            } else {
                X11MoveResizeBeginResult::ButtonMismatch
            };
            return self.log_x11_move_resize_result(handle, x, y, kind, x11_button, result);
        };
        let trigger_button = press.button;
        let trigger_serial = press.serial;
        let pointer_motion_surface_id = compositor_surface_id(&press.surface);
        let began = self.begin_window_interaction_for_root(BeginWindowInteraction {
            window_id: Some(window_id),
            root_surface_id,
            x,
            y,
            kind,
            source: WindowInteractionSource::X11NetWmMoveResize,
            trigger_button: Some(trigger_button),
            trigger_serial: Some(trigger_serial),
            pointer_motion_surface_id: Some(pointer_motion_surface_id),
            decoration_owned: false,
        });
        self.log_x11_move_resize_result(
            handle,
            x,
            y,
            kind,
            x11_button,
            if began {
                X11MoveResizeBeginResult::Began
            } else {
                X11MoveResizeBeginResult::StaleRequest
            },
        )
    }

    fn log_x11_move_resize_result(
        &mut self,
        handle: X11WindowHandle,
        x: f64,
        y: f64,
        kind: WindowInteractionKind,
        x11_button: u32,
        result: X11MoveResizeBeginResult,
    ) -> X11MoveResizeBeginResult {
        match result {
            X11MoveResizeBeginResult::Began => {
                self.resize_flow_metrics.x11_moveresize_began = self
                    .resize_flow_metrics
                    .x11_moveresize_began
                    .saturating_add(1);
            }
            X11MoveResizeBeginResult::NoPressedButton => {
                self.resize_flow_metrics.x11_moveresize_no_pressed_button = self
                    .resize_flow_metrics
                    .x11_moveresize_no_pressed_button
                    .saturating_add(1);
            }
            X11MoveResizeBeginResult::ButtonMismatch => {
                self.resize_flow_metrics.x11_moveresize_button_mismatch = self
                    .resize_flow_metrics
                    .x11_moveresize_button_mismatch
                    .saturating_add(1);
            }
            X11MoveResizeBeginResult::StaleRequest => {
                self.resize_flow_metrics.x11_moveresize_stale_request = self
                    .resize_flow_metrics
                    .x11_moveresize_stale_request
                    .saturating_add(1);
            }
            X11MoveResizeBeginResult::WindowNotFocusable
            | X11MoveResizeBeginResult::WindowNotRenderable
            | X11MoveResizeBeginResult::ExistingInteraction => {}
        }
        resize_debug_log(|| {
            format!(
                "event=x11_moveresize result={result:?} xid={} root=({x},{y}) kind={kind:?} button={x11_button} held_buttons={} active_interaction={:?}",
                handle.xid(),
                self.held_pointer_buttons.len(),
                self.active_window_interaction_id(),
            )
        });
        result
    }

    pub(in crate::compositor) fn cancel_x11_client_window_interaction(
        &mut self,
        handle: X11WindowHandle,
    ) -> bool {
        let Some(window_id) = self.window_id_for_x11_handle(handle) else {
            return false;
        };
        let Some(interaction) = self.window_interaction else {
            return false;
        };
        if interaction.window_id != window_id
            || interaction.source != WindowInteractionSource::X11NetWmMoveResize
        {
            return false;
        }
        self.end_window_interaction_by_id_with_reason(
            interaction.id,
            WindowInteractionEndReason::ExplicitCancel,
        )
    }

    pub(in crate::compositor) fn begin_window_interaction_for_root(
        &mut self,
        begin: BeginWindowInteraction,
    ) -> bool {
        if self.window_interaction.is_some() {
            log_begin_rejection(self, begin, "interaction_already_active");
            return false;
        }
        let BeginWindowInteraction {
            window_id: begin_window_id,
            root_surface_id,
            x,
            y,
            kind,
            source,
            trigger_button,
            trigger_serial,
            pointer_motion_surface_id,
            decoration_owned,
        } = begin;
        let Some((root_placement, root_width, root_height)) = self
            .renderable_surfaces
            .iter()
            .find(|surface| surface.surface_id == root_surface_id)
            .map(|surface| (surface.placement, surface.width, surface.height))
        else {
            log_begin_rejection(self, begin, "root_missing");
            return false;
        };
        let Some(window_id) =
            begin_window_id.or_else(|| self.window_id_for_surface(root_surface_id))
        else {
            log_begin_rejection(self, begin, "window_identity_missing");
            return false;
        };
        if self.pending_normal_restores.contains_key(&root_surface_id) {
            log_begin_rejection(self, begin, "normal_restore_response_pending");
            return false;
        }
        if self
            .window(window_id)
            .is_some_and(|window| !window_interaction_allowed_for_mode(window.state.mode(), kind))
        {
            log_begin_rejection(self, begin, "fullscreen_interaction_forbidden");
            return false;
        }
        if self
            .window(window_id)
            .is_some_and(|window| !window.is_normal_x11_role())
        {
            return false;
        }
        if let Some(pointer_motion_surface_id) = pointer_motion_surface_id {
            if self
                .surface_resource_by_id(pointer_motion_surface_id)
                .is_none()
            {
                log_begin_rejection(self, begin, "motion_target_missing");
                return false;
            }
            if self.presentation_owner_root_for_surface(pointer_motion_surface_id)
                != root_surface_id
            {
                log_begin_rejection(self, begin, "motion_target_wrong_root");
                return false;
            }
        }
        let Some(root_resource) = self.surface_resource_by_id(root_surface_id) else {
            log_begin_rejection(self, begin, "root_resource_missing");
            return false;
        };
        let maximized_restore = if kind == WindowInteractionKind::Move
            && self
                .window(window_id)
                .is_some_and(|window| window.state.mode() == ToplevelMode::Maximized)
        {
            if !self.restore_maximized_window_for_interaction(window_id, root_surface_id, x, y) {
                log_begin_rejection(self, begin, "maximized_restore_failed");
                return false;
            }
            true
        } else {
            false
        };
        let mut tiled_resize_data = if self.window(window_id).is_some_and(|window| {
            window.state.mode() == ToplevelMode::Normal
                && window
                    .management
                    .is_some_and(|management| management.layout() == LayoutMembership::Tiled)
        }) {
            match kind {
                WindowInteractionKind::Move => {
                    log_begin_rejection(self, begin, "tiled_window_move_forbidden");
                    return false;
                }
                WindowInteractionKind::Resize(edges) => {
                    let Some(data) = self.prepare_tiled_resize(window_id, edges) else {
                        log_begin_rejection(self, begin, "tiled_window_resize_not_adjustable");
                        return false;
                    };
                    Some(data)
                }
            }
        } else {
            None
        };
        let fallback_geometry = WindowGeometry::new(root_placement, root_width, root_height);
        let canonical_geometry = self
            .current_visual_root_window_geometry(root_surface_id)
            .or_else(|| self.current_root_window_geometry(root_surface_id))
            .unwrap_or(fallback_geometry);
        let start_geometry = if tiled_resize_data.is_some() || maximized_restore {
            canonical_geometry
        } else {
            self.presented_visual_root_window_geometry(root_surface_id)
                .map(|presented| {
                    WindowGeometry::new(
                        presented.placement,
                        canonical_geometry.width,
                        canonical_geometry.height,
                    )
                })
                .unwrap_or(canonical_geometry)
        };
        if compositor_debug_surface_logging_enabled() {
            let committed_xdg_window_geometry = self
                .effective_xdg_window_geometry(root_surface_id)
                .map(|geometry| geometry.geometry);
            let derived_root_render_placement = super::window_resize::derive_root_render_placement(
                canonical_geometry.placement,
                committed_xdg_window_geometry,
            );
            let canonical_frame_output_rect =
                self.presentation_rect_for_geometry(root_surface_id, canonical_geometry);
            let resolved_root_output_origin = self
                .interaction_debug_surface_output_origins(root_surface_id)
                .root_output_origin;
            let presented_window_rect = self
                .presented_window_geometry(root_surface_id)
                .map(crate::presentation_animation::PresentedWindowGeometry::presented_rect);
            let presented_transform = self.presented_presentation_transform(root_surface_id);
            let presentation_animation_pending =
                self.presentation_animation_pending_for_root(root_surface_id);
            eprintln!(
                "oblivion-one compositor: event=window_interaction_geometry_handoff root_surface_id={} window_id={} interaction_kind={:?} interaction_source={:?} canonical_frame_placement={:?} canonical_frame_output_rect={:?} committed_xdg_window_geometry={:?} derived_root_render_placement={:?} resolved_root_output_origin={:?} presented_frame_id={} presented_window_rect={:?} presented_transform_present={} presented_transform_canonical_rect={:?} presented_transform_rect={:?} presented_transform_transition_id={:?} presented_transform_mathematically_settled={:?} presentation_animation_pending={} chosen_start_placement={:?} pointer_output_x={} pointer_output_y={}",
                root_surface_id,
                window_id.get(),
                kind,
                source,
                canonical_geometry.placement,
                canonical_frame_output_rect,
                committed_xdg_window_geometry,
                derived_root_render_placement,
                resolved_root_output_origin,
                self.presented_presentation_frame_id,
                presented_window_rect,
                presented_transform.is_some(),
                presented_transform.map(|transform| transform.canonical_rect),
                presented_transform.map(|transform| transform.presented_rect),
                presented_transform.map(|transform| transform.transition_id),
                presented_transform.map(|transform| transform.mathematically_settled),
                presentation_animation_pending,
                start_geometry.placement,
                x,
                y,
            );
        }
        if let Some(preparation) = tiled_resize_data.as_mut() {
            self.rebase_tiled_resize_preparation(root_surface_id, window_id, preparation);
        }
        if self
            .presented_presentation_transform(root_surface_id)
            .is_some()
            || self.presentation_animation_pending_for_root(root_surface_id)
        {
            let takeover_cause = match kind {
                WindowInteractionKind::Move => RenderGenerationCause::WindowMove,
                WindowInteractionKind::Resize(_) => RenderGenerationCause::WindowResize,
            };
            if tiled_resize_data.is_some() {
                // The Dwindle solution and the rebased split handle own tiled
                // resize geometry. Cancelling the effect is sufficient; do
                // not turn a presentation sample into canonical placement.
                self.cancel_presentation_geometry_for_root(root_surface_id);
            } else if maximized_restore {
                // The synchronous maximize handoff already installed the
                // pointer-anchored target. Keep it as the Move origin while
                // the last physical pageflip record remains preserved.
            } else {
                self.rebase_interaction_to_presented_origin(
                    root_surface_id,
                    start_geometry.placement,
                    takeover_cause,
                );
            }
        }
        if source == WindowInteractionSource::NativeBinding {
            let _ = self.activate_desktop_window(window_id, WindowFocusReason::PointerPress);
        }
        let resize_interaction_id = match kind {
            WindowInteractionKind::Resize(_) => {
                let id = self.allocate_resize_interaction_id();
                if let Some(flow) = self.resize_configure_flows.get_mut(&root_surface_id) {
                    let result = flow.begin_interaction(id);
                    self.resize_flow_metrics.obsolete_queued_targets_discarded = self
                        .resize_flow_metrics
                        .obsolete_queued_targets_discarded
                        .saturating_add(result.obsolete_queued_discarded as u64);
                    self.resize_flow_metrics.obsolete_finals_discarded = self
                        .resize_flow_metrics
                        .obsolete_finals_discarded
                        .saturating_add(result.obsolete_final_discarded as u64);
                    self.resize_flow_metrics
                        .obsolete_in_flight_configures_discarded = self
                        .resize_flow_metrics
                        .obsolete_in_flight_configures_discarded
                        .saturating_add(
                            u64::try_from(result.obsolete_in_flight_discarded).unwrap_or(u64::MAX),
                        );
                    if result.obsolete_in_flight_discarded > 0
                        && compositor_debug_surface_logging_enabled()
                    {
                        eprintln!(
                            "oblivion-one compositor: resize_flow surface={root_surface_id} decision=superseded interaction_id={} obsolete_in_flight={}",
                            id.get(),
                            result.obsolete_in_flight_discarded,
                        );
                    }
                }
                self.resize_flow_metrics.resize_interactions_started = self
                    .resize_flow_metrics
                    .resize_interactions_started
                    .saturating_add(1);
                if self.active_toplevel_resizes.contains_key(&root_surface_id) {
                    self.resize_flow_metrics.rapid_reresize_interactions = self
                        .resize_flow_metrics
                        .rapid_reresize_interactions
                        .saturating_add(1);
                }
                Some(id)
            }
            WindowInteractionKind::Move => None,
        };
        if matches!(kind, WindowInteractionKind::Resize(_)) {
            self.resize_flow_metrics.visual_geometry_resize_starts = self
                .resize_flow_metrics
                .visual_geometry_resize_starts
                .saturating_add(1);
        }
        let start_width = start_geometry.width;
        let start_height = start_geometry.height;
        let start_placement = start_geometry.placement;

        if source != WindowInteractionSource::NativeBinding {
            self.focus_surface(root_resource);
        }
        let id = self.allocate_window_interaction_id();
        let tiled_resize = tiled_resize_data.is_some();
        debug_assert!(
            kind != WindowInteractionKind::Move
                || tiled_resize
                || self.window(window_id).is_none_or(|window| {
                    window
                        .management
                        .is_none_or(|management| management.layout() != LayoutMembership::Tiled)
                })
        );
        self.pending_window_interaction_pointer = None;
        self.pending_floating_resize = None;
        self.resize_configure_lead.target = None;
        if matches!(kind, WindowInteractionKind::Move)
            && let Some(active_resize) = self.active_toplevel_resizes.get_mut(&root_surface_id)
        {
            active_resize.superseded_by_move = true;
        }
        self.window_interaction = Some(WindowInteraction {
            id,
            window_id,
            root_surface_id,
            kind,
            source,
            trigger_button,
            trigger_serial,
            pointer_motion_surface_id,
            start_pointer_x: x,
            start_pointer_y: y,
            start_placement,
            start_width,
            start_height,
            drag_committed: false,
            first_move_geometry_logged: false,
            resize_interaction_id,
            tiled_resize,
            decoration_owned,
        });
        if maximized_restore {
            self.attach_window_interaction_to_pending_normal_restore(
                root_surface_id,
                window_id,
                id,
            );
        }
        if let Some(preparation) = tiled_resize_data.as_ref() {
            self.install_tiled_resize_session(
                id,
                resize_interaction_id.expect("tiled resize has a resize interaction id"),
                window_id,
                preparation,
            );
        }
        if self.pointer_surface.is_none()
            && let Some(pointer_motion_surface_id) = pointer_motion_surface_id
            && let Some(surface) = self.surface_resource_by_id(pointer_motion_surface_id)
            && let Some(target) = self.pointer_target_for_grabbed_surface_at_output(&surface, x, y)
        {
            self.ensure_pointer_focus(&surface);
            self.send_pointer_enter_if_needed(&target);
        }
        let cursor_kind = tiled_resize_data.as_ref().map_or(kind, |preparation| {
            self.tiled_resize_cursor_kind(preparation.handle, kind)
        });
        self.set_interaction_cursor_override(cursor_kind);
        self.suspend_pointer_constraints_for_window_interaction(root_surface_id);
        let snapshot = self
            .window_interaction
            .expect("window interaction was just installed")
            .debug_snapshot();
        resize_debug_log(|| {
            format!(
                "event=begin interaction_id={} resize_interaction_id={} root={} motion_target={} source={:?} kind={:?} trigger_button={} trigger_serial={} pointer=({},{}) start_geometry=({},{},{},{},{:?}) cursor_override={:?} pointer_lock_blocked=false",
                snapshot.interaction_id,
                snapshot
                    .resize_interaction_id
                    .map_or_else(|| "none".to_string(), |id| id.to_string()),
                snapshot.root_surface_id,
                snapshot
                    .pointer_motion_surface_id
                    .map_or_else(|| "none".to_string(), |id| id.to_string()),
                snapshot.source,
                snapshot.kind,
                snapshot
                    .trigger_button
                    .map_or_else(|| "none".to_string(), |button| button.to_string()),
                snapshot
                    .trigger_serial
                    .map_or_else(|| "none".to_string(), |serial| serial.to_string()),
                snapshot.start_pointer_x,
                snapshot.start_pointer_y,
                start_width,
                start_height,
                start_placement.local_x,
                start_placement.local_y,
                start_placement.root_mode,
                self.interaction_cursor_override,
            )
        });
        if compositor_debug_surface_logging_enabled() {
            eprintln!(
                "oblivion-one compositor: window_interaction begin id={} root={} source={:?} kind={:?} trigger_button={:?} trigger_serial={:?}",
                id.get(),
                root_surface_id,
                source,
                kind,
                trigger_button,
                trigger_serial,
            );
        }
        true
    }

    pub(in crate::compositor) fn restore_maximized_window_for_interaction(
        &mut self,
        window_id: WindowId,
        root_surface_id: u32,
        pointer_x: f64,
        pointer_y: f64,
    ) -> bool {
        let Some(window) = self.window(window_id) else {
            return false;
        };
        let tiled_detach_required = window
            .management
            .is_some_and(|management| management.layout() == LayoutMembership::Tiled);
        // A tiled maximize stores the tiled geometry in WindowState. A titlebar
        // drag abandons that layout, so its restore base is the last floating
        // geometry instead.
        let restore_target = if tiled_detach_required {
            window
                .floating_geometry
                .map(NormalRestoreTarget::from_geometry)
                .or_else(|| window.state.normal_restore_target())
        } else {
            window.state.normal_restore_target()
        };
        let Some(restore_target) = restore_target else {
            return false;
        };
        let prepared_tiled_detach = if tiled_detach_required {
            let Some(prepared) = self.prepare_tiled_detach(window_id) else {
                return false;
            };
            Some(prepared)
        } else {
            None
        };
        let Some(canonical_geometry) = self
            .current_visual_root_window_geometry(root_surface_id)
            .or_else(|| self.current_root_window_geometry(root_surface_id))
        else {
            return false;
        };
        let physical_geometry = self
            .presented_visual_root_window_geometry(root_surface_id)
            .unwrap_or(canonical_geometry);
        let Some(physical_rect) = self
            .presented_window_geometry(root_surface_id)
            .map(PresentedWindowGeometry::presented_rect)
            .or_else(|| self.presentation_rect_for_geometry(root_surface_id, physical_geometry))
        else {
            return false;
        };
        if let NormalRestoreTarget::UnknownSize { placement } = restore_target {
            if let Some(prepared) = prepared_tiled_detach
                && !self.commit_prepared_tiled_detach(prepared, None)
            {
                return false;
            }
            let horizontal_ratio =
                ((pointer_x - physical_rect.x()) / physical_rect.width().max(1.0)).clamp(0.0, 1.0);
            let vertical_offset = pointer_y - physical_rect.y();
            return self.begin_pending_normal_restore(
                root_surface_id,
                window_id,
                placement,
                PendingNormalRestorePolicy::InteractivePointer {
                    horizontal_ratio,
                    vertical_offset,
                    latest_pointer_x: pointer_x,
                    latest_pointer_y: pointer_y,
                    interaction_id: None,
                },
                canonical_geometry,
            );
        }
        let NormalRestoreTarget::Known(restore_geometry) = restore_target else {
            unreachable!("unknown restore geometry returned above")
        };
        let restore_rect = self
            .presentation_rect_for_geometry(root_surface_id, restore_geometry)
            .unwrap_or(physical_rect);
        let horizontal_ratio =
            ((pointer_x - physical_rect.x()) / physical_rect.width().max(1.0)).clamp(0.0, 1.0);
        let vertical_offset = pointer_y - physical_rect.y();
        let desired_x = pointer_x - horizontal_ratio * f64::from(restore_geometry.width);
        let desired_y = pointer_y - vertical_offset;
        let delta_x = (desired_x - restore_rect.x()).round() as i32;
        let delta_y = (desired_y - restore_rect.y()).round() as i32;
        let target = WindowGeometry::new(
            SurfacePlacement {
                local_x: restore_geometry.placement.local_x.saturating_add(delta_x),
                local_y: restore_geometry.placement.local_y.saturating_add(delta_y),
                ..restore_geometry.placement
            },
            restore_geometry.width,
            restore_geometry.height,
        );
        if let Some(prepared) = prepared_tiled_detach
            && !self.commit_prepared_tiled_detach(prepared, None)
        {
            return false;
        }
        self.restore_root_window_for_interaction(root_surface_id, target)
    }

    fn set_interaction_cursor_override(&mut self, kind: WindowInteractionKind) {
        let next = Some(InteractionCursorOverride {
            shape: InteractionCursorShape::for_window_interaction(kind),
        });
        if self.interaction_cursor_override == next {
            return;
        }
        self.interaction_cursor_override = next;
        self.advance_render_generation(RenderGenerationCause::CursorState);
        self.sync_cursor_visibility_request();
    }

    pub(in crate::compositor) fn clear_window_interaction_state(
        &mut self,
        reason: WindowInteractionEndReason,
    ) -> bool {
        self.pending_window_interaction_pointer = None;
        self.pending_floating_resize = None;
        self.resize_configure_lead.target = None;
        let interaction = self.window_interaction;
        let snapshot = interaction.map(WindowInteraction::debug_snapshot);
        let root_surface_id = snapshot.map(|snapshot| snapshot.root_surface_id);
        let pending_resize = root_surface_id.and_then(|surface_id| {
            self.resize_configure_flows.get(&surface_id).map(|flow| {
                (
                    flow.outstanding_count(),
                    flow.acked_uncaptured_count(),
                    flow.captured_count(),
                    flow.queued_latest(),
                    flow.final_pending(),
                )
            })
        });
        let visual_geometry = root_surface_id
            .and_then(|surface_id| self.current_visual_root_window_geometry(surface_id));
        let committed_geometry =
            root_surface_id.and_then(|surface_id| self.current_root_window_geometry(surface_id));
        resize_debug_log(|| {
            format!(
                "event=end reason={reason:?} interaction_id={} resize_interaction_id={} root={} kind={:?} source={:?} trigger_button={} trigger_serial={} drag_committed={} pending_resize={pending_resize:?} visual_geometry={visual_geometry:?} committed_geometry={committed_geometry:?}",
                snapshot.map_or_else(
                    || "none".to_string(),
                    |snapshot| snapshot.interaction_id.to_string()
                ),
                snapshot
                    .and_then(|snapshot| snapshot.resize_interaction_id)
                    .map_or_else(|| "none".to_string(), |id| id.to_string()),
                snapshot.map_or_else(
                    || "none".to_string(),
                    |snapshot| snapshot.root_surface_id.to_string()
                ),
                snapshot.map(|snapshot| snapshot.kind),
                snapshot.map(|snapshot| snapshot.source),
                snapshot
                    .and_then(|snapshot| snapshot.trigger_button)
                    .map_or_else(|| "none".to_string(), |button| button.to_string()),
                snapshot
                    .and_then(|snapshot| snapshot.trigger_serial)
                    .map_or_else(|| "none".to_string(), |serial| serial.to_string()),
                snapshot.is_some_and(|snapshot| snapshot.drag_committed),
            )
        });
        let had_interaction = self.window_interaction.take().is_some();
        self.clear_tiled_resize_state();
        let had_cursor_override = self.interaction_cursor_override.take().is_some();
        if had_cursor_override {
            if !matches!(
                reason,
                WindowInteractionEndReason::WorkspaceSwitch
                    | WindowInteractionEndReason::WorkAreaChange
            ) {
                self.advance_render_generation(RenderGenerationCause::CursorState);
            }
            self.sync_cursor_visibility_request();
        }
        self.resume_pending_pointer_constraint_activation();
        had_interaction || had_cursor_override
    }

    pub(in crate::compositor) fn interaction_cursor_override_active(&self) -> bool {
        self.compositor_cursor_override_shape().is_some()
    }

    pub(in crate::compositor) fn compositor_cursor_shape(
        &self,
    ) -> crate::cursor_theme::CompositorCursorShape {
        match self.compositor_cursor_override_shape() {
            None => crate::cursor_theme::CompositorCursorShape::Pointer,
            Some(InteractionCursorShape::Move) => crate::cursor_theme::CompositorCursorShape::Move,
            Some(InteractionCursorShape::ResizeHorizontal) => {
                crate::cursor_theme::CompositorCursorShape::ResizeHorizontal
            }
            Some(InteractionCursorShape::ResizeVertical) => {
                crate::cursor_theme::CompositorCursorShape::ResizeVertical
            }
            Some(InteractionCursorShape::ResizeDiagonalNwSe) => {
                crate::cursor_theme::CompositorCursorShape::ResizeDiagonalNwSe
            }
            Some(InteractionCursorShape::ResizeDiagonalNeSw) => {
                crate::cursor_theme::CompositorCursorShape::ResizeDiagonalNeSw
            }
        }
    }

    pub(in crate::compositor) fn allocate_window_interaction_id(&mut self) -> WindowInteractionId {
        self.next_window_interaction_id = self.next_window_interaction_id.saturating_add(1);
        WindowInteractionId::new(self.next_window_interaction_id.max(1))
    }

    pub(in crate::compositor) fn allocate_resize_interaction_id(&mut self) -> ResizeInteractionId {
        self.next_resize_interaction_id = self.next_resize_interaction_id.saturating_add(1);
        ResizeInteractionId::new(self.next_resize_interaction_id.max(1))
    }

    pub(in crate::compositor) fn held_pointer_press_for_surface_serial(
        &self,
        root_surface_id: u32,
        surface: &wl_surface::WlSurface,
        serial: u32,
    ) -> Result<PointerPress, HeldPointerPressRejection> {
        let press = self
            .held_pointer_buttons
            .iter()
            .find(|press| press.serial == serial)
            .ok_or(HeldPointerPressRejection::SerialNotHeld)?;
        let press_surface_id = compositor_surface_id(&press.surface);
        let requested_surface_id = compositor_surface_id(surface);
        if !press.surface.is_alive()
            || !surface.is_alive()
            || self.surface_resource_by_id(press_surface_id).is_none()
            || self.surface_resource_by_id(root_surface_id).is_none()
            || self.surface_resource_by_id(requested_surface_id).is_none()
        {
            return Err(HeldPointerPressRejection::DeadSurface);
        }
        if !press.surface.id().same_client_as(&surface.id()) {
            return Err(HeldPointerPressRejection::WrongClient);
        }
        if press.root_surface_id != root_surface_id
            || self.presentation_owner_root_for_surface(press_surface_id) != root_surface_id
            || self.presentation_owner_root_for_surface(requested_surface_id) != root_surface_id
        {
            return Err(HeldPointerPressRejection::WrongRoot);
        }
        let Some(window_id) = self.window_id_for_surface(root_surface_id) else {
            return Err(HeldPointerPressRejection::WrongWindow);
        };
        if press.window_id != Some(window_id) {
            return Err(HeldPointerPressRejection::WrongWindow);
        }
        let Some(grab) = self.implicit_pointer_grab.as_ref() else {
            return Err(HeldPointerPressRejection::ImplicitGrabMismatch);
        };
        let grab_surface_id = compositor_surface_id(&grab.surface);
        if !grab.surface.is_alive()
            || self.surface_resource_by_id(grab_surface_id).is_none()
            || grab.root_surface_id != root_surface_id
            || self.presentation_owner_root_for_surface(grab_surface_id) != root_surface_id
            || !grab.surface.id().same_client_as(&surface.id())
        {
            return Err(HeldPointerPressRejection::ImplicitGrabMismatch);
        }
        Ok(press.clone())
    }

    pub(in crate::compositor) fn window_frame_hit_at(
        &mut self,
        x: f64,
        y: f64,
    ) -> Option<WindowFrameHit> {
        if let Some((window_id, root_surface_id, hit)) = self.decoration_hit_at(x, y) {
            let kind = match hit {
                DecorationHit::Resize(edge) => {
                    WindowInteractionKind::Resize(resize_edges_for_decoration_edge(edge))
                }
                DecorationHit::Titlebar => WindowInteractionKind::Move,
                DecorationHit::Button(_) => return None,
            };
            return Some(WindowFrameHit {
                window_id,
                root_surface_id,
                kind,
                decoration_owned: true,
            });
        }
        if let Some(hit) = self.root_surface_hit_at(x, y) {
            if self
                .window(hit.window_id)
                .is_some_and(|window| !window.is_normal_x11_role())
            {
                return None;
            }
            let kind = window_frame_action_for_local_point(
                hit.local_x,
                hit.local_y,
                hit.width,
                hit.height,
            )?;
            return Some(WindowFrameHit {
                window_id: hit.window_id,
                root_surface_id: hit.root_surface_id,
                kind,
                decoration_owned: false,
            });
        }

        None
    }

    pub(in crate::compositor) fn update_window_interaction(&mut self, x: f64, y: f64) -> bool {
        let Some(interaction_id) = self.active_window_interaction_id() else {
            return false;
        };
        self.update_window_interaction_by_id(interaction_id, x, y)
    }

    pub(in crate::compositor) fn update_window_interaction_for_input(
        &mut self,
        x: f64,
        y: f64,
    ) -> InteractionUpdateOutcome {
        let Some(interaction_id) = self.active_window_interaction_id() else {
            return InteractionUpdateOutcome::NoChange;
        };
        self.update_window_interaction_by_id_for_input(interaction_id, x, y)
    }

    pub(in crate::compositor) fn update_window_interaction_by_id(
        &mut self,
        interaction_id: WindowInteractionId,
        x: f64,
        y: f64,
    ) -> bool {
        self.update_window_interaction_by_id_for_input(interaction_id, x, y)
            .changed()
    }

    pub(in crate::compositor) fn update_window_interaction_by_id_for_input(
        &mut self,
        interaction_id: WindowInteractionId,
        x: f64,
        y: f64,
    ) -> InteractionUpdateOutcome {
        let Some(interaction) = self.window_interaction else {
            return InteractionUpdateOutcome::NoChange;
        };
        if interaction.id != interaction_id {
            return InteractionUpdateOutcome::NoChange;
        }
        if self.has_pending_interactive_visual_work() {
            self.resize_flow_metrics
                .interactive_input_cycles_while_pending = self
                .resize_flow_metrics
                .interactive_input_cycles_while_pending
                .saturating_add(1);
        }
        if matches!(interaction.kind, WindowInteractionKind::Move) {
            if self.update_pending_normal_restore_pointer(
                interaction.root_surface_id,
                interaction_id,
                x,
                y,
            ) {
                self.resize_flow_metrics.raw_pointer_move_updates = self
                    .resize_flow_metrics
                    .raw_pointer_move_updates
                    .saturating_add(1);
                return InteractionUpdateOutcome::NoChange;
            }
            self.resize_flow_metrics.raw_pointer_move_updates = self
                .resize_flow_metrics
                .raw_pointer_move_updates
                .saturating_add(1);
            let replaced = self
                .pending_window_interaction_pointer
                .replace((interaction_id, x, y))
                .is_some();
            if replaced {
                self.resize_flow_metrics.pending_move_updates_replaced = self
                    .resize_flow_metrics
                    .pending_move_updates_replaced
                    .saturating_add(1);
            }
            return self.interaction_update_outcome(replaced);
        }
        let Some(interaction) = self.window_interaction else {
            return InteractionUpdateOutcome::NoChange;
        };
        let dx = (x - interaction.start_pointer_x).round() as i32;
        let dy = (y - interaction.start_pointer_y).round() as i32;
        let WindowInteractionKind::Resize(edges) = interaction.kind else {
            unreachable!("move interaction was handled above");
        };
        if interaction.tiled_resize {
            let replaced = self.pending_tiled_resize.is_some();
            if !self.apply_window_interaction_by_id(interaction_id, x, y) {
                return InteractionUpdateOutcome::NoChange;
            }
            return self.interaction_update_outcome(replaced);
        }
        if !interaction.drag_committed && !resize_drag_threshold_reached(edges, dx, dy) {
            return InteractionUpdateOutcome::NoChange;
        }
        let mut interaction = interaction;
        interaction.drag_committed = true;
        self.window_interaction = Some(interaction);

        let resize = interactive_resize_geometry(interaction, edges, dx, dy);
        let placement = SurfacePlacement {
            local_x: resize.x,
            local_y: resize.y,
            ..interaction.start_placement
        };
        let target = self.clamp_resize_geometry(
            interaction.root_surface_id,
            WindowGeometry::new(placement, resize.width, resize.height),
            edges,
        );
        self.resize_flow_metrics.raw_pointer_resize_updates = self
            .resize_flow_metrics
            .raw_pointer_resize_updates
            .saturating_add(1);
        // The configure side tracks the pointer on its own clock; the visual
        // side below may already show this geometry.
        self.resize_configure_lead.target = Some(PendingFloatingResize {
            interaction_id,
            surface_id: interaction.root_surface_id,
            geometry: target,
            edges,
        });
        if self
            .pending_floating_resize
            .is_some_and(|pending| pending.geometry == target)
            || (self.pending_floating_resize.is_none()
                && self.current_visual_root_window_geometry(interaction.root_surface_id)
                    == Some(target))
        {
            self.resize_flow_metrics.resize_updates_skipped_unchanged = self
                .resize_flow_metrics
                .resize_updates_skipped_unchanged
                .saturating_add(1);
            return InteractionUpdateOutcome::NoChange;
        }
        let replaced = self.pending_floating_resize.is_some();
        if replaced {
            self.resize_flow_metrics.pending_resize_updates_replaced = self
                .resize_flow_metrics
                .pending_resize_updates_replaced
                .saturating_add(1);
        }
        self.pending_floating_resize = Some(PendingFloatingResize {
            interaction_id,
            surface_id: interaction.root_surface_id,
            geometry: target,
            edges,
        });
        if self.send_pipelined_resize_configure_on_motion(interaction.root_surface_id) {
            return InteractionUpdateOutcome::NoChange;
        }
        resize_debug_log(|| {
            let timestamp_ns = crate::native::event_loop::monotonic_now_ns().unwrap_or_default();
            format!(
                "timestamp_ns={timestamp_ns} input_hardware_timestamp_usec={} event=update interaction_id={} root={} pointer=({x},{y}) delta=({dx},{dy}) drag_committed={} visual_applied=false target_geometry=({},{},{},{},{:?}) pending_frame_flush=true",
                self.last_pointer_motion_usec
                    .map_or_else(|| "none".to_string(), |timestamp| timestamp.to_string()),
                interaction.id.get(),
                interaction.root_surface_id,
                interaction.drag_committed,
                target.placement.local_x,
                target.placement.local_y,
                target.width,
                target.height,
                target.placement.root_mode,
            )
        });
        self.interaction_update_outcome(replaced)
    }

    fn interaction_update_outcome(&mut self, replaced: bool) -> InteractionUpdateOutcome {
        if replaced {
            InteractionUpdateOutcome::ReplacedPending
        } else {
            self.resize_flow_metrics
                .interactive_visual_work_queued_edges = self
                .resize_flow_metrics
                .interactive_visual_work_queued_edges
                .saturating_add(1);
            InteractionUpdateOutcome::QueuedNewVisualWork
        }
    }

    fn apply_window_interaction_by_id(
        &mut self,
        interaction_id: WindowInteractionId,
        x: f64,
        y: f64,
    ) -> bool {
        let Some(mut interaction) = self.window_interaction else {
            return false;
        };
        if interaction.id != interaction_id {
            return false;
        }
        let dx = (x - interaction.start_pointer_x).round() as i32;
        let dy = (y - interaction.start_pointer_y).round() as i32;

        match interaction.kind {
            WindowInteractionKind::Move => {
                let placement = SurfacePlacement {
                    local_x: interaction.start_placement.local_x + dx,
                    local_y: interaction.start_placement.local_y + dy,
                    ..interaction.start_placement
                };
                let geometry = WindowGeometry::new(
                    placement,
                    interaction.start_width,
                    interaction.start_height,
                );
                let compositor_managed_x11 =
                    self.window(interaction.window_id).is_some_and(|window| {
                        matches!(window.backend, WindowBackend::X11(_))
                            && window.kind == DesktopWindowKind::Managed
                            && window.is_normal_x11_role()
                            && window.x11_placement_policy
                                == Some(X11PlacementPolicy::CompositorManaged)
                    });
                let first_move_trace = !interaction.first_move_geometry_logged
                    && compositor_debug_surface_logging_enabled();
                let render_placement_before = first_move_trace
                    .then(|| {
                        self.renderable_surfaces
                            .iter()
                            .find(|surface| surface.surface_id == interaction.root_surface_id)
                            .and_then(|surface| surface.render_placement)
                    })
                    .flatten();
                let moved = if compositor_managed_x11 {
                    self.set_x11_frame_geometry_and_surface_placement_with_cause(
                        interaction.window_id,
                        geometry,
                        X11GeometryAuthoritySource::InteractiveMove,
                        RenderGenerationCause::WindowMove,
                    )
                } else {
                    self.set_surface_placement_with_cause(
                        interaction.root_surface_id,
                        placement,
                        RenderGenerationCause::WindowMove,
                    )
                };
                if moved && first_move_trace {
                    let committed_xdg_window_geometry = self
                        .effective_xdg_window_geometry(interaction.root_surface_id)
                        .map(|geometry| geometry.geometry);
                    let derived_root_render_placement =
                        super::window_resize::derive_root_render_placement(
                            placement,
                            committed_xdg_window_geometry,
                        );
                    let actual_root_render_placement = self
                        .renderable_surfaces
                        .iter()
                        .find(|surface| surface.surface_id == interaction.root_surface_id)
                        .map(|surface| surface.render_placement.unwrap_or(surface.placement));
                    let render_placement_after = self
                        .renderable_surfaces
                        .iter()
                        .find(|surface| surface.surface_id == interaction.root_surface_id)
                        .map(|surface| surface.render_placement);
                    let x11_materialized_client_rect = self
                        .window(interaction.window_id)
                        .and_then(|window| window.x11_materialized_client_rect);
                    let visual_geometry_owner_present = self
                        .toplevel_visual_geometries
                        .contains_key(&interaction.root_surface_id)
                        || self
                            .toplevel_surfaces
                            .contains_key(&interaction.root_surface_id);
                    let active_resize_present = self
                        .active_toplevel_resizes
                        .contains_key(&interaction.root_surface_id);
                    let output_origins =
                        self.interaction_debug_surface_output_origins(interaction.root_surface_id);
                    let dx = (x - interaction.start_pointer_x).round() as i32;
                    let dy = (y - interaction.start_pointer_y).round() as i32;
                    eprintln!(
                        "oblivion-one compositor: event=window_interaction_first_move root_surface_id={} start_placement={:?} start_pointer=({}, {}) current_pointer=({}, {}) delta=({}, {}) target_canonical_placement={:?} x11_materialized_client_rect={:?} derived_root_render_placement={:?} render_placement_before={:?} render_placement_after={:?} resolved_root_render_placement={:?} resolved_root_output_origin={:?} resolved_child_output_origin={:?} visual_geometry_owner_present={} active_resize_present={}",
                        interaction.root_surface_id,
                        interaction.start_placement,
                        interaction.start_pointer_x,
                        interaction.start_pointer_y,
                        x,
                        y,
                        dx,
                        dy,
                        placement,
                        x11_materialized_client_rect,
                        derived_root_render_placement,
                        render_placement_before,
                        render_placement_after,
                        actual_root_render_placement,
                        output_origins.root_output_origin,
                        output_origins.first_child_output_origin,
                        visual_geometry_owner_present,
                        active_resize_present,
                    );
                    interaction.first_move_geometry_logged = true;
                    self.window_interaction = Some(interaction);
                }
                if moved
                    && self
                        .window(interaction.window_id)
                        .is_some_and(|window| matches!(window.backend, WindowBackend::X11(_)))
                {
                    if !compositor_managed_x11 {
                        self.set_x11_frame_geometry_from_source(
                            interaction.window_id,
                            geometry,
                            X11GeometryAuthoritySource::InteractiveMove,
                        );
                    }
                    self.queue_backend_configure(
                        interaction.window_id,
                        geometry,
                        self.window(interaction.window_id)
                            .map(|window| window.state.mode())
                            .unwrap_or(ToplevelMode::Normal),
                        false,
                    );
                }
                moved
            }
            WindowInteractionKind::Resize(edges) if interaction.tiled_resize => {
                if !interaction.drag_committed && !resize_drag_threshold_reached(edges, dx, dy) {
                    return false;
                }
                interaction.drag_committed = true;
                self.window_interaction = Some(interaction);
                self.update_pending_tiled_resize(interaction, x, y)
            }
            WindowInteractionKind::Resize(_) => {
                unreachable!("floating resize geometry is applied during frame preparation")
            }
        }
    }

    fn flush_pending_window_interaction(&mut self, terminal: bool) -> bool {
        let Some((interaction_id, x, y)) = self.pending_window_interaction_pointer.take() else {
            return false;
        };
        let Some(interaction) = self.window_interaction else {
            self.resize_flow_metrics.floating_geometry_stale_drops = self
                .resize_flow_metrics
                .floating_geometry_stale_drops
                .saturating_add(1);
            return false;
        };
        if interaction.id != interaction_id
            || !matches!(interaction.kind, WindowInteractionKind::Move)
        {
            self.resize_flow_metrics.floating_geometry_stale_drops = self
                .resize_flow_metrics
                .floating_geometry_stale_drops
                .saturating_add(1);
            return false;
        }
        if terminal {
            self.resize_flow_metrics.floating_geometry_terminal_flushes = self
                .resize_flow_metrics
                .floating_geometry_terminal_flushes
                .saturating_add(1);
        } else {
            self.resize_flow_metrics.floating_geometry_frame_flushes = self
                .resize_flow_metrics
                .floating_geometry_frame_flushes
                .saturating_add(1);
        }
        let applied = self.apply_window_interaction_by_id(interaction_id, x, y);
        if applied {
            self.resize_flow_metrics.move_updates_applied = self
                .resize_flow_metrics
                .move_updates_applied
                .saturating_add(1);
        } else {
            self.resize_flow_metrics.move_updates_skipped_unchanged = self
                .resize_flow_metrics
                .move_updates_skipped_unchanged
                .saturating_add(1);
        }
        applied
    }

    /// A client-led resize of a client that answers configures slower than a
    /// refresh (Electron/Chromium apps keep several in flight) gets the
    /// pointer's target on motion, at most every half refresh, as KWin
    /// does. Waiting for render admission instead leaves the newest
    /// configure the client holds up to a composite old when it starts its
    /// next frame. Fast clients keep admission timing: they answer within
    /// the refresh, so extra configures would only make them draw twice.
    fn send_pipelined_resize_configure_on_motion(&mut self, surface_id: u32) -> bool {
        let pipelined = self.client_led_resize_surface(surface_id)
            && self.resize_configure_lead.pipelined(surface_id);
        if let Some(flow) = self.resize_configure_flows.get_mut(&surface_id) {
            flow.set_pipelined(pipelined);
        }
        if !pipelined {
            return false;
        }
        let now_ns = crate::native::event_loop::monotonic_now_ns().unwrap_or_default();
        if now_ns.saturating_sub(self.resize_configure_lead.motion_sent_ns)
            < self.resize_configure_lead.motion_configure_interval_ns()
        {
            return false;
        }
        if !self.flush_pending_floating_resize(false) {
            return false;
        }
        if !self.flush_pending_resize_configure() {
            return false;
        }
        self.resize_configure_lead.motion_sent_ns = now_ns;
        self.resize_flow_metrics.motion_configures_sent = self
            .resize_flow_metrics
            .motion_configures_sent
            .saturating_add(1);
        true
    }

    pub(in crate::compositor) fn has_pending_floating_interaction_geometry(&self) -> bool {
        self.pending_window_interaction_pointer.is_some() || self.pending_floating_resize.is_some()
    }

    fn flush_pending_floating_resize(&mut self, terminal: bool) -> bool {
        let Some(pending) = self.pending_floating_resize.take() else {
            return false;
        };
        let Some(interaction) = self.window_interaction else {
            self.resize_flow_metrics.floating_geometry_stale_drops = self
                .resize_flow_metrics
                .floating_geometry_stale_drops
                .saturating_add(1);
            return false;
        };
        if interaction.id != pending.interaction_id
            || interaction.root_surface_id != pending.surface_id
            || interaction.tiled_resize
            || !matches!(interaction.kind, WindowInteractionKind::Resize(_))
        {
            self.resize_flow_metrics.floating_geometry_stale_drops = self
                .resize_flow_metrics
                .floating_geometry_stale_drops
                .saturating_add(1);
            return false;
        }
        if terminal {
            self.resize_flow_metrics.floating_geometry_terminal_flushes = self
                .resize_flow_metrics
                .floating_geometry_terminal_flushes
                .saturating_add(1);
        } else {
            self.resize_flow_metrics.floating_geometry_frame_flushes = self
                .resize_flow_metrics
                .floating_geometry_frame_flushes
                .saturating_add(1);
        }
        let resize_interaction_id = interaction
            .resize_interaction_id
            .expect("resize interaction has an ID");
        // Client-led: only the configure moves; the visual follows the
        // committed size. A preview already active (policy flipped mid-drag)
        // keeps its owner until the interaction ends.
        let client_led = self.client_led_resize_surface(pending.surface_id);
        let applied = if client_led {
            if !terminal && self.resize_configure_lead_defers_admission(pending.surface_id) {
                if self.resize_configure_lead.target.is_some() {
                    self.resize_configure_lead.unserviced_admissions = 1;
                }
            } else {
                self.resize_configure_lead.target = None;
                self.queue_resize_configure_target(
                    pending.surface_id,
                    pending.geometry,
                    pending.edges,
                    resize_interaction_id,
                );
            }
            true
        } else if !terminal && self.resize_configure_lead_defers_admission(pending.surface_id) {
            // The lead timer sends the configure; admission only moves the
            // preview. Count it so an absent timer hands the configure back.
            if self.resize_configure_lead.target.is_some() {
                self.resize_configure_lead.unserviced_admissions = 1;
            }
            let geometry =
                self.clamp_resize_geometry(pending.surface_id, pending.geometry, pending.edges);
            self.preview_resize_root_window_to(
                pending.surface_id,
                geometry.width,
                geometry.height,
                geometry.placement,
                pending.edges,
                resize_interaction_id,
            )
        } else {
            self.resize_configure_lead.target = None;
            self.queue_resize_root_window_to(
                pending.surface_id,
                pending.geometry.width,
                pending.geometry.height,
                pending.geometry.placement,
                pending.edges,
                resize_interaction_id,
            )
        };
        if applied {
            self.resize_flow_metrics.resize_updates_applied = self
                .resize_flow_metrics
                .resize_updates_applied
                .saturating_add(1);
        } else {
            self.resize_flow_metrics.resize_updates_skipped_unchanged = self
                .resize_flow_metrics
                .resize_updates_skipped_unchanged
                .saturating_add(1);
        }
        applied
    }

    fn flush_pending_floating_interaction_geometry_with_context(&mut self, terminal: bool) -> bool {
        let moved = self.flush_pending_window_interaction(terminal);
        let resized = self.flush_pending_floating_resize(terminal);
        moved || resized
    }

    pub(in crate::compositor) fn flush_pending_floating_interaction_geometry(&mut self) -> bool {
        self.flush_pending_floating_interaction_geometry_with_context(false)
    }

    pub(in crate::compositor) fn end_window_interaction(&mut self) {
        let Some(interaction_id) = self.active_window_interaction_id() else {
            return;
        };
        self.end_window_interaction_by_id_with_reason(
            interaction_id,
            WindowInteractionEndReason::ExplicitEnd,
        );
    }

    pub(in crate::compositor) fn cancel_window_interaction(
        &mut self,
        reason: WindowInteractionEndReason,
    ) -> bool {
        if self.window_interaction.is_none() && self.interaction_cursor_override.is_none() {
            return false;
        }
        if let Some(interaction) = self.window_interaction {
            return self.end_window_interaction_by_id_with_reason(interaction.id, reason);
        }
        let visual_root_surface_id = self
            .window_interaction
            .map(|interaction| interaction.root_surface_id);
        let cleared = self.clear_window_interaction_state(reason);
        if cleared {
            self.refresh_pointer_focus_after_window_interaction(visual_root_surface_id);
        }
        cleared
    }

    pub(in crate::compositor) fn refresh_pointer_focus_after_window_interaction(
        &mut self,
        visual_root_surface_id: Option<u32>,
    ) {
        self.window_interaction_release_metrics
            .window_interaction_post_terminal_pointer_refreshes = self
            .window_interaction_release_metrics
            .window_interaction_post_terminal_pointer_refreshes
            .saturating_add(1);
        self.refresh_pointer_focus_at_last_position_for_visual_root(visual_root_surface_id);
    }

    pub(in crate::compositor) fn end_window_interaction_by_id_with_reason(
        &mut self,
        interaction_id: WindowInteractionId,
        reason: WindowInteractionEndReason,
    ) -> bool {
        let interaction = self.window_interaction;
        if interaction.is_none_or(|interaction| interaction.id != interaction_id) {
            return false;
        }
        let user_final = matches!(
            reason,
            WindowInteractionEndReason::TriggerButtonRelease
                | WindowInteractionEndReason::ExplicitEnd
        );
        if user_final && interaction.is_some_and(|interaction| interaction.tiled_resize) {
            let _ = self.flush_pending_tiled_resize();
        }
        if user_final {
            let _ = self.flush_pending_floating_interaction_geometry_with_context(true);
        }
        if let Some(interaction) = interaction
            && interaction.drag_committed
            && let WindowInteractionKind::Resize(edges) = interaction.kind
        {
            if let Some(final_visual) =
                self.current_visual_root_window_geometry(interaction.root_surface_id)
            {
                self.set_surface_placement_with_cause(
                    interaction.root_surface_id,
                    final_visual.placement,
                    RenderGenerationCause::WindowResize,
                );
            }
            self.send_resize_end_configure(
                interaction.root_surface_id,
                edges,
                interaction
                    .resize_interaction_id
                    .expect("resize interaction has an ID"),
            );
        }
        if let Some(interaction) = interaction
            && compositor_debug_surface_logging_enabled()
        {
            eprintln!(
                "oblivion-one compositor: window_interaction end id={} root={} source={:?} kind={:?} trigger_button={:?} trigger_serial={:?}",
                interaction.id.get(),
                interaction.root_surface_id,
                interaction.source,
                interaction.kind,
                interaction.trigger_button,
                interaction.trigger_serial,
            );
        }
        let client_owned_terminal_release = matches!(
            (
                reason,
                interaction.map(|interaction| interaction.source.trigger_release_delivery())
            ),
            (
                WindowInteractionEndReason::TriggerButtonRelease,
                Some(TriggerReleaseDelivery::ClientOwned)
            )
        );
        let visual_root_surface_id = interaction.map(|interaction| interaction.root_surface_id);
        self.clear_window_interaction_state(reason);
        if client_owned_terminal_release {
            self.window_interaction_terminal_refresh_pending = true;
            self.window_interaction_terminal_refresh_root_surface_id = visual_root_surface_id;
        } else {
            self.refresh_pointer_focus_after_window_interaction(visual_root_surface_id);
        }
        true
    }

    pub(in crate::compositor) fn end_window_interaction_for_button(
        &mut self,
        button: u32,
    ) -> WindowInteractionButtonRelease {
        let Some(interaction) = self.window_interaction else {
            return WindowInteractionButtonRelease::NotInteractionTrigger;
        };
        if interaction.trigger_button != Some(button) {
            return WindowInteractionButtonRelease::NotInteractionTrigger;
        }
        let context = WindowInteractionReleaseContext {
            interaction_id: interaction.id,
            source: interaction.source,
            trigger_button: button,
            trigger_serial: interaction.trigger_serial,
            original_surface_id: interaction.pointer_motion_surface_id,
            original_root_surface_id: interaction.root_surface_id,
        };
        let delivery = interaction.source.trigger_release_delivery();
        if !self.end_window_interaction_by_id_with_reason(
            interaction.id,
            WindowInteractionEndReason::TriggerButtonRelease,
        ) {
            return WindowInteractionButtonRelease::NotInteractionTrigger;
        }
        self.window_interaction_release_metrics
            .window_interaction_trigger_releases = self
            .window_interaction_release_metrics
            .window_interaction_trigger_releases
            .saturating_add(1);
        let held_button_count = self.held_pointer_buttons.len();
        let implicit_grab_surface_id = self
            .implicit_pointer_grab
            .as_ref()
            .map(|grab| compositor_surface_id(&grab.surface));
        if delivery == TriggerReleaseDelivery::CompositorOwned {
            self.window_interaction_release_metrics
                .window_interaction_compositor_releases_consumed = self
                .window_interaction_release_metrics
                .window_interaction_compositor_releases_consumed
                .saturating_add(1);
            self.record_window_interaction_release(WindowInteractionReleaseDebugRecord {
                interaction_id: context.interaction_id.get(),
                source: context.source,
                trigger_button: context.trigger_button,
                trigger_serial: context.trigger_serial,
                original_surface_id: context.original_surface_id,
                release_target_surface_id: None,
                delivery,
                held_button_count_before: held_button_count,
                held_button_count_after: held_button_count,
                implicit_grab_surface_id_before: implicit_grab_surface_id,
                implicit_grab_surface_id_after: implicit_grab_surface_id,
            });
        }
        WindowInteractionButtonRelease::Ended { delivery, context }
    }

    fn record_window_interaction_release(&mut self, record: WindowInteractionReleaseDebugRecord) {
        self.window_interaction_release_debug.push_back(record);
        while self.window_interaction_release_debug.len()
            > MAX_WINDOW_INTERACTION_RELEASE_DEBUG_RECORDS
        {
            self.window_interaction_release_debug.pop_front();
        }
    }

    pub(in crate::compositor) fn record_client_owned_window_interaction_release(
        &mut self,
        context: WindowInteractionReleaseContext,
        release_target_surface_id: Option<u32>,
        held_button_count_before: usize,
        held_button_count_after: usize,
        implicit_grab_surface_id_before: Option<u32>,
        implicit_grab_surface_id_after: Option<u32>,
    ) {
        self.record_window_interaction_release(WindowInteractionReleaseDebugRecord {
            interaction_id: context.interaction_id.get(),
            source: context.source,
            trigger_button: context.trigger_button,
            trigger_serial: context.trigger_serial,
            original_surface_id: context.original_surface_id,
            release_target_surface_id,
            delivery: TriggerReleaseDelivery::ClientOwned,
            held_button_count_before,
            held_button_count_after,
            implicit_grab_surface_id_before,
            implicit_grab_surface_id_after,
        });
    }

    pub(in crate::compositor) fn window_interaction_release_metrics(
        &self,
    ) -> WindowInteractionReleaseMetrics {
        self.window_interaction_release_metrics
    }

    pub(in crate::compositor) fn window_interaction_release_debug_records(
        &self,
    ) -> Vec<WindowInteractionReleaseDebugRecord> {
        self.window_interaction_release_debug
            .iter()
            .copied()
            .collect()
    }

    pub(in crate::compositor) fn window_interaction_active(&self) -> bool {
        self.window_interaction.is_some()
    }

    pub(in crate::compositor) fn active_window_interaction_id(
        &self,
    ) -> Option<WindowInteractionId> {
        self.window_interaction.map(|interaction| interaction.id)
    }

    pub(in crate::compositor) fn active_window_interaction_trigger_button(&self) -> Option<u32> {
        self.window_interaction
            .and_then(|interaction| interaction.trigger_button)
    }

    pub(in crate::compositor) fn reconcile_window_interaction_trigger(
        &mut self,
        trigger_pressed: bool,
    ) -> bool {
        let Some(interaction) = self.window_interaction else {
            return false;
        };
        if interaction.trigger_button.is_none() || trigger_pressed {
            return false;
        }
        resize_debug_log(|| {
            format!(
                "event=invariant_violation type=trigger_not_held interaction_id={} trigger_button={}",
                interaction.id.get(),
                interaction.trigger_button.unwrap_or_default(),
            )
        });
        self.end_window_interaction_by_id_with_reason(
            interaction.id,
            WindowInteractionEndReason::TriggerButtonNoLongerHeld,
        )
    }

    pub(in crate::compositor) fn window_interaction_debug_snapshot(
        &self,
    ) -> Option<WindowInteractionDebugSnapshot> {
        self.window_interaction
            .map(WindowInteraction::debug_snapshot)
    }
}

const fn x11_button_to_evdev(button: u32) -> Option<u32> {
    match button {
        0 => None,
        1 => Some(0x110),
        2 => Some(0x112),
        3 => Some(0x111),
        _ => Some(u32::MAX),
    }
}

pub(in crate::compositor) fn window_interaction_allowed_for_mode(
    mode: ToplevelMode,
    kind: WindowInteractionKind,
) -> bool {
    match mode {
        ToplevelMode::Normal => true,
        ToplevelMode::Maximized => matches!(kind, WindowInteractionKind::Move),
        ToplevelMode::Fullscreen => false,
    }
}

fn log_begin_rejection(state: &CompositorState, begin: BeginWindowInteraction, reason: &str) {
    let active = state.window_interaction_debug_snapshot();
    resize_debug_log(|| format_begin_rejection(reason, begin, active));
}

fn log_xdg_pointer_press_admission(
    serial: u32,
    kind: WindowInteractionKind,
    press: Option<&PointerPress>,
    rejection: Option<HeldPointerPressRejection>,
) {
    let (outcome, reason) = rejection.map_or(("accepted", "held_serial"), |reason| {
        ("rejected", reason.label())
    });
    resize_debug_log(|| {
        format!(
            "event=xdg_pointer_press_admission outcome={outcome} reason={reason} serial={serial} kind={kind:?} button={} root={} window={} surface={}",
            press.map_or_else(|| "none".to_string(), |press| press.button.to_string()),
            press.map_or_else(
                || "none".to_string(),
                |press| press.root_surface_id.to_string()
            ),
            press
                .and_then(|press| press.window_id)
                .map_or_else(|| "none".to_string(), |window_id| format!("{window_id:?}")),
            press.map_or_else(
                || "none".to_string(),
                |press| compositor_surface_id(&press.surface).to_string()
            ),
        )
    });
}

pub(in crate::compositor) fn format_begin_rejection(
    reason: &str,
    begin: BeginWindowInteraction,
    active: Option<WindowInteractionDebugSnapshot>,
) -> String {
    let active_fields = active.map_or_else(
        || {
            "active_interaction_id=none active_root=none active_kind=none active_trigger_button=none active_drag_committed=false".to_string()
        },
        |active| {
            format!(
                "active_interaction_id={} active_root={} active_kind={:?} active_trigger_button={} active_drag_committed={}",
                active.interaction_id,
                active.root_surface_id,
                active.kind,
                active
                    .trigger_button
                    .map_or_else(|| "none".to_string(), |button| button.to_string()),
                active.drag_committed,
            )
        },
    );
    format!(
        "event=begin reason={reason} root={} motion_target={} source={:?} kind={:?} trigger_button={} trigger_serial={} pointer=({},{}) {active_fields}",
        begin.root_surface_id,
        begin
            .pointer_motion_surface_id
            .map_or_else(|| "none".to_string(), |id| id.to_string()),
        begin.source,
        begin.kind,
        begin
            .trigger_button
            .map_or_else(|| "none".to_string(), |button| button.to_string()),
        begin
            .trigger_serial
            .map_or_else(|| "none".to_string(), |serial| serial.to_string()),
        begin.x,
        begin.y,
    )
}

fn log_begin_rejection_without_target(
    reason: &str,
    x: f64,
    y: f64,
    kind: WindowInteractionKind,
    source: WindowInteractionSource,
    trigger_button: u32,
) {
    resize_debug_log(|| {
        format!(
            "event=begin reason={reason} root=none motion_target=none source={source:?} kind={kind:?} trigger_button={} trigger_serial=none pointer=({x},{y}) active_interaction_id=none active_root=none active_kind=none active_trigger_button=none active_drag_committed=false",
            if trigger_button == 0 {
                "none".to_string()
            } else {
                trigger_button.to_string()
            },
        )
    });
}
