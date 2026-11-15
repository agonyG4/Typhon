use super::*;

impl CompositorState {
    pub(in crate::compositor) fn take_pending_resize_commit_placement(
        &self,
        surface_id: u32,
        pending: &PendingSurfaceBuffer,
    ) -> io::Result<Option<SurfacePlacement>> {
        let Some(resize) = pending.resize_commit.as_deref().copied() else {
            return Ok(None);
        };
        let buffer_width = pending.data.width()?;
        let buffer_height = pending.data.height()?;
        let committed_size = self.committed_logical_resize_size(
            surface_id,
            resize.effective_xdg_window_geometry,
            pending.surface_size,
            Some(BufferSize {
                width: buffer_width,
                height: buffer_height,
            }),
        );
        let placement =
            resize.placement_for_committed_size(committed_size.width, committed_size.height);
        if compositor_debug_surface_logging_enabled() {
            eprintln!(
                "oblivion-one compositor: resize commit surface={surface_id} decision=accepted serial={} requested={}x{} actual={}x{} placement={},{}",
                resize.serial,
                resize.width,
                resize.height,
                committed_size.width,
                committed_size.height,
                placement.local_x,
                placement.local_y,
            );
        }
        Ok(Some(placement))
    }

    pub(in crate::compositor) fn ack_xdg_surface_configure(
        &mut self,
        surface_id: u32,
        acknowledgement: XdgConfigureAck,
    ) {
        let serial = acknowledgement.acknowledged_serial;
        let transition_configure_consumed = self
            .toplevel_visual_geometries
            .get(&surface_id)
            .and_then(|visual| visual.xdg_mode_transition_fence)
            .is_some_and(|fence| acknowledgement.consumed_configure(fence.configure_serial));
        if transition_configure_consumed
            && let Some(visual) = self.toplevel_visual_geometries.get_mut(&surface_id)
            && let Some(fence) = visual.xdg_mode_transition_fence.as_mut()
            && fence.ack_commit_sequence_floor.is_none()
        {
            fence.ack_commit_sequence_floor =
                Some(SurfaceCommitSequence(self.next_surface_commit_sequence));
        }
        if transition_configure_consumed
            && let Some(pending) = self.pending_normal_restores.get(&surface_id)
            && acknowledgement.consumed_configure(pending.configure_serial)
            && compositor_debug_surface_logging_enabled()
        {
            let boundary = self
                .toplevel_visual_geometries
                .get(&surface_id)
                .and_then(|visual| visual.xdg_mode_transition_fence)
                .and_then(|fence| fence.ack_commit_sequence_floor)
                .map_or_else(|| "none".to_string(), |floor| floor.get().to_string());
            eprintln!(
                "oblivion-one compositor: event=normal_restore_ack_boundary root_surface_id={surface_id} configure_serial={} acked_serial={serial} ack_commit_sequence_floor={boundary}",
                pending.configure_serial,
            );
        }
        if !self.toplevel_surfaces.contains_key(&surface_id) {
            if compositor_debug_surface_logging_enabled() {
                eprintln!(
                    "oblivion-one compositor: resize_flow surface={surface_id} acked_serial={serial} decision=acked reason=matched_other_configure"
                );
            }
            return;
        }
        let had_uncaptured_ack = self
            .resize_configure_flows
            .get(&surface_id)
            .is_some_and(ResizeConfigureFlow::has_acked_uncaptured);
        let captures_pending = self
            .resize_configure_flows
            .get(&surface_id)
            .map_or(0, ResizeConfigureFlow::captured_count);
        let resize_decision = self
            .resize_configure_flows
            .get_mut(&surface_id)
            .map_or(ResizeAckDecision::Unknown, |flow| flow.ack(serial));
        let serial_state = self.xdg_configure_serials.entry(surface_id).or_default();
        let matched_other = resize_decision == ResizeAckDecision::Unknown
            && serial == serial_state.latest_sent
            && serial > serial_state.latest_acked;
        let decision = if matched_other {
            "matched_other_configure"
        } else {
            match resize_decision {
                ResizeAckDecision::Matched => "matched_in_flight",
                ResizeAckDecision::Duplicate => "duplicate_serial",
                ResizeAckDecision::Stale => "stale_serial",
                ResizeAckDecision::Unknown if serial <= serial_state.latest_sent => "stale_serial",
                ResizeAckDecision::Unknown => "unknown_serial",
            }
        };
        if matched_other || resize_decision == ResizeAckDecision::Matched {
            serial_state.latest_acked = serial_state.latest_acked.max(serial);
        }
        match resize_decision {
            ResizeAckDecision::Matched => {
                self.resize_flow_metrics.acks_matched =
                    self.resize_flow_metrics.acks_matched.saturating_add(1);
                if had_uncaptured_ack {
                    self.resize_flow_metrics.resize_acks_replaced_uncaptured = self
                        .resize_flow_metrics
                        .resize_acks_replaced_uncaptured
                        .saturating_add(1);
                }
                if captures_pending > 0 {
                    self.resize_flow_metrics
                        .resize_acks_preserved_while_captures_pending = self
                        .resize_flow_metrics
                        .resize_acks_preserved_while_captures_pending
                        .saturating_add(1);
                }
            }
            ResizeAckDecision::Stale | ResizeAckDecision::Duplicate => {
                self.resize_flow_metrics.acks_stale =
                    self.resize_flow_metrics.acks_stale.saturating_add(1);
            }
            ResizeAckDecision::Unknown => {
                if !matched_other
                    && serial_state.latest_sent != 0
                    && serial > serial_state.latest_sent
                {
                    self.resize_flow_metrics.acks_unknown =
                        self.resize_flow_metrics.acks_unknown.saturating_add(1);
                } else if !matched_other {
                    self.resize_flow_metrics.acks_stale =
                        self.resize_flow_metrics.acks_stale.saturating_add(1);
                }
            }
        }
        let sequence = self
            .resize_configure_flows
            .get(&surface_id)
            .and_then(ResizeConfigureFlow::in_flight_sequence);
        self.resize_flow_debug_event(
            "configure_acked",
            surface_id,
            None,
            Some(serial),
            sequence,
            self.active_toplevel_resizes.contains_key(&surface_id),
            self.current_visual_root_window_geometry(surface_id)
                .or_else(|| self.current_root_window_geometry(surface_id)),
        );
        if compositor_debug_surface_logging_enabled() {
            eprintln!(
                "oblivion-one compositor: resize_flow surface={surface_id} acked_serial={serial} decision={} reason={decision}",
                if resize_decision == ResizeAckDecision::Matched || matched_other {
                    "acked"
                } else {
                    "ignored"
                },
            );
        }
        if resize_decision == ResizeAckDecision::Matched {
            self.flush_pending_resize_configure();
        }
    }

