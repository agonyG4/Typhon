use super::*;

impl NativeRuntime {
    #[allow(unused_variables)]
    pub(in crate::native_output::runtime) fn dispatch_wayland_and_input(
        &mut self,
        cycle: &mut NativeCycleState,
        service_input: bool,
        service_hardware_input: bool,
        service_keyboard_repeat: bool,
        service_hot_corner: bool,
        dispatch_wayland: bool,
    ) -> NativeResult<NativeWaylandInputDispatchOutcome> {
        let mut service_input = service_input
            || service_hardware_input
            || service_keyboard_repeat
            || service_hot_corner;
        let mut service_hardware_input = service_hardware_input;
        let keyboard_repeat_generation = self.input_state.keyboard_repeat_generation();
        let xwayland_app_environment = self.xwayland.normal_app_environment();
        let perf = self.perf;
        let Self {
            server,
            head:
                OutputHead {
                    kms_backend,
                    output_id,
                    target,
                    mode_label,
                    output_epoch,
                    scanout,
                    cursor_render_mode,
                    atomic_cursor,
                    legacy_cursor,
                    kms_commit_worker,
                    cursor_output_arbitration,
                    frame_scheduler,
                    output_refresh_rate,
                    presentation_timing,
                    cursor_timing,
                    presentation_deadline,
                    scheduled_presentation_target,
                    render_journal,
                    scene_history: _,
                    frame_index,
                    mismatched_pageflip_events,
                    stale_pageflip_events,
                    presentation_cadence: _,
                    last_acquire_ready_at_ns,
                    ..
                },
            perf: _,
            kms,
            drm_timestamp_clock,
            presentation_clock,
            frame_renderer,
            input_state,
            cursor_preference,
            cursor_scheduling_policy,
            input_devices,
            input_batch,
            input_epoch,
            acquire_notifier,
            acquire_watches,
            parked_acquire_watches: _,
            event_loop,
            system_action_transport,
            drm_reactor_token: _,
            effective_app_gpu_policy,
            queued_redraw_requested,
            known_toplevels,
            pending_launches,
            resize_perf,
            pointer_constraint_backend,
            process_supervisor,
            render_telemetry,
            pointer_timing,
            cursor_responsiveness,
            cursor_manager,
            #[cfg(test)]
            native_io_recorder,
            shutdown: _,
            session: _,
            ..
        } = self;
        let present_us = 0;
        let pageflip_pending_at_tick = scanout.page_flip_pending();
        let mut accepted = 0;
        let mut tick_us = 0;
        let mut pacing_readiness_changed = false;
        let mut vt_switch_requested = None;
        let mut input_drain_us = 0;
        let mut raw_input_events = 0;
        let mut coalesced_input_events = 0;
        let mut input_event_timestamp_usec = None;
        let timing_enabled = pointer_timing.enabled();
        let cursor_trace_enabled = cursor_responsiveness.enabled();
        // Settlement, native input and protocol dispatch can all change the
        // meaning of the previously published position. Revoke before them.
        if let Some(worker) = kms_commit_worker.as_ref() {
            worker.revoke_cursor_motion();
        }
        if let NativeInputBackend::ThreadedDirect(backend) = input_devices {
            backend.set_motion_preview_grant(None, None);
        }
        let pending_constraint_requests_before_settlement =
            server.pointer_constraint_backend_request_count();
        native_pointer_debug_log_lazy(|| {
            format!(
                "pointer.constraint pending_before_settlement={} epoch_active={:?} backlog_pending={}",
                pending_constraint_requests_before_settlement,
                input_epoch.active_id(),
                input_epoch.backlog_pending(),
            )
        });
        let initial_settlement_timing_enabled = timing_enabled
            && input_epoch.constraint_settlement_allowed()
            && pending_constraint_requests_before_settlement > 0;
        let initial_settlement_start = initial_settlement_timing_enabled
            .then(capture_timing_point)
            .transpose()?;
        let initial_settlement = settle_native_pointer_constraint_backend_requests(
            input_epoch,
            server,
            pointer_constraint_backend,
            input_state,
            *cursor_render_mode,
            NativeInputConstraintSettlementPoint::BeforeInputEpoch,
            initial_settlement_timing_enabled,
        )?;
        let initial_settlement_end = initial_settlement_timing_enabled
            .then(capture_timing_point)
            .transpose()?;
        let mut redraw_requested = initial_settlement.redraw_requested;
        let initial_transition_evidence = initial_settlement.selected_transition;
        let mut routing_transition =
            initial_transition_evidence.map(|evidence| evidence.transition);
        if timing_enabled && let Some(evidence) = initial_transition_evidence {
            pointer_timing.record_routing_transition_committed_with_pre_read_timed(
                timing_transition(evidence.transition),
                capture_timing_point()?,
                NativePointerPreReadObservation {
                    constraint_settlement_start: initial_settlement_start,
                    constraint_settlement_end: initial_settlement_end,
                    constraint_activation_start: evidence.action_timing.activation_start,
                    constraint_activation_end: evidence.action_timing.activation_end,
                    wayland_flush_start: evidence.action_timing.wayland_flush_start,
                    wayland_flush_end: evidence.action_timing.wayland_flush_end,
                    constraint_region_resolution_duration_ns: evidence
                        .constraint_region_resolution_duration_ns,
                    constraint_region_resolution_thread_cpu_ns: evidence
                        .constraint_region_resolution_thread_cpu_ns,
                    transition_context: evidence.transition_context,
                    ..Default::default()
                },
            );
        }
        let cursor_sync_start_at_ns = timing_enabled.then(monotonic_now_ns).transpose()?;
        synchronize_cursor_state_for_server(server, atomic_cursor, legacy_cursor, input_state)?;
        if let Some(start_ns) = cursor_sync_start_at_ns {
            pointer_timing.record_cursor_sync(start_ns, monotonic_now_ns()?);
        }
        let pre_read_probe_performed = dispatch_wayland && !service_hardware_input;
        let pre_read_probe_start = if pre_read_probe_performed && timing_enabled {
            Some(capture_timing_point()?)
        } else {
            None
        };
        // A Wayland-only wake owns a final semantic arbitration cut here.
        // Query the backend's exact input registrations rather than the
        // bounded global reactor snapshot, which may omit a ready input
        // source under unrelated-fd saturation.
        let mut pre_read_hardware_input = service_hardware_input;
        let pre_read_input_promoted = matches!(
            promote_native_input_before_wayland_read(
                dispatch_wayland,
                &mut pre_read_hardware_input,
                || { input_devices.ready_nonblocking() },
            )?,
            NativePreReadInputDecision::PromoteInputEpoch
        );
        if pre_read_hardware_input {
            service_hardware_input = true;
            service_input = true;
        }
        let pre_read_probe_end = if pre_read_probe_performed && timing_enabled {
            Some(capture_timing_point()?)
        } else {
            None
        };
        let mut pre_read_observation = NativePointerPreReadObservation {
            probe_performed: pre_read_probe_performed,
            input_promoted: pre_read_input_promoted,
            pre_read_probe_start,
            pre_read_probe_end,
            batch: None,
            ..Default::default()
        };
        // A serviceable native input queue owns the semantic epoch.  Read-side
        // Wayland work is intentionally performed after that epoch so requests
        // that create or alter input resources cannot reinterpret its events.
        let pending_constraint_requests_before_read =
            server.pointer_constraint_backend_request_count();
        if dispatch_wayland && !service_hardware_input {
            let wayland_read_start = timing_enabled.then(capture_timing_point).transpose()?;
            let tick_start = Instant::now();
            let (dispatch_accepted, dispatch_pacing_readiness_changed) =
                server.dispatch_wayland_with_outcome()?;
            input_state.cancel_keyboard_repeat_if_shortcut_inhibited(
                server.keyboard_shortcut_inhibition_snapshot(),
            );
            if wayland_read_start.is_some() {
                let wayland_read_end = capture_timing_point()?;
                pre_read_observation.wayland_read_start = wayland_read_start;
                pre_read_observation.wayland_read_end = Some(wayland_read_end);
            }
            render_telemetry.resource_efficiency.record_client_flush();
            accepted = dispatch_accepted;
            tick_us = elapsed_micros(tick_start);
            pacing_readiness_changed = dispatch_pacing_readiness_changed;
        }
        let mut pending_constraint_requests_after_read =
            server.pointer_constraint_backend_request_count();
        if dispatch_wayland && !service_hardware_input {
            native_pointer_debug_log_lazy(|| {
                format!(
                    "wayland.input_read dispatch after_epoch=false pending={} queued_during_read={}",
                    pending_constraint_requests_after_read,
                    pending_constraint_requests_after_read
                        .saturating_sub(pending_constraint_requests_before_read),
                )
            });
        }
        let mut skipped_input_repaints = 0usize;
        let mut completed_input_epoch = None;
        if service_input {
            #[cfg(test)]
            if service_hardware_input {
                native_io_recorder.record(NativeIoOperation::RawInputAction);
            }
            if timing_enabled {
                pointer_timing.record_input_service_start(monotonic_now_ns()?);
            }
            let client_flush = server.with_native_input_batch(|server| -> NativeResult<()> {
            let mut preview_for_reconciliation = None;
            if service_hardware_input {
                let continuation = input_epoch.backlog_pending();
                let input_epoch_id = input_epoch.begin(continuation);
                let constraint = pointer_constraint_backend
                    .active
                    .as_ref()
                    .map(|constraint| (constraint.id, constraint.mode));
                input_state.set_native_input_epoch_debug(
                    Some(input_epoch_id),
                    constraint.map(|(id, _)| id),
                );
                native_pointer_debug_log_lazy(|| {
                    format!(
                        "input.semantic_epoch begin id={} continuation={} constraint={:?} backlog_pending={} wayland_read_deferred={}",
                        input_epoch_id,
                        continuation,
                        constraint,
                        input_epoch.backlog_pending(),
                        true,
                    )
                });
                let input_drain_start = Instant::now();
                let libinput_dispatch_start_at_ns = (timing_enabled
                    && !continuation
                    && matches!(
                        input_devices.kind(),
                        NativeInputBackendKind::LibseatLibinputUdev
                            | NativeInputBackendKind::DirectLibinputUdev
                    ))
                .then(monotonic_now_ns)
                .transpose()?;
                let dispatch_succeeded = continuation || input_devices.begin_semantic_epoch();
                if let Some(start_ns) = libinput_dispatch_start_at_ns {
                    pointer_timing.record_libinput_dispatch(start_ns, monotonic_now_ns()?);
                }
                let queue_drain_start_at_ns = timing_enabled.then(monotonic_now_ns).transpose()?;
                let queue_drain_start = Instant::now();
                input_batch.motion_preview = None;
                if dispatch_succeeded {
                    input_devices.drain_epoch_chunk_into(input_batch);
                } else {
                    input_batch.raw.clear();
                    input_batch.coalesced.clear();
                    input_batch.budget_exhausted = false;
                }
                let queue_drain_end_at_ns = if timing_enabled {
                    Some(monotonic_now_ns()?)
                } else if cursor_trace_enabled {
                    monotonic_now_ns().ok()
                } else {
                    None
                };
                if let Some(start_ns) = queue_drain_start_at_ns {
                    pointer_timing.record_queue_drain(
                        start_ns,
                        queue_drain_end_at_ns.expect("timing end recorded with timing start"),
                    );
                    pointer_timing.record_native_batch_materialized(
                        queue_drain_end_at_ns.expect("timing end recorded with timing start"),
                    );
                }
                input_drain_us = elapsed_micros(input_drain_start);
                raw_input_events = input_batch.raw.len();
                // The backend state captured here is authoritative for every event in
                // this epoch. Protocol progress below may queue a new transition, but
                // it cannot change the native semantics of this materialized batch.
                for _ in 0..raw_input_events {
                    render_telemetry
                        .resource_efficiency
                        .record_raw_input_event();
                }
                input_event_timestamp_usec = matches!(
                    input_devices.kind(),
                    NativeInputBackendKind::LibseatLibinputUdev
                        | NativeInputBackendKind::DirectLibinputUdev
                )
                .then(|| {
                    input_batch
                        .raw
                        .iter()
                        .filter_map(|event| event.timestamp_usec())
                        .max()
                })
                .flatten();
                let oldest_input_timestamp_usec = input_batch
                    .raw
                    .iter()
                    .filter_map(|event| event.timestamp_usec())
                    .min();
                let newest_input_timestamp_usec = input_batch
                    .raw
                    .iter()
                    .filter_map(|event| event.timestamp_usec())
                    .max();
                let raw_pointer_motion = if cursor_trace_enabled {
                    super::super::cursor_responsiveness::pointer_motion_event_stats(
                        &input_batch.raw,
                    )
                } else {
                    Default::default()
                };
                let motion_preview = input_batch.motion_preview.take().map(|preview| {
                    let origin = input_state.cursor_position_f64();
                    let domain_matches = server.semantic_motion_region() == Some(preview.grant.region)
                        && (origin.x, origin.y) == preview.grant.origin
                        && (input_state.output_width, input_state.output_height) == preview.grant.output_extent
                        && input_state.pointer_constraint == NativePointerConstraintState::None
                        && !input_state.pointer_buttons_held();
                    (preview, domain_matches)
                });
                input_batch.coalesce_pointer_motion_events();
                coalesced_input_events = input_batch.coalesced.len();
                let coalesced_pointer_motion_events = if cursor_trace_enabled {
                    super::super::cursor_responsiveness::pointer_motion_event_stats(
                        &input_batch.coalesced,
                    )
                    .count
                } else {
                    0
                };
                if input_batch
                    .coalesced
                    .iter()
                    .copied()
                    .any(NativeHardwareInputEvent::is_meaningful_user_activity)
                {
                    server.notify_user_activity();
                }
                let timing_batch = NativePointerTimingBatch {
                    raw_events: raw_input_events as u32,
                    coalesced_events: coalesced_input_events as u32,
                    oldest_hardware_timestamp_us: oldest_input_timestamp_usec,
                    newest_hardware_timestamp_us: newest_input_timestamp_usec,
                };
                if timing_enabled {
                    pointer_timing.observe_first_batch(timing_batch, monotonic_now_ns()?);
                    if pre_read_input_promoted {
                        pre_read_observation.batch = Some(timing_batch);
                    }
                }
                let cursor_motion_sample_id = if cursor_trace_enabled
                    && raw_pointer_motion.count > 0
                {
                    cursor_responsiveness.record_motion_batch(
                        raw_pointer_motion.count,
                        coalesced_pointer_motion_events,
                        || {
                            Some(
                                super::super::cursor_responsiveness::CursorMotionBatchTiming {
                                    input_batch_materialized_at_ns: queue_drain_end_at_ns?,
                                    dispatch_started_at_ns: monotonic_now_ns().ok()?,
                                    source_oldest_timestamp_usec: raw_pointer_motion
                                        .oldest_timestamp_usec,
                                    source_newest_timestamp_usec: raw_pointer_motion
                                        .newest_timestamp_usec,
                                    hit_test_before: server.pointer_input_metrics_snapshot().into(),
                                },
                            )
                        },
                    )
                } else {
                    None
                };
                native_pointer_debug_log_lazy(|| {
                    format!(
                        "input.semantic_epoch batch id={:?} raw={} coalesced={} oldest_ts_us={:?} newest_ts_us={:?} budget_exhausted={} continuation={}",
                        input_epoch_id,
                        raw_input_events,
                        coalesced_input_events,
                        oldest_input_timestamp_usec,
                        newest_input_timestamp_usec,
                        input_batch.budget_exhausted,
                        input_batch.budget_exhausted,
                    )
                });
                for _ in 0..coalesced_input_events {
                    render_telemetry
                        .resource_efficiency
                        .record_coalesced_input_event();
                }
                for (event_index, event) in input_batch.coalesced.drain(..).enumerate() {
                    let may_change_pointer_constraints = event.may_change_pointer_constraints();
                    let symbolic = match event {
                        NativeHardwareInputEvent::Keyboard(NativeKeyboardInputEvent::Key {
                            code,
                            pressed: true,
                            ..
                        }) => Some(native_keyboard_symbolic_snapshot(
                            server.keyboard_binding_translation(u32::from(code)),
                        )),
                        _ => None,
                    };
                    let mut effect = input_state.reconcile_keyboard_shortcut_inhibition(
                        server.keyboard_shortcut_inhibition_snapshot(),
                    );
                    input_state.trace_semantic_input_event(input_epoch_id, event_index, &event);
                    let now_ns = monotonic_now_ns()?;
                    effect.append(
                        input_state
                            .handle_hardware_input_event_at_with_symbolic(event, symbolic, now_ns),
                    );
                    if let Some((x, y)) = effect.pointer_motion {
                        // Shaking while dragging or inside a game (confined, or
                        // drawing its own cursor) is not a request to find it.
                        if input_state.pointer_buttons_held()
                            || input_state.pointer_constraint != NativePointerConstraintState::None
                            || server.client_cursor_suppresses_shake()
                        {
                            cursor_manager.interrupt_cursor_shake();
                        } else {
                            cursor_manager
                                .apply_cursor_shake_settings(server.cursor_shake_settings());
                            if cursor_manager.note_pointer_motion(x, y, Instant::now()) {
                                *queued_redraw_requested = true;
                            }
                        }
                    }
                    let observe_hot_corner =
                        effect.pointer_motion.is_some() && input_state.hot_corners.enabled();
                    if effect.pointer_motion.is_some() || effect.relative_motion.is_some() {
                        render_telemetry.resource_efficiency.record_pointer_sample();
                    }
                    let effect_requested_redraw = effect.redraw_requested;
                    let cursor_visible =
                        resolve_native_cursor_for_server(server, input_state).visible;
                    if let Err(error) = apply_cursor_position(
                        atomic_cursor,
                        legacy_cursor,
                        effect.cursor_position,
                        cursor_visible,
                        *cursor_preference,
                        cursor_render_mode,
                        perf,
                    ) {
                        if *cursor_preference == NativeCursorPreference::Hardware {
                            let shutdown_result = acquire_watches.shutdown(event_loop);
                            shutdown_result?;
                            return Err(error.into());
                        }
                        return Err(error.into());
                    }
                    let application = match apply_native_input_effect(
                        effect,
                        NativeInputApplyContext {
                            server,
                            binding_action_catalog: input_state.binding_manager.action_catalog(),
                            perf,
                            resize_perf,
                            cursor_mode: *cursor_render_mode,
                            app_gpu_policy: *effective_app_gpu_policy,
                            process_supervisor,
                            xwayland: xwayland_app_environment,
                        },
                    ) {
                        Ok(application) => application,
                        Err(error) => {
                            return Err(error);
                        }
                    };
                    if observe_hot_corner {
                        input_state
                            .observe_hot_corner_motion(now_ns, server.hot_corner_actions_allowed());
                    }
                    super::super::system_action_io::submit_input_application_system_actions(
                        system_action_transport,
                        event_loop,
                        input_state,
                        &application,
                        perf,
                    );
                    vt_switch_requested = vt_switch_requested.or(application.vt_switch_requested);
                    if application.exit_requested {
                        cycle.shutdown_requested = true;
                        break;
                    }
                    if let Some(launch) = application.launch {
                        log_native_app_spawn(perf, &launch);
                        pending_launches.push_back(launch);
                    }
                    if effect_requested_redraw && !application.redraw_requested {
                        skipped_input_repaints = skipped_input_repaints.saturating_add(1);
                    }
                    redraw_requested |= application.redraw_requested;
                    let interaction_reconciled = reconcile_trigger_liveness(
                        server,
                        input_state,
                        TriggerLivenessPoint::Event(event_index),
                    );
                    redraw_requested |= interaction_reconciled;
                    // A semantic input epoch cannot perform a client read-side
                    // dispatch. Remember the narrow native-only progression request
                    // and service it once after the epoch has ended.
                    if input_requires_full_server_progression(
                        dispatch_wayland,
                        may_change_pointer_constraints,
                    ) {
                        input_epoch.request_deferred_wayland_progression();
                        native_pointer_debug_log_lazy(|| {
                            format!(
                                "wayland.input_read deferred epoch={:?} reason=protocol_progression",
                                input_epoch.active_id(),
                            )
                        });
                    }
                }
                let interaction_reconciled =
                    reconcile_trigger_liveness(server, input_state, TriggerLivenessPoint::BatchEnd);
                redraw_requested |= interaction_reconciled;
                if let Some((preview, domain_matches)) = motion_preview {
                    let actual = input_state.cursor_position_f64();
                    let matches_position = (actual.x, actual.y) == preview.position;
                    let matches_domain_after = server.semantic_motion_region() == Some(preview.grant.region);
                    // The candidate is never admitted before ordinary semantic
                    // processing; a mismatch consumes/discards it without changing KMS.
                    if preview.published_to_kms && domain_matches && matches_position && matches_domain_after {
                        preview_for_reconciliation = Some(preview);
                    }
                    perf.log("native.input_semantic_preview", || vec![
                        NativePerfField::u64("timestamp_us", preview.timestamp_usec),
                        NativePerfField::u64("domain_before", u64::from(domain_matches)),
                        NativePerfField::u64("domain_after", u64::from(matches_domain_after)),
                        NativePerfField::u64("position_matches", u64::from(matches_position)),
                        NativePerfField::u64("published_to_kms", u64::from(preview.published_to_kms)),
                    ]);
                }
                completed_input_epoch = Some(input_epoch_id);
                input_epoch.finish(input_batch.budget_exhausted);
                native_pointer_debug_log_lazy(|| {
                    format!(
                        "input.semantic_epoch end id={:?} raw={} coalesced={} budget_exhausted={} backlog_pending={}",
                        completed_input_epoch,
                        raw_input_events,
                        coalesced_input_events,
                        input_batch.budget_exhausted,
                        input_epoch.backlog_pending(),
                    )
                });
                if !input_epoch.backlog_pending() {
                    input_state.set_native_input_epoch_debug(None, None);
                }
                if cursor_trace_enabled && raw_pointer_motion.count > 0 {
                    let cursor_epoch = atomic_cursor.as_ref().map(|cursor| cursor.desired_epoch());
                    if let Some(sample_id) = cursor_motion_sample_id {
                        if let Some(dispatch_completed_at_ns) = monotonic_now_ns().ok() {
                            cursor_responsiveness.complete_motion_batch(
                                sample_id,
                                *output_id,
                                cursor_epoch,
                                dispatch_completed_at_ns,
                                server.pointer_input_metrics_snapshot().into(),
                            );
                        }
                        cycle.cursor_motion_sample_id = Some(sample_id);
                    } else if let Some(cursor_epoch) = cursor_epoch {
                        cursor_responsiveness.note_cursor_epoch(*output_id, cursor_epoch);
                    }
                }
            }
            // Apply timed input after the hardware queue so motion away and
            // button presses can cancel a dwell before it fires.
            for (is_hot_corner, service_due) in
                [(false, service_keyboard_repeat), (true, service_hot_corner)]
            {
                if (is_hot_corner && cycle.shutdown_requested)
                    || !should_service_input_deadline(service_due, input_epoch.backlog_pending())
                {
                    continue;
                }
                let inhibition = server.keyboard_shortcut_inhibition_snapshot();
                let mut effect = input_state.reconcile_keyboard_shortcut_inhibition(inhibition);
                let now_ns = monotonic_now_ns()?;
                if is_hot_corner {
                    if let Some(action) = input_state.take_hot_corner_action(now_ns)
                        && server.hot_corner_actions_allowed()
                        && server.last_pointer_position()
                            == (input_state.cursor_x, input_state.cursor_y)
                    {
                        effect.append(hot_corner_effect(action, server));
                    }
                } else {
                    let symbolic_repeat = if input_state.keyboard_repeat_generation()
                        == keyboard_repeat_generation
                        && input_state.keyboard_repeat_due(now_ns)
                    {
                        input_state.keyboard_repeat_symbolic_keycode().map(|code| {
                            native_keyboard_symbolic_snapshot(
                                server.keyboard_binding_translation(u32::from(code)),
                            )
                        })
                    } else {
                        None
                    };
                    effect.append(
                        input_state.service_keyboard_repeat_if_unchanged_with_symbolic(
                            now_ns,
                            keyboard_repeat_generation,
                            symbolic_repeat,
                        ),
                    );
                }
                let effect_requested_redraw = effect.redraw_requested;
                if let Err(error) = apply_cursor_position(
                    atomic_cursor,
                    legacy_cursor,
                    effect.cursor_position,
                    resolve_native_cursor_for_server(server, input_state).visible,
                    *cursor_preference,
                    cursor_render_mode,
                    perf,
                ) {
                    if *cursor_preference == NativeCursorPreference::Hardware {
                        let shutdown_result = acquire_watches.shutdown(event_loop);
                        shutdown_result?;
                        return Err(error.into());
                    }
                    return Err(error.into());
                }
                let application = match apply_native_input_effect(
                    effect,
                    NativeInputApplyContext {
                        server,
                        binding_action_catalog: input_state.binding_manager.action_catalog(),
                        perf,
                        resize_perf,
                        cursor_mode: *cursor_render_mode,
                        app_gpu_policy: *effective_app_gpu_policy,
                        process_supervisor,
                        xwayland: xwayland_app_environment,
                    },
                ) {
                    Ok(application) => application,
                    Err(error) => {
                        return Err(error);
                    }
                };
                super::super::system_action_io::submit_input_application_system_actions(
                    system_action_transport,
                    event_loop,
                    input_state,
                    &application,
                    perf,
                );
                vt_switch_requested = vt_switch_requested.or(application.vt_switch_requested);
                if application.exit_requested {
                    cycle.shutdown_requested = true;
                }
                if let Some(launch) = application.launch {
                    log_native_app_spawn(perf, &launch);
                    pending_launches.push_back(launch);
                }
                if effect_requested_redraw && !application.redraw_requested {
                    skipped_input_repaints = skipped_input_repaints.saturating_add(1);
                }
                redraw_requested |= application.redraw_requested;
                redraw_requested |=
                    reconcile_trigger_liveness(server, input_state, TriggerLivenessPoint::BatchEnd);
            }
            let cursor_sync_start_at_ns = timing_enabled.then(monotonic_now_ns).transpose()?;
            if let Err(error) = synchronize_cursor_state_for_server(
                server,
                atomic_cursor,
                legacy_cursor,
                input_state,
            ) {
                return Err(error.into());
            }
            if let Some(worker) = kms_commit_worker.as_ref() {
                let actual = atomic_cursor.as_ref().filter(|_|
                    *cursor_render_mode == NativeCursorRenderMode::Hardware
                    && !input_epoch.backlog_pending()
                    && server.pointer_constraint_backend_request_count() == 0);
                let qualified = preview_for_reconciliation.is_some_and(|preview| {
                    let position = input_state.cursor_position_f64();
                    server.semantic_motion_region() == Some(preview.grant.region)
                        && (position.x, position.y) == preview.position
                        && input_state.pointer_constraint == NativePointerConstraintState::None
                        && !input_state.pointer_buttons_held()
                });
                let reconciled = worker.reconcile_cursor_preview(actual.filter(|_| qualified));
                if !reconciled { worker.publish_cursor_motion(actual); }
                if preview_for_reconciliation.is_some() {
                    perf.log("native.input_semantic_reconciliation", || vec![
                        NativePerfField::u64("reconciled", u64::from(reconciled)),
                    ]);
                }
            }
            if let Some(start_ns) = cursor_sync_start_at_ns {
                pointer_timing.record_cursor_sync(start_ns, monotonic_now_ns()?);
            }
            let effective_cursor_visible =
                resolve_native_cursor_for_server(server, input_state).visible;
            let now_ns = monotonic_now_ns()?;
            let cursor_service_opportunity = if *cursor_scheduling_policy
                == NativeCursorSchedulingPolicy::Auto
            {
                let now = MonotonicTimestampNs::new(now_ns);
                let cursor_dispatch_budget_ns = kms_commit_worker.as_ref().map_or(
                    crate::native_output::kms_worker::DISPATCH_GUARD_NS,
                    |worker| {
                        worker.dispatch_budget_ns(
                            crate::native_output::kms_worker::KmsServiceClass::CursorPlaneDelta,
                            output_epoch.get(),
                        )
                    },
                );
                let pending_target = pending_fixed_target_for_scanout(scanout)?;
                plan_runtime_cursor_service_opportunity(
                    presentation_deadline,
                    cursor_timing,
                    now,
                    cursor_primary_ordering_target(*scheduled_presentation_target, pending_target),
                    cursor_dispatch_budget_ns,
                    cursor_output_arbitration.service_opportunity(),
                    self.head.kms_commit_worker_transport,
                    self.head
                        .confirmed_kms_presentation
                        .vrr_request_confirmed_for(output_epoch.get()),
                )
            } else {
                None
            };
            let _ = observe_atomic_cursor_output_liveness_with_policy(
                atomic_cursor.as_ref(),
                cursor_output_arbitration,
                frame_scheduler,
                now_ns,
                *cursor_render_mode,
                effective_cursor_visible,
                *cursor_scheduling_policy,
                cursor_service_opportunity,
            );
                Ok(())
            })?;
            if timing_enabled {
                pointer_timing.record_input_service_end(monotonic_now_ns()?);
            }
            if client_flush {
                render_telemetry.resource_efficiency.record_client_flush();
            }
        }
        let deferred_wayland_progression = if !input_epoch.backlog_pending() {
            input_epoch.take_deferred_wayland_progression()
        } else {
            false
        };
        let input_backlog_continuation = service_hardware_input && input_epoch.backlog_pending();
        let should_dispatch_after_input = service_hardware_input
            && !input_backlog_continuation
            && (dispatch_wayland || deferred_wayland_progression);
        if should_dispatch_after_input {
            if let Some(worker) = kms_commit_worker.as_ref() {
                worker.revoke_cursor_motion();
            }
            let wayland_read_start = timing_enabled.then(capture_timing_point).transpose()?;
            let tick_start = Instant::now();
            let pending_before_read = server.pointer_constraint_backend_request_count();
            let (dispatch_accepted, dispatch_pacing_readiness_changed) =
                server.dispatch_wayland_with_outcome()?;
            input_state.cancel_keyboard_repeat_if_shortcut_inhibited(
                server.keyboard_shortcut_inhibition_snapshot(),
            );
            if wayland_read_start.is_some() {
                let wayland_read_end = capture_timing_point()?;
                pre_read_observation.wayland_read_start = wayland_read_start;
                pre_read_observation.wayland_read_end = Some(wayland_read_end);
            }
            accepted = dispatch_accepted;
            tick_us = elapsed_micros(tick_start);
            pacing_readiness_changed = dispatch_pacing_readiness_changed;
            render_telemetry.resource_efficiency.record_client_flush();
            pending_constraint_requests_after_read =
                server.pointer_constraint_backend_request_count();
            native_pointer_debug_log_lazy(|| {
                format!(
                    "wayland.input_read dispatch after_epoch=true pending={} queued_during_read={}",
                    pending_constraint_requests_after_read,
                    pending_constraint_requests_after_read.saturating_sub(pending_before_read),
                )
            });
            if deferred_wayland_progression {
                redraw_requested |= server.progress_surface_pacing(monotonic_now_ns()?)?;
            }
        }
        let current_toplevels = server.xdg_toplevels();
        if current_toplevels > *known_toplevels {
            for _ in *known_toplevels..current_toplevels {
                let app_id = server.last_app_id().unwrap_or("unknown").to_string();
                if let Some(launch) = pending_launches.pop_front() {
                    perf.log("app.first_toplevel", || {
                        vec![
                            NativePerfField::str("program", launch.program.clone()),
                            NativePerfField::str("command", launch.command.clone()),
                            NativePerfField::str("source", launch.source.as_str()),
                            NativePerfField::u64("pid", u64::from(launch.pid)),
                            NativePerfField::str("app_id", app_id.clone()),
                            NativePerfField::u64("spawn_us", launch.spawn_us),
                            NativePerfField::u64("elapsed_us", elapsed_micros(launch.started_at)),
                            NativePerfField::usize("surfaces", server.renderable_surfaces().len()),
                        ]
                    });
                } else {
                    perf.log("app.toplevel", || {
                        vec![
                            NativePerfField::str("app_id", app_id.clone()),
                            NativePerfField::usize("surfaces", server.renderable_surfaces().len()),
                            NativePerfField::usize("total_toplevels", current_toplevels),
                        ]
                    });
                }
            }
            *known_toplevels = current_toplevels;
        }
        if accepted > 0 {
            println!(
                "accepted {accepted} client(s); total {}",
                server.accepted_clients()
            );
        }
        let final_settlement_timing_enabled = timing_enabled
            && input_epoch.constraint_settlement_allowed()
            && server.pointer_constraint_backend_request_count() > 0;
        let final_settlement_start = final_settlement_timing_enabled
            .then(capture_timing_point)
            .transpose()?;
        if server.pointer_constraint_backend_request_count() > 0
            && let Some(worker) = kms_commit_worker.as_ref()
        {
            worker.revoke_cursor_motion();
        }
        let final_settlement = settle_native_pointer_constraint_backend_requests(
            input_epoch,
            server,
            pointer_constraint_backend,
            input_state,
            *cursor_render_mode,
            if let Some(epoch) = completed_input_epoch {
                NativeInputConstraintSettlementPoint::AfterInputEpoch(Some(epoch))
            } else {
                NativeInputConstraintSettlementPoint::BeforeInputEpoch
            },
            final_settlement_timing_enabled,
        )?;
        let final_settlement_end = final_settlement_timing_enabled
            .then(capture_timing_point)
            .transpose()?;
        pre_read_observation.constraint_settlement_start = final_settlement_start;
        pre_read_observation.constraint_settlement_end = final_settlement_end;
        let final_transition_evidence = final_settlement.selected_transition;
        if let Some(evidence) = final_transition_evidence {
            pre_read_observation.constraint_activation_start =
                evidence.action_timing.activation_start;
            pre_read_observation.constraint_activation_end = evidence.action_timing.activation_end;
            pre_read_observation.wayland_flush_start = evidence.action_timing.wayland_flush_start;
            pre_read_observation.wayland_flush_end = evidence.action_timing.wayland_flush_end;
            pre_read_observation.constraint_region_resolution_duration_ns =
                evidence.constraint_region_resolution_duration_ns;
            pre_read_observation.constraint_region_resolution_thread_cpu_ns =
                evidence.constraint_region_resolution_thread_cpu_ns;
            pre_read_observation.transition_context = evidence.transition_context;
        } else {
            pre_read_observation.constraint_activation_start = None;
            pre_read_observation.constraint_activation_end = None;
            pre_read_observation.wayland_flush_start = None;
            pre_read_observation.wayland_flush_end = None;
            pre_read_observation.constraint_region_resolution_duration_ns = None;
            pre_read_observation.constraint_region_resolution_thread_cpu_ns = None;
            pre_read_observation.transition_context = None;
        }
        redraw_requested |= final_settlement.redraw_requested;
        if routing_transition.is_none() {
            routing_transition = final_transition_evidence.map(|evidence| evidence.transition);
        }
        if timing_enabled && let Some(evidence) = final_transition_evidence {
            let committed_at = capture_timing_point()?;
            pointer_timing.record_routing_transition_committed_with_pre_read_timed(
                timing_transition(evidence.transition),
                committed_at,
                pre_read_observation,
            );
        }
        let cursor_sync_start_at_ns = timing_enabled.then(monotonic_now_ns).transpose()?;
        if let Err(error) =
            synchronize_cursor_state_for_server(server, atomic_cursor, legacy_cursor, input_state)
        {
            return Err(error.into());
        }
        if let Some(worker) = kms_commit_worker.as_ref() {
            worker.publish_cursor_motion(atomic_cursor.as_ref().filter(|_|
                *cursor_render_mode == NativeCursorRenderMode::Hardware
                && !input_epoch.backlog_pending()
                && server.pointer_constraint_backend_request_count() == 0));
        }
        if let Some(start_ns) = cursor_sync_start_at_ns {
            pointer_timing.record_cursor_sync(start_ns, monotonic_now_ns()?);
        }
        if let NativeInputBackend::ThreadedDirect(backend) = input_devices
            && backend.motion_preview_enabled()
        {
            let grant = if !input_epoch.backlog_pending()
                && *cursor_render_mode == NativeCursorRenderMode::Hardware
                && server.pointer_constraint_backend_request_count() == 0
                && input_state.pointer_constraint == NativePointerConstraintState::None
                && !input_state.pointer_buttons_held()
                && !input_state.hot_corners.enabled()
            {
                let position = input_state.cursor_position_f64();
                server.semantic_motion_region().filter(|region| region.contains((position.x, position.y)))
                    .map(|region| MotionPreviewGrant {
                        region, origin: (position.x, position.y),
                        output_extent: (input_state.output_width, input_state.output_height),
                    })
            } else { None };
            let publisher = grant.as_ref().and_then(|grant| {
                let worker = kms_commit_worker.as_ref()?;
                let cursor = atomic_cursor.as_ref()?;
                // Only the primary logical coordinate system with a matching
                // rounded anchor is eligible for this first implementation.
                (cursor.desired().visible
                    && cursor.client_source_key().is_none()
                    && (cursor.desired().x, cursor.desired().y)
                        == (grant.origin.0.round() as i32, grant.origin.1.round() as i32))
                    .then(|| worker.reserve_cursor_preview(cursor))
            });
            backend.set_motion_preview_grant(grant, publisher);
        }
        if timing_enabled {
            pointer_timing.record_dispatch_return(monotonic_now_ns()?);
        }
        if let Some(event_timestamp_us) = input_event_timestamp_usec {
            let dispatch_latency_us = monotonic_now_ns()?
                .saturating_div(1_000)
                .saturating_sub(event_timestamp_us);
            perf.log("native.input_dispatch", || {
                vec![
                    NativePerfField::usize("events", coalesced_input_events),
                    NativePerfField::u64("event_timestamp_us", event_timestamp_us),
                    NativePerfField::u64("dispatch_latency_us", dispatch_latency_us),
                ]
            });
        }
        cycle.present_us = present_us;
        cycle.pageflip_pending_at_tick = pageflip_pending_at_tick;
        cycle.tick_us = tick_us;
        cycle.accepted = accepted;
        cycle.redraw_requested = redraw_requested;
        cycle.skipped_input_repaints = skipped_input_repaints;
        cycle.input_drain_us = input_drain_us;
        cycle.raw_input_events = raw_input_events;
        cycle.coalesced_input_events = coalesced_input_events;
        Ok(NativeWaylandInputDispatchOutcome {
            pacing_readiness_changed,
            routing_transition,
            vt_switch_requested,
        })
    }
}