    pub(in crate::compositor) fn capture_acked_resize_for_surface_commit(
        &mut self,
        surface_id: u32,
    ) -> Option<ResizeCommitSnapshot> {
        if !self.toplevel_surfaces.contains_key(&surface_id) {
            return None;
        }
        self.next_surface_commit_sequence = self.next_surface_commit_sequence.saturating_add(1);
        let commit_sequence = self.next_surface_commit_sequence;
        let snapshot = self
            .resize_configure_flows
            .get_mut(&surface_id)
            .and_then(|flow| flow.capture(commit_sequence));
        if let Some(snapshot) = snapshot {
            if snapshot.resizing {
                self.resize_configure_lead
                    .note_response(surface_id, snapshot.emitted_at.elapsed());
                if self.resize_configure_lead.awaiting_start_ns.is_some() {
                    let now_ns = crate::native::event_loop::monotonic_now_ns().unwrap_or_default();
                    self.resize_configure_lead
                        .note_lead_outcome(surface_id, now_ns);
                }
            }
            self.resize_flow_metrics.commits_captured =
                self.resize_flow_metrics.commits_captured.saturating_add(1);
            self.update_resize_captures_pending_metrics(surface_id);
            self.resize_flow_debug_event(
                "commit_captured",
                surface_id,
                None,
                Some(snapshot.serial),
                Some(snapshot.sequence),
                snapshot.resizing,
                Some(WindowGeometry::new(
                    snapshot.placement,
                    snapshot.width,
                    snapshot.height,
                )),
            );
            if compositor_debug_surface_logging_enabled() {
                eprintln!(
                    "oblivion-one compositor: resize_capture surface={surface_id} serial={} sequence={} commit_sequence={} content_size={:?} size_source=pending effective_xdg_geometry={:?} captured_pending={}",
                    snapshot.serial,
                    snapshot.sequence,
                    snapshot.commit_sequence,
                    snapshot.committed_size,
                    self.effective_xdg_window_geometry(surface_id)
                        .map(|geometry| geometry.geometry),
                    self.resize_configure_flows
                        .get(&surface_id)
                        .map_or(0, ResizeConfigureFlow::captured_count),
                );
            }
        }
        snapshot
    }

    pub(in crate::compositor) fn snapshot_resize_commit_for_buffer(
        &self,
        surface_id: u32,
        snapshot: ResizeCommitSnapshot,
        pending: &PendingSurfaceBuffer,
        _window_geometry: Option<XdgWindowGeometry>,
    ) -> ResizeCommitSnapshot {
        let raw_buffer_size = || {
            Some(BufferSize {
                width: pending.data.width().ok()?,
                height: pending.data.height().ok()?,
            })
        };
        self.snapshot_resize_commit_for_pending_buffer_size(
            surface_id,
            snapshot,
            pending.data.buffer_id().get(),
            _window_geometry,
            pending.surface_size,
            raw_buffer_size(),
        )
    }

    pub(in crate::compositor) fn snapshot_resize_commit_for_pending_buffer_size(
        &self,
        surface_id: u32,
        snapshot: ResizeCommitSnapshot,
        buffer_id: u64,
        _window_geometry: Option<XdgWindowGeometry>,
        surface_size: Option<BufferSize>,
        raw_buffer_size: Option<BufferSize>,
    ) -> ResizeCommitSnapshot {
        let snapshot = snapshot.with_buffer_id(buffer_id);
        let committed_size =
            self.committed_logical_resize_size(surface_id, None, surface_size, raw_buffer_size);
        snapshot.with_committed_size(committed_size.width, committed_size.height)
    }

    pub(in crate::compositor) fn committed_logical_resize_size(
        &self,
        surface_id: u32,
        _commit_window_geometry: Option<XdgWindowGeometry>,
        surface_size: Option<BufferSize>,
        raw_buffer_size: Option<BufferSize>,
    ) -> BufferSize {
        if self.committed_xdg_geometry_is_invalid(surface_id) {
            return BufferSize {
                width: 0,
                height: 0,
            };
        }
        self.effective_xdg_window_geometry(surface_id)
            .map(|effective| effective.geometry)
            .map(|geometry| BufferSize {
                width: geometry.width as u32,
                height: geometry.height as u32,
            })
            .or(surface_size)
            .or(raw_buffer_size)
            .unwrap_or(BufferSize {
                width: 1,
                height: 1,
            })
    }

    pub(in crate::compositor) fn current_committed_surface_content_size(
        &self,
        surface_id: u32,
    ) -> Option<BufferSize> {
        self.renderable_surfaces
            .iter()
            .find(|surface| surface.surface_id == surface_id)
            .map(|surface| {
                BufferSize::new(surface.width, surface.height).unwrap_or(BufferSize {
                    width: surface.width,
                    height: surface.height,
                })
            })
    }

    pub(in crate::compositor) fn finalize_pending_buffer_resize_capture(
        &mut self,
        surface_id: u32,
        pending: &mut PendingSurfaceBuffer,
        window_geometry: Option<XdgWindowGeometry>,
    ) {
        if pending.resize_capture_finalized {
            return;
        }
        pending.resize_commit = self
            .capture_acked_resize_for_surface_commit(surface_id)
            .map(|snapshot| {
                self.snapshot_resize_commit_for_buffer(
                    surface_id,
                    snapshot,
                    pending,
                    window_geometry,
                )
            })
            .map(Box::new);
        pending.resize_capture_finalized = true;
    }

    pub(in crate::compositor) fn complete_applied_resize_transaction(
        &mut self,
        surface_id: u32,
        snapshot: ResizeCommitSnapshot,
    ) -> bool {
        if self.surface_tree_generation.is_some() {
            self.surface_tree_pending_resize_completions
                .push((surface_id, snapshot));
            return true;
        }
        self.complete_applied_resize_transaction_now(surface_id, snapshot)
    }

    fn complete_applied_resize_transaction_now(
        &mut self,
        surface_id: u32,
        snapshot: ResizeCommitSnapshot,
    ) -> bool {
        let snapshot = self.resize_snapshot_for_effective_xdg_geometry(surface_id, snapshot);
        let completed = self
            .resize_configure_flows
            .get_mut(&surface_id)
            .is_some_and(|flow| flow.complete_applied(snapshot.sequence));
        if !completed {
            return false;
        }
        self.resize_flow_metrics.resize_captures_completed = self
            .resize_flow_metrics
            .resize_captures_completed
            .saturating_add(1);
        self.update_resize_captures_pending_metrics(surface_id);
        let resize_metadata = self.active_toplevel_resizes.get(&surface_id).copied();
        if resize_metadata.is_none()
            && let Some((width, height)) = snapshot.committed_size
        {
            // No preview owns the placement (client-led resize): anchor the
            // committed size now that the commit's own window geometry is
            // effective. The commit path anchored it against the previous one.
            let placement = snapshot.placement_for_committed_size(width, height);
            if placement != self.surface_placement(surface_id) {
                self.set_surface_placement_with_cause(
                    surface_id,
                    placement,
                    RenderGenerationCause::WindowResize,
                );
            }
        }
        let _resize_edges = resize_metadata.map(|metadata| metadata.edges);
        let owns_preview = resize_metadata
            .is_some_and(|metadata| metadata.interaction_id == snapshot.interaction_id);
        let (preview_sequence, preview_age_ms, preview_active) = if owns_preview {
            if snapshot.resizing {
                (
                    resize_metadata.map(|metadata| metadata.flow_sequence),
                    0,
                    true,
                )
            } else {
                let resize_metadata = self.active_toplevel_resizes.remove(&surface_id);
                if let Some(visual) = self.toplevel_visual_geometries.get_mut(&surface_id) {
                    visual.active_resize = None;
                }
                // The commit path refreshes render assignment before it
                // completes the resize transaction. Reconcile once more now
                // that the preview has been retired so its clip cannot remain
                // attached to the committed surface.
                self.update_toplevel_visual_render_assignment(surface_id);
                self.resize_flow_metrics.preview_completions = self
                    .resize_flow_metrics
                    .preview_completions
                    .saturating_add(1);
                self.resize_flow_metrics.resize_interactions_completed = self
                    .resize_flow_metrics
                    .resize_interactions_completed
                    .saturating_add(1);
                let preview_sequence = resize_metadata.map(|metadata| metadata.flow_sequence);
                let preview_age = resize_metadata
                    .map(|metadata| metadata.activated_at.elapsed())
                    .unwrap_or_else(|| snapshot.emitted_at.elapsed());
                let preview_age_ms = u64::try_from(preview_age.as_millis()).unwrap_or(u64::MAX);
                self.resize_flow_metrics.max_preview_age_ms = self
                    .resize_flow_metrics
                    .max_preview_age_ms
                    .max(preview_age_ms);
                (preview_sequence, preview_age_ms, false)
            }
        } else {
            let preview_active = resize_metadata.is_some();
            if preview_active {
                self.resize_flow_metrics.stale_commits_preserved_preview = self
                    .resize_flow_metrics
                    .stale_commits_preserved_preview
                    .saturating_add(1);
                self.resize_flow_metrics.stale_interaction_commits_applied = self
                    .resize_flow_metrics
                    .stale_interaction_commits_applied
                    .saturating_add(1);
            }
            (
                resize_metadata.map(|metadata| metadata.flow_sequence),
                0,
                preview_active,
            )
        };
        if !snapshot.resizing {
            let (width, height) = snapshot
                .committed_size
                .unwrap_or((snapshot.width, snapshot.height));
            self.resize_flow_debug_event(
                "final_committed",
                surface_id,
                None,
                Some(snapshot.serial),
                Some(snapshot.sequence),
                false,
                Some(WindowGeometry::new(snapshot.placement, width, height)),
            );
        }
        if compositor_debug_surface_logging_enabled() {
            eprintln!(
                "oblivion-one compositor: resize_flow surface={surface_id} decision=applied serial={} sequence={} commit_generation={} interaction_id={} buffer_id={:?} preview_sequence={preview_sequence:?} preview_active={preview_active} preview_age_ms={preview_age_ms}",
                snapshot.serial,
                snapshot.sequence,
                snapshot.commit_sequence,
                snapshot.interaction_id.get(),
                snapshot.buffer_id,
            );
        }
        self.flush_pending_resize_configure();
        if self
            .resize_configure_flows
            .get(&surface_id)
            .is_some_and(ResizeConfigureFlow::is_empty)
        {
            self.resize_configure_flows.remove(&surface_id);
        }
        true
    }

    pub(in crate::compositor) fn finish_surface_tree_resize_completions(&mut self) {
        let mut completions = std::mem::take(&mut self.surface_tree_pending_resize_completions);
        completions.sort_by_key(|(surface_id, snapshot)| (*surface_id, snapshot.sequence));
        for (surface_id, snapshot) in completions {
            self.complete_applied_resize_transaction_now(surface_id, snapshot);
        }
    }

    fn resize_snapshot_for_effective_xdg_geometry(
        &self,
        surface_id: u32,
        snapshot: ResizeCommitSnapshot,
    ) -> ResizeCommitSnapshot {
        if self.committed_xdg_geometry_is_invalid(surface_id) {
            return snapshot.without_effective_xdg_window_geometry();
        }
        if let Some(effective) = self.effective_xdg_window_geometry(surface_id)
            && let (Ok(width), Ok(height)) = (
                u32::try_from(effective.geometry.width),
                u32::try_from(effective.geometry.height),
            )
        {
            return snapshot
                .with_effective_xdg_window_geometry(effective.geometry)
                .with_committed_size(width, height);
        }
        self.current_committed_surface_content_size(surface_id)
            .map(|size| snapshot.with_committed_size(size.width, size.height))
            .unwrap_or(snapshot)
    }

    pub(in crate::compositor) fn update_resize_captures_pending_metrics(
        &mut self,
        surface_id: u32,
    ) {
        let pending = self
            .resize_configure_flows
            .get(&surface_id)
            .map_or(0, ResizeConfigureFlow::captured_count);
        self.resize_flow_metrics.resize_captures_pending = pending;
        self.resize_flow_metrics.resize_captures_pending_peak = self
            .resize_flow_metrics
            .resize_captures_pending_peak
            .max(pending);
    }

    pub(in crate::compositor) fn release_resize_capture(
        &mut self,
        surface_id: u32,
        commit_sequence: u64,
    ) -> bool {
        let released = self
            .resize_configure_flows
            .get_mut(&surface_id)
            .is_some_and(|flow| flow.release_capture(commit_sequence));
        if released {
            self.resize_flow_metrics.resize_captures_released = self
                .resize_flow_metrics
                .resize_captures_released
                .saturating_add(1);
            self.update_resize_captures_pending_metrics(surface_id);
        }
        released
    }

    pub(in crate::compositor) fn update_resize_retained_configure_peak(&mut self, surface_id: u32) {
        let retained = self
            .resize_configure_flows
            .get(&surface_id)
            .map_or(0, ResizeConfigureFlow::retained_configure_count);
        self.resize_flow_metrics.maximum_retained_configures = self
            .resize_flow_metrics
            .maximum_retained_configures
            .max(retained);
    }

    pub(in crate::compositor) fn send_resize_root_window_to(
        &mut self,
        surface_id: u32,
        width: u32,
        height: u32,
    ) -> bool {
        let width = self.clamp_toplevel_width(surface_id, width);
        let height = self.clamp_toplevel_height(surface_id, height);
        let source = self
            .current_visual_root_window_geometry(surface_id)
            .or_else(|| self.current_root_window_geometry(surface_id));
        let configured = self
            .send_configure_root_window_to(
                surface_id,
                ToplevelConfigureSize::Suggested { width, height },
                &[],
            )
            .is_some();
        if configured {
            let geometry = WindowGeometry::new(self.surface_placement(surface_id), width, height);
            let transition = source.map_or(VisualGeometryTransition::Immediate, |source| {
                VisualGeometryTransition::Animated {
                    source,
                    kind: PresentationAnimationKind::ProgrammaticResize,
                }
            });
            self.install_toplevel_visual_geometry_with_transition(surface_id, geometry, transition);
        }
        configured
    }

    pub(in crate::compositor) fn send_configure_root_window_to(
        &mut self,
        surface_id: u32,
        size: ToplevelConfigureSize,
        states: &[xdg_toplevel::State],
    ) -> Option<u32> {
        let (width, height) = self.configured_toplevel_size(surface_id, size, states);
        let toplevel = self.toplevel_surfaces.get(&surface_id).cloned()?;
        let serial =
            self.send_toplevel_configure(surface_id, &toplevel, width, height, states, false)?;
        if crate::compositor::fullscreen::fullscreen_trace_enabled()
            && states.contains(&xdg_toplevel::State::Fullscreen)
        {
            eprintln!(
                "oblivion-one fullscreen: event=xdg_configure_sent root_surface_id={surface_id} serial={serial} width={width} height={height} fullscreen_state=true"
            );
        }
        Some(serial)
    }

    fn configured_toplevel_size(
        &self,
        surface_id: u32,
        size: ToplevelConfigureSize,
        states: &[xdg_toplevel::State],
    ) -> (u32, u32) {
        match size {
            // Fullscreen covers the output exactly, whatever the size hints say. Wine pins
            // min == max to the current size on non-resizable (WS_POPUP) windows, so clamping
            // here would configure a borderless game to its old windowed size. KWin and
            // Hyprland ignore size constraints for fullscreen for the same reason.
            ToplevelConfigureSize::Suggested { width, height }
                if width > 0 && height > 0 && states.contains(&xdg_toplevel::State::Fullscreen) =>
            {
                (width, height)
            }
            ToplevelConfigureSize::Suggested { width, height } => (
                self.clamp_toplevel_width(surface_id, width),
                self.clamp_toplevel_height(surface_id, height),
            ),
            ToplevelConfigureSize::Unspecified => (0, 0),
        }
    }
}

#[cfg(test)]
mod configure_size_tests {
    use super::*;

    #[test]
    fn suggested_configure_size_keeps_existing_constraints() {
        let state = CompositorState::default();

        assert_eq!(
            state.configured_toplevel_size(
                1,
                ToplevelConfigureSize::Suggested {
                    width: 520,
                    height: 515,
                },
                &[],
            ),
            (520, 515)
        );
    }

    #[test]
    fn suggested_zero_size_still_uses_existing_minimum_constraints() {
        let state = CompositorState::default();

        assert_eq!(
            state.configured_toplevel_size(
                1,
                ToplevelConfigureSize::Suggested {
                    width: 0,
                    height: 0,
                },
                &[],
            ),
            (160, 120)
        );
    }

    #[test]
    fn fullscreen_configure_size_ignores_size_constraints() {
        let state = CompositorState::default();
        let size = ToplevelConfigureSize::Suggested {
            width: 100,
            height: 80,
        };

        assert_eq!(state.configured_toplevel_size(1, size, &[]), (160, 120));
        assert_eq!(
            state.configured_toplevel_size(1, size, &[xdg_toplevel::State::Fullscreen]),
            (100, 80)
        );
    }

    #[test]
    fn unspecified_configure_size_bypasses_minimum_fallbacks() {
        let state = CompositorState::default();

        assert_eq!(
            state.configured_toplevel_size(1, ToplevelConfigureSize::Unspecified, &[]),
            (0, 0)
        );
    }
}
